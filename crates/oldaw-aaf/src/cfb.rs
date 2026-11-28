//! Minimal writer for the Microsoft Compound File Binary format (MS-CFB,
//! a.k.a. "structured storage"), the container every binary AAF file lives in.
//!
//! Only what an AAF writer needs is implemented: a tree of storages and
//! streams is laid out in one pass and emitted sequentially.
//!
//! Layout rules that matter to readers (and were checked against pyaaf2,
//! LibAAF's `LibCFB.c` and real files from Pro Tools, Media Composer, Resolve
//! and Premiere):
//!
//! * Header: signature `D0CF11E0A1B11AE1`, a CLSID that identifies the *AAF
//!   file kind* (different for 512- and 4096-byte sectors), minor version
//!   `0x3E`, major version 3 (512-byte sectors) or 4 (4096-byte sectors),
//!   mini sector size 64, mini stream cutoff 4096. Version 4 files must carry
//!   the number of directory sectors; version 3 files must leave it zero.
//! * Streams shorter than 4096 bytes live in the *mini stream* (64-byte mini
//!   sectors, chained by the mini FAT). The mini stream itself is an ordinary
//!   sector chain owned by the root directory entry.
//! * The children of a storage form a red-black tree ordered by name length
//!   first, then by upper-cased UTF-16 code units. LibAAF walks that tree with
//!   a *case-sensitive* comparison, so this writer additionally guarantees
//!   (see [`sibling_orders_agree`]) that both orders coincide for every name
//!   it emits. The tree is built perfectly balanced from the sorted list,
//!   with only the deepest incomplete level coloured red, which is a valid
//!   red-black colouring.
//! * All chains are written contiguously and in ascending order, so a FAT
//!   "next" pointer is never 0 (LibAAF treats a zero link in the mini stream
//!   chain as corruption).

use std::cmp::Ordering;
use std::io;

/// Streams shorter than this are stored in the mini stream.
const MINI_CUTOFF: u64 = 4096;
const MINI_SECTOR: u64 = 64;
const DIR_ENTRY_SIZE: usize = 128;
const HEADER_DIFAT_ENTRIES: usize = 109;

const DIFSECT: u32 = 0xFFFF_FFFC;
const FATSECT: u32 = 0xFFFF_FFFD;
const ENDOFCHAIN: u32 = 0xFFFF_FFFE;
const FREESECT: u32 = 0xFFFF_FFFF;
const NOSTREAM: u32 = 0xFFFF_FFFF;
/// Highest sector count this writer will produce (MAXREGSECT is 0xFFFFFFFA).
const MAX_SECTORS: u64 = 0xFFFF_FFF0;

const TYPE_STORAGE: u8 = 1;
const TYPE_STREAM: u8 = 2;
const TYPE_ROOT: u8 = 5;
const COLOR_RED: u8 = 0;
const COLOR_BLACK: u8 = 1;

/// A node of the tree to be written.
#[derive(Debug, Clone)]
pub(crate) enum Node {
    Storage(Storage),
    Stream(Vec<u8>),
}

/// A storage ("directory"): a CLSID plus named children.
#[derive(Debug, Clone, Default)]
pub(crate) struct Storage {
    /// CLSID exactly as stored in the directory entry (GUID little-endian layout).
    pub clsid: [u8; 16],
    pub children: Vec<(String, Node)>,
}

impl Storage {
    pub(crate) fn new(clsid: [u8; 16]) -> Self {
        Storage {
            clsid,
            children: Vec::new(),
        }
    }
}

/// Sector size of the container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SectorSize {
    /// Version 3 compound file, 512-byte sectors (what Pro Tools and Premiere write).
    #[allow(dead_code)]
    S512,
    /// Version 4 compound file, 4096-byte sectors (what Media Composer, Resolve and pyaaf2 write).
    S4096,
}

impl SectorSize {
    fn shift(self) -> u16 {
        match self {
            SectorSize::S512 => 9,
            SectorSize::S4096 => 12,
        }
    }
    fn bytes(self) -> usize {
        1usize << self.shift()
    }
}

struct DirEntry<'a> {
    name: Vec<u16>,
    kind: u8,
    color: u8,
    left: u32,
    right: u32,
    child: u32,
    clsid: [u8; 16],
    start: u32,
    size: u64,
    data: Option<&'a [u8]>,
}

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

fn upper(u: u16) -> u16 {
    if (b'a' as u16..=b'z' as u16).contains(&u) {
        u - 32
    } else {
        u
    }
}

