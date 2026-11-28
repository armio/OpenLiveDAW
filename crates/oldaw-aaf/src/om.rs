//! AAF "object manager" stored format: how objects and their properties are
//! laid out inside the compound file.
//!
//! * Every object is a storage whose CLSID is the object's class id. The
//!   storage contains a stream named `properties`:
//!   `u8 byte order ('L' = 0x4C)`, `u8 format version (0x20)`,
//!   `u16 property count`, then `count` x (`u16 pid`, `u16 stored form`,
//!   `u16 length`), then the values back to back in the same order.
//! * Stored forms used here: `0x82` plain data, `0x22` strong reference
//!   (value = UTF-16 name of the child storage), `0x32` strong reference
//!   vector and `0x3A` strong reference set (value = UTF-16 base name; the
//!   index lives in the stream `<base> index`, elements in the storages
//!   `<base>{<hex local key>}`), `0x02` weak reference (`u16` tag into the
//!   file-level `referenced properties` table, `u16` key pid, `u8` key size,
//!   key bytes).
//! * Child names are `<PropertyName>-<hex pid>`; names that would not fit a
//!   compound file entry are squeezed in the middle exactly like the AAF SDK
//!   does (`IdentificationList` + 0x3b06 -> `Identifi-ionList-3b06`).
//! * Strings are UTF-16LE with a terminating NUL; AUIDs use the GUID
//!   little-endian layout; all integers are little-endian.

use crate::cfb::{Node, Storage};
use crate::error::AafError;

const SF_DATA: u16 = 0x82;
const SF_STRONG_REF: u16 = 0x22;
const SF_STRONG_REF_VECTOR: u16 = 0x32;
const SF_STRONG_REF_SET: u16 = 0x3A;
const SF_WEAK_REF: u16 = 0x02;

/// A 16-byte AUID / CLSID in its on-disk (GUID little-endian) layout.
pub(crate) type Auid = [u8; 16];

/// Build an AUID from its textual groups `d1-d2-d3-d4[0..2]-d4[2..8]`.
pub(crate) const fn auid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> Auid {
    let a = d1.to_le_bytes();
    let b = d2.to_le_bytes();
    let c = d3.to_le_bytes();
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d4[0], d4[1], d4[2], d4[3], d4[4], d4[5],
        d4[6], d4[7],
    ]
}

/// UTF-16LE, NUL terminated. Interior NULs are dropped (they would end the
/// string early for every reader).
pub(crate) fn utf16z(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 2 + 2);
    for u in s.encode_utf16().filter(|&u| u != 0) {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out.extend_from_slice(&[0, 0]);
    out
}

/// The AAF SDK's rule for shortening a property name (`squeezeName`).
fn squeeze_name(name: &str, size: usize) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= size {
        return name.to_string();
    }
    let half = size / 2;
    (0..size)
        .map(|i| match i.cmp(&half) {
            std::cmp::Ordering::Less => chars[i],
            std::cmp::Ordering::Equal => '-',
            std::cmp::Ordering::Greater => chars[chars.len() - (size - i)],
        })
        .collect()
}

/// `<name>-<hex pid>`, squeezed so the result is at most `size - 2` characters.
fn mangle_name(name: &str, pid: u16, size: usize) -> String {
    let hex = format!("{pid:x}");
    let max = size - hex.len() - 2;
    format!("{}-{}", squeeze_name(name, max), hex)
}

/// An AAF object under construction.
#[derive(Debug)]
pub(crate) struct Obj {
    class: Auid,
    props: Vec<(u16, u16, Vec<u8>)>,
    children: Vec<(String, Node)>,
    error: Option<AafError>,
}

impl Obj {
    pub(crate) fn new(class: Auid) -> Self {
        Obj {
            class,
            props: Vec::new(),
            children: Vec::new(),
            error: None,
        }
    }

    fn push(&mut self, pid: u16, form: u16, value: Vec<u8>) {
        if value.len() > u16::MAX as usize && self.error.is_none() {
            self.error = Some(AafError::ValueTooLong { pid });
        }
        self.props.push((pid, form, value));
    }

    pub(crate) fn data(&mut self, pid: u16, value: &[u8]) -> &mut Self {
        self.push(pid, SF_DATA, value.to_vec());
        self
    }
    pub(crate) fn string(&mut self, pid: u16, value: &str) -> &mut Self {
        self.push(pid, SF_DATA, utf16z(value));
        self
    }
    pub(crate) fn bool(&mut self, pid: u16, value: bool) -> &mut Self {
        self.data(pid, &[u8::from(value)])
    }
    pub(crate) fn u16(&mut self, pid: u16, value: u16) -> &mut Self {
        self.data(pid, &value.to_le_bytes())
    }
    pub(crate) fn u32(&mut self, pid: u16, value: u32) -> &mut Self {
        self.data(pid, &value.to_le_bytes())
    }
    pub(crate) fn i64(&mut self, pid: u16, value: i64) -> &mut Self {
        self.data(pid, &value.to_le_bytes())
    }
    /// `Rational`: `i32` numerator, `i32` denominator.
    pub(crate) fn rational(&mut self, pid: u16, num: i32, den: i32) -> &mut Self {
        let mut v = Vec::with_capacity(8);
        v.extend_from_slice(&num.to_le_bytes());
        v.extend_from_slice(&den.to_le_bytes());
        self.push(pid, SF_DATA, v);
        self
    }

    /// Weak reference to an object of a strong reference set elsewhere in the
    /// file: `tag` indexes the `referenced properties` table, `key` is the
    /// target's unique identifier (property `key_pid`).
    pub(crate) fn weak_ref(&mut self, pid: u16, tag: u16, key_pid: u16, key: &[u8]) -> &mut Self {
        let mut v = Vec::with_capacity(5 + key.len());
        v.extend_from_slice(&tag.to_le_bytes());
        v.extend_from_slice(&key_pid.to_le_bytes());
        v.push(key.len() as u8);
        v.extend_from_slice(key);
        self.push(pid, SF_WEAK_REF, v);
        self
    }

    fn add_child(&mut self, name: String, obj: Obj) {
        match obj.finish() {
            Ok(storage) => self.children.push((name, Node::Storage(storage))),
            Err(e) => {
                if self.error.is_none() {
                    self.error = Some(e);
                }
            }
        }
    }

    /// Single strong reference (contained object).
    pub(crate) fn strong_ref(&mut self, pid: u16, prop_name: &str, obj: Obj) -> &mut Self {
        let name = mangle_name(prop_name, pid, 32);
        self.push(pid, SF_STRONG_REF, utf16z(&name));
        self.add_child(name, obj);
        self
    }

    /// Ordered collection of contained objects.
    pub(crate) fn strong_vec(&mut self, pid: u16, prop_name: &str, objs: Vec<Obj>) -> &mut Self {
        let base = mangle_name(prop_name, pid, 32 - 10);
        self.push(pid, SF_STRONG_REF_VECTOR, utf16z(&base));
        let n = objs.len() as u32;
        let mut index = Vec::with_capacity(12 + 4 * objs.len());
        index.extend_from_slice(&n.to_le_bytes()); // count
        index.extend_from_slice(&n.to_le_bytes()); // first free local key
        index.extend_from_slice(&u32::MAX.to_le_bytes()); // last free local key
        for i in 0..n {
            index.extend_from_slice(&i.to_le_bytes());
        }
        self.children
            .push((format!("{base} index"), Node::Stream(index)));
        for (i, obj) in objs.into_iter().enumerate() {
            self.add_child(format!("{base}{{{i:x}}}"), obj);
        }
        self
    }

    /// Collection of contained objects addressed by a unique key
    /// (property `key_pid` of every element, `key_size` bytes).
    pub(crate) fn strong_set(
        &mut self,
        pid: u16,
        prop_name: &str,
        key_pid: u16,
        key_size: u8,
        objs: Vec<(Vec<u8>, Obj)>,
    ) -> &mut Self {
        let base = mangle_name(prop_name, pid, 32 - 10);
        self.push(pid, SF_STRONG_REF_SET, utf16z(&base));
        let n = objs.len() as u32;
        let mut index = Vec::with_capacity(15 + (8 + key_size as usize) * objs.len());
        index.extend_from_slice(&n.to_le_bytes());
        index.extend_from_slice(&n.to_le_bytes());
        index.extend_from_slice(&u32::MAX.to_le_bytes());
        index.extend_from_slice(&key_pid.to_le_bytes());
        index.push(key_size);
        for (i, (key, _)) in objs.iter().enumerate() {
            debug_assert_eq!(key.len(), key_size as usize);
            index.extend_from_slice(&(i as u32).to_le_bytes()); // local key
            index.extend_from_slice(&1u32.to_le_bytes()); // reference count
            index.extend_from_slice(key);
        }
        self.children
            .push((format!("{base} index"), Node::Stream(index)));
        for (i, (_, obj)) in objs.into_iter().enumerate() {
            self.add_child(format!("{base}{{{i:x}}}"), obj);
        }
        self
    }