/// MS-CFB sibling order: shorter names first, then upper-cased code units.
fn cfb_name_cmp(a: &[u16], b: &[u16]) -> Ordering {
    a.len()
        .cmp(&b.len())
        .then_with(|| a.iter().map(|&u| upper(u)).cmp(b.iter().map(|&u| upper(u))))
}

/// LibAAF's sibling order: shorter names first, then raw (case-sensitive) bytes.
fn raw_name_cmp(a: &[u16], b: &[u16]) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// True when, for every storage below `storage`, the MS-CFB sibling order and
/// the case-sensitive order used by LibAAF sort the children identically.
pub(crate) fn sibling_orders_agree(storage: &Storage) -> bool {
    let mut names: Vec<Vec<u16>> = storage
        .children
        .iter()
        .map(|(n, _)| n.encode_utf16().collect())
        .collect();
    names.sort_by(|a, b| cfb_name_cmp(a, b));
    if names
        .windows(2)
        .any(|w| raw_name_cmp(&w[0], &w[1]) != Ordering::Less)
    {
        return false;
    }
    storage.children.iter().all(|(_, n)| match n {
        Node::Storage(s) => sibling_orders_agree(s),
        Node::Stream(_) => true,
    })
}

fn add_children<'a>(
    storage: &'a Storage,
    parent: usize,
    entries: &mut Vec<DirEntry<'a>>,
) -> io::Result<()> {
    if storage.children.is_empty() {
        return Ok(());
    }
    let mut order: Vec<(Vec<u16>, &'a Node)> = Vec::with_capacity(storage.children.len());
    for (name, node) in &storage.children {
        let units: Vec<u16> = name.encode_utf16().collect();
        if units.is_empty() || units.len() > 31 || !name.is_ascii() {
            return Err(invalid(format!(
                "invalid compound file entry name {name:?}"
            )));
        }
        order.push((units, node));
    }
    order.sort_by(|a, b| cfb_name_cmp(&a.0, &b.0));
    if order
        .windows(2)
        .any(|w| cfb_name_cmp(&w[0].0, &w[1].0) == Ordering::Equal)
    {
        return Err(invalid("duplicate compound file entry name".to_string()));
    }

    let base = entries.len();
    let n = order.len();
    for (units, node) in order {
        let (kind, clsid, data) = match node {
            Node::Storage(s) => (TYPE_STORAGE, s.clsid, None),
            Node::Stream(d) => (TYPE_STREAM, [0u8; 16], Some(d.as_slice())),
        };
        entries.push(DirEntry {
            name: units,
            kind,
            color: COLOR_BLACK,
            left: NOSTREAM,
            right: NOSTREAM,
            child: NOSTREAM,
            clsid,
            start: 0,
            size: data.map_or(0, |d| d.len() as u64),
            data,
        });
    }

    // Perfectly balanced tree over the sorted run [base, base + n).
    let height = usize::BITS - 1 - n.leading_zeros(); // floor(log2(n))
    let perfect = n == (1usize << (height + 1)) - 1;
    let mut stack: Vec<(usize, usize, u32)> = vec![(0, n, 0)];
    let mut root = NOSTREAM;
    while let Some((lo, hi, depth)) = stack.pop() {
        let mid = lo + (hi - lo) / 2;
        let sid = base + mid;
        if depth == 0 {
            root = sid as u32;
        }
        entries[sid].color = if depth == height && !perfect {
            COLOR_RED
        } else {
            COLOR_BLACK
        };
        if mid > lo {
            entries[sid].left = (base + lo + (mid - lo) / 2) as u32;
            stack.push((lo, mid, depth + 1));
        }
        if hi > mid + 1 {
            entries[sid].right = (base + mid + 1 + (hi - mid - 1) / 2) as u32;
            stack.push((mid + 1, hi, depth + 1));
        }
    }
    entries[parent].child = root;

    // Recurse into sub-storages (children keep the sorted order in `entries`).
    let mut sorted_nodes: Vec<&'a Node> = storage.children.iter().map(|(_, n)| n).collect();
    sorted_nodes.sort_by(|a, b| {
        let na = name_of(storage, a);
        let nb = name_of(storage, b);
        cfb_name_cmp(&na, &nb)
    });
    for (i, node) in sorted_nodes.into_iter().enumerate() {
        if let Node::Storage(s) = node {
            add_children(s, base + i, entries)?;
        }
    }
    Ok(())
}

fn name_of(storage: &Storage, node: &Node) -> Vec<u16> {
    storage
        .children
        .iter()
        .find(|(_, n)| std::ptr::eq(n, node))
        .map(|(name, _)| name.encode_utf16().collect())
        .unwrap_or_default()
}

fn div_ceil(a: u64, b: u64) -> u64 {
    a.div_ceil(b)
}

fn put_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_le_bytes());
}
fn put_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}
fn put_u64(buf: &mut Vec<u8>, v: u64) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn pad_to(buf: &mut Vec<u8>, multiple: usize) {
    let rem = buf.len() % multiple;
    if rem != 0 {
        buf.resize(buf.len() + multiple - rem, 0);
    }
}