    /// Attach an already serialised child (used for the embedded MetaDictionary).
    pub(crate) fn raw_child(&mut self, name: &str, node: Node) -> &mut Self {
        self.children.push((name.to_string(), node));
        self
    }

    /// Strong reference to a child that is attached with [`Obj::raw_child`].
    pub(crate) fn strong_ref_named(&mut self, pid: u16, child_name: &str) -> &mut Self {
        self.push(pid, SF_STRONG_REF, utf16z(child_name));
        self
    }

    /// Serialise into a storage (with its `properties` stream).
    pub(crate) fn finish(self) -> Result<Storage, AafError> {
        if let Some(e) = self.error {
            return Err(e);
        }
        if self.props.len() > u16::MAX as usize {
            return Err(AafError::Internal("too many properties".into()));
        }
        let total: usize = self.props.iter().map(|p| p.2.len()).sum();
        let mut stream = Vec::with_capacity(4 + 6 * self.props.len() + total);
        stream.push(0x4C);
        stream.push(0x20);
        stream.extend_from_slice(&(self.props.len() as u16).to_le_bytes());
        for (pid, form, value) in &self.props {
            stream.extend_from_slice(&pid.to_le_bytes());
            stream.extend_from_slice(&form.to_le_bytes());
            stream.extend_from_slice(&(value.len() as u16).to_le_bytes());
        }
        for (_, _, value) in &self.props {
            stream.extend_from_slice(value);
        }
        let mut storage = Storage::new(self.class);
        storage
            .children
            .push(("properties".to_string(), Node::Stream(stream)));
        storage.children.extend(self.children);
        Ok(storage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_mangled_like_the_sdk() {
        assert_eq!(mangle_name("Header", 0x0002, 32), "Header-2");
        assert_eq!(
            mangle_name("EssenceDescription", 0x4701, 32),
            "EssenceDescription-4701"
        );
        assert_eq!(mangle_name("Slots", 0x4403, 22), "Slots-4403");
        assert_eq!(
            mangle_name("IdentificationList", 0x3b06, 22),
            "Identifi-ionList-3b06"
        );
        assert_eq!(
            mangle_name("ContainerDefinitions", 0x2608, 22),
            "Containe-nitions-2608"
        );
        assert_eq!(
            mangle_name("DataDefinitions", 0x2605, 22),
            "DataDefinitions-2605"
        );
        assert_eq!(
            mangle_name("MobAttributeList", 0xfffd, 22),
            "MobAttributeList-fffd"
        );
    }

    #[test]
    fn auid_layout_is_guid_little_endian() {
        let a = auid(
            0x0d010101,
            0x0101,
            0x2f00,
            [0x06, 0x0e, 0x2b, 0x34, 0x02, 0x06, 0x01, 0x01],
        );
        assert_eq!(
            a,
            [
                0x01, 0x01, 0x01, 0x0d, 0x01, 0x01, 0x00, 0x2f, 0x06, 0x0e, 0x2b, 0x34, 0x02, 0x06,
                0x01, 0x01
            ]
        );
    }

    #[test]
    fn property_stream_layout() {
        let mut o = Obj::new([7; 16]);
        o.u32(0x4801, 5).string(0x4802, "A");
        let s = o.finish().unwrap();
        assert_eq!(s.clsid, [7; 16]);
        let Node::Stream(p) = &s.children[0].1 else {
            panic!()
        };
        assert_eq!(
            p,
            &[
                0x4c, 0x20, 2, 0, 0x01, 0x48, 0x82, 0, 4, 0, 0x02, 0x48, 0x82, 0, 4, 0, 5, 0, 0, 0,
                b'A', 0, 0, 0
            ]
        );
    }

    #[test]
    fn oversized_values_are_rejected() {
        let mut o = Obj::new([0; 16]);
        o.string(0x4402, &"x".repeat(40000));
        assert!(matches!(
            o.finish(),
            Err(AafError::ValueTooLong { pid: 0x4402 })
        ));
    }
}