/// Serialise `root` as a compound file and return its bytes.
///
/// `header_clsid` goes into the file header (the AAF "file kind"), the CLSID
/// of the root directory entry is `root.clsid`.
pub(crate) fn encode_compound_file(
    root: &Storage,
    header_clsid: [u8; 16],
    sector_size: SectorSize,
) -> io::Result<Vec<u8>> {
    let ss = sector_size.bytes() as u64;

    // ---- directory -------------------------------------------------------
    let mut entries: Vec<DirEntry<'_>> = vec![DirEntry {
        name: "Root Entry".encode_utf16().collect(),
        kind: TYPE_ROOT,
        color: COLOR_RED, // every reference file has a red root entry
        left: NOSTREAM,
        right: NOSTREAM,
        child: NOSTREAM,
        clsid: root.clsid,
        start: ENDOFCHAIN,
        size: 0,
        data: None,
    }];
    add_children(root, 0, &mut entries)?;

    // ---- classify streams -------------------------------------------------
    let mut mini_sectors: u64 = 0;
    let mut big_sectors: u64 = 0;
    for e in entries.iter().filter(|e| e.kind == TYPE_STREAM) {
        if e.size == 0 {
            continue;
        }
        if e.size < MINI_CUTOFF {
            mini_sectors += div_ceil(e.size, MINI_SECTOR);
        } else {
            big_sectors += div_ceil(e.size, ss);
        }
    }
    let dir_secs = div_ceil((entries.len() * DIR_ENTRY_SIZE) as u64, ss);
    let minifat_secs = div_ceil(mini_sectors * 4, ss);
    let ministream_bytes = mini_sectors * MINI_SECTOR;
    let ministream_secs = div_ceil(ministream_bytes, ss);

    // ---- sector assignment --------------------------------------------------
    // [directory][mini FAT][mini stream][regular streams][FAT][DIFAT]
    let dir_start = 0u64;
    let minifat_start = dir_start + dir_secs;
    let ministream_start = minifat_start + minifat_secs;
    let big_start = ministream_start + ministream_secs;
    let n_data = big_start + big_sectors;

    let entries_per_fat = ss / 4;
    let (mut n_fat, mut n_difat) = (0u64, 0u64);
    loop {
        let total = n_data + n_fat + n_difat;
        let need_fat = div_ceil(total, entries_per_fat);
        let need_difat = if need_fat > HEADER_DIFAT_ENTRIES as u64 {
            div_ceil(need_fat - HEADER_DIFAT_ENTRIES as u64, entries_per_fat - 1)
        } else {
            0
        };
        if need_fat == n_fat && need_difat == n_difat {
            break;
        }
        n_fat = need_fat;
        n_difat = need_difat;
    }
    let fat_start = n_data;
    let difat_start = fat_start + n_fat;
    let total_sectors = difat_start + n_difat;
    if total_sectors > MAX_SECTORS {
        return Err(invalid("compound file too large".to_string()));
    }
    if sector_size == SectorSize::S512 && (total_sectors + 1) * ss > 0x7FFF_FFFF {
        return Err(invalid(
            "compound file with 512-byte sectors is limited to 2 GiB".to_string(),
        ));
    }

    // ---- start sectors of streams -----------------------------------------
    let mut next_mini = 0u64;
    let mut next_big = big_start;
    for e in entries.iter_mut().filter(|e| e.kind == TYPE_STREAM) {
        if e.size == 0 {
            e.start = ENDOFCHAIN;
        } else if e.size < MINI_CUTOFF {
            e.start = next_mini as u32;
            next_mini += div_ceil(e.size, MINI_SECTOR);
        } else {
            e.start = next_big as u32;
            next_big += div_ceil(e.size, ss);
        }
    }
    if ministream_secs > 0 {
        entries[0].start = ministream_start as u32;
        entries[0].size = ministream_bytes;
    }

    // ---- FAT ---------------------------------------------------------------
    let mut fat: Vec<u32> = vec![FREESECT; (n_fat * entries_per_fat) as usize];
    let mut chain = |start: u64, count: u64| {
        for i in 0..count {
            let id = start + i;
            fat[id as usize] = if i + 1 == count {
                ENDOFCHAIN
            } else {
                (id + 1) as u32
            };
        }
    };
    chain(dir_start, dir_secs);
    chain(minifat_start, minifat_secs);
    chain(ministream_start, ministream_secs);
    for e in entries.iter().filter(|e| e.kind == TYPE_STREAM) {
        if e.size >= MINI_CUTOFF {
            chain(e.start as u64, div_ceil(e.size, ss));
        }
    }
    for i in 0..n_fat {
        fat[(fat_start + i) as usize] = FATSECT;
    }
    for i in 0..n_difat {
        fat[(difat_start + i) as usize] = DIFSECT;
    }

    // ---- header --------------------------------------------------------------
    let mut buf: Vec<u8> = Vec::with_capacity(((total_sectors + 1) * ss) as usize);
    buf.extend_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
    buf.extend_from_slice(&header_clsid);
    put_u16(&mut buf, 0x003E); // minor version
    put_u16(
        &mut buf,
        match sector_size {
            SectorSize::S512 => 3,
            SectorSize::S4096 => 4,
        },
    );
    put_u16(&mut buf, 0xFFFE); // little-endian byte order mark
    put_u16(&mut buf, sector_size.shift());
    put_u16(&mut buf, 6); // mini sector shift
    buf.extend_from_slice(&[0u8; 6]);
    put_u32(
        &mut buf,
        match sector_size {
            SectorSize::S512 => 0,
            SectorSize::S4096 => dir_secs as u32,
        },
    );
    put_u32(&mut buf, n_fat as u32);
    put_u32(&mut buf, dir_start as u32);
    put_u32(&mut buf, 0); // transaction signature
    put_u32(&mut buf, MINI_CUTOFF as u32);
    put_u32(
        &mut buf,
        if minifat_secs > 0 {
            minifat_start as u32
        } else {
            ENDOFCHAIN
        },
    );
    put_u32(&mut buf, minifat_secs as u32);
    put_u32(
        &mut buf,
        if n_difat > 0 {
            difat_start as u32
        } else {
            ENDOFCHAIN
        },
    );
    put_u32(&mut buf, n_difat as u32);
    for i in 0..HEADER_DIFAT_ENTRIES as u64 {
        put_u32(
            &mut buf,
            if i < n_fat {
                (fat_start + i) as u32
            } else {
                FREESECT
            },
        );
    }
    debug_assert_eq!(buf.len(), 512);
    buf.resize(ss as usize, 0);

    // ---- directory sectors ----------------------------------------------------
    for e in &entries {
        let mut name = [0u8; 64];
        for (i, u) in e.name.iter().enumerate() {
            name[i * 2..i * 2 + 2].copy_from_slice(&u.to_le_bytes());
        }
        buf.extend_from_slice(&name);
        put_u16(&mut buf, ((e.name.len() + 1) * 2) as u16);
        buf.push(e.kind);
        buf.push(e.color);
        put_u32(&mut buf, e.left);
        put_u32(&mut buf, e.right);
        put_u32(&mut buf, e.child);
        buf.extend_from_slice(&e.clsid);
        put_u32(&mut buf, 0); // state bits
        put_u64(&mut buf, 0); // creation time
        put_u64(&mut buf, 0); // modified time
        put_u32(&mut buf, e.start);
        put_u64(&mut buf, e.size);
    }
    while !buf.len().is_multiple_of(ss as usize) {
        // unused directory entry
        let start = buf.len();
        buf.resize(start + DIR_ENTRY_SIZE, 0);
        buf[start + 68..start + 80].copy_from_slice(&[0xFF; 12]);
    }

    // ---- mini FAT ----------------------------------------------------------------
    {
        let mut written = 0u64;
        for e in entries.iter().filter(|e| e.kind == TYPE_STREAM) {
            if e.size == 0 || e.size >= MINI_CUTOFF {
                continue;
            }
            let count = div_ceil(e.size, MINI_SECTOR);
            for i in 0..count {
                let id = e.start as u64 + i;
                put_u32(
                    &mut buf,
                    if i + 1 == count {
                        ENDOFCHAIN
                    } else {
                        (id + 1) as u32
                    },
                );
            }
            written += count;
        }
        debug_assert_eq!(written, mini_sectors);
        while !buf.len().is_multiple_of(ss as usize) {
            put_u32(&mut buf, FREESECT);
        }
    }

    // ---- mini stream ---------------------------------------------------------------
    for e in entries.iter().filter(|e| e.kind == TYPE_STREAM) {
        if e.size == 0 || e.size >= MINI_CUTOFF {
            continue;
        }
        if let Some(d) = e.data {
            buf.extend_from_slice(d);
            pad_to(&mut buf, MINI_SECTOR as usize);
        }
    }
    pad_to(&mut buf, ss as usize);

    // ---- regular streams -------------------------------------------------------------
    for e in entries.iter().filter(|e| e.kind == TYPE_STREAM) {
        if e.size < MINI_CUTOFF {
            continue;
        }
        if let Some(d) = e.data {
            buf.extend_from_slice(d);
            pad_to(&mut buf, ss as usize);
        }
    }
    debug_assert_eq!(buf.len() as u64, (n_data + 1) * ss);

    // ---- FAT and DIFAT sectors ----------------------------------------------------------
    for v in &fat {
        put_u32(&mut buf, *v);
    }
    for i in 0..n_difat {
        let first = HEADER_DIFAT_ENTRIES as u64 + i * (entries_per_fat - 1);
        for j in 0..entries_per_fat - 1 {
            let k = first + j;
            put_u32(
                &mut buf,
                if k < n_fat {
                    (fat_start + k) as u32
                } else {
                    FREESECT
                },
            );
        }
        put_u32(
            &mut buf,
            if i + 1 == n_difat {
                ENDOFCHAIN
            } else {
                (difat_start + i + 1) as u32
            },
        );
    }
    debug_assert_eq!(buf.len() as u64, (total_sectors + 1) * ss);

    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_order_is_length_then_uppercase() {
        let u = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        assert_eq!(cfb_name_cmp(&u("b"), &u("aa")), Ordering::Less);
        assert_eq!(cfb_name_cmp(&u("ab"), &u("AC")), Ordering::Less);
        assert_eq!(cfb_name_cmp(&u("ab"), &u("AB")), Ordering::Equal);
        assert_eq!(raw_name_cmp(&u("ab"), &u("AC")), Ordering::Greater);
    }

    #[test]
    fn disagreeing_orders_are_detected() {
        let mut s = Storage::new([0; 16]);
        s.children.push(("ab".into(), Node::Stream(vec![1])));
        s.children.push(("AC".into(), Node::Stream(vec![1])));
        assert!(!sibling_orders_agree(&s));
        let mut s = Storage::new([0; 16]);
        s.children
            .push(("properties".into(), Node::Stream(vec![1])));
        s.children
            .push(("Slots-4403{0}".into(), Node::Stream(vec![1])));
        assert!(sibling_orders_agree(&s));
    }

    #[test]
    fn tree_is_a_valid_red_black_search_tree() {
        for n in 1..70usize {
            let mut s = Storage::new([0; 16]);
            for i in 0..n {
                s.children
                    .push((format!("E{i:03}"), Node::Stream(vec![0u8; 3])));
            }
            let mut entries = vec![DirEntry {
                name: vec![],
                kind: TYPE_ROOT,
                color: COLOR_RED,
                left: NOSTREAM,
                right: NOSTREAM,
                child: NOSTREAM,
                clsid: [0; 16],
                start: 0,
                size: 0,
                data: None,
            }];
            add_children(&s, 0, &mut entries).unwrap();
            // returns black height, checks ordering and red-red violations
            fn check(e: &[DirEntry<'_>], sid: u32, lo: Option<&[u16]>, hi: Option<&[u16]>) -> u32 {
                if sid == NOSTREAM {
                    return 1;
                }
                let n = &e[sid as usize];
                if let Some(lo) = lo {
                    assert_eq!(cfb_name_cmp(lo, &n.name), Ordering::Less);
                }
                if let Some(hi) = hi {
                    assert_eq!(cfb_name_cmp(&n.name, hi), Ordering::Less);
                }
                if n.color == COLOR_RED {
                    for c in [n.left, n.right] {
                        if c != NOSTREAM {
                            assert_eq!(e[c as usize].color, COLOR_BLACK);
                        }
                    }
                }
                let l = check(e, n.left, lo, Some(&n.name));
                let r = check(e, n.right, Some(&n.name), hi);
                assert_eq!(l, r, "black height mismatch for n={}", e.len() - 1);
                l + u32::from(n.color == COLOR_BLACK)
            }
            let root = entries[0].child;
            assert_eq!(entries[root as usize].color, COLOR_BLACK);
            check(&entries, root, None, None);
            // every entry reachable exactly once
            let mut seen = vec![false; entries.len()];
            let mut stack = vec![root];
            while let Some(sid) = stack.pop() {
                if sid == NOSTREAM {
                    continue;
                }
                assert!(!seen[sid as usize]);
                seen[sid as usize] = true;
                stack.push(entries[sid as usize].left);
                stack.push(entries[sid as usize].right);
            }
            assert!(seen[1..].iter().all(|&s| s));
        }
    }
}
