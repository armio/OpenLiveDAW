//! The embedded definition table (`assets/metadict.bin`).
//!
//! Every AAF file carries a *MetaDictionary*: the definitions of all classes,
//! properties and types (118 classes and 188 types for the model pyaaf2
//! writes, including the Avid extensions that give markers a name and a
//! colour). It is the same for every file, so it is embedded as a binary
//! asset that `tools/gen_template.py` captured from an empty file written by
//! pyaaf2 1.7.1, and copied verbatim into each AAF. The asset also carries
//! the file-level `referenced properties` stream (the table weak references
//! index into) and the local ids of the extension properties this writer uses.
//!
//! See `tools/gen_template.py` for the blob layout.

use crate::cfb::{Node, Storage};
use crate::error::AafError;

static BLOB: &[u8] = include_bytes!("../assets/metadict.bin");
const MAGIC: &[u8; 16] = b"OLDAW-AAF-TPL-1\0";

/// Parsed template.
pub(crate) struct Template {
    consts: Vec<(String, u32)>,
    /// The `/MetaDictionary-1` storage.
    pub metadict: Storage,
    /// The `/referenced properties` stream, verbatim.
    pub referenced_properties: Vec<u8>,
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

fn corrupt() -> AafError {
    AafError::Internal("embedded AAF definition table is corrupt".into())
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], AafError> {
        let end = self.pos.checked_add(n).ok_or_else(corrupt)?;
        let s = self.data.get(self.pos..end).ok_or_else(corrupt)?;
        self.pos = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, AafError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, AafError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32, AafError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn name(&mut self) -> Result<String, AafError> {
        let n = self.u8()? as usize;
        let b = self.take(n)?;
        std::str::from_utf8(b)
            .map(str::to_string)
            .map_err(|_| corrupt())
    }
    fn node(&mut self, clsids: &[[u8; 16]], depth: u32) -> Result<(String, Node), AafError> {
        if depth > 32 {
            return Err(corrupt());
        }
        match self.u8()? {
            0 => {
                let name = self.name()?;
                let clsid = *clsids.get(self.u16()? as usize).ok_or_else(corrupt)?;
                let n = self.u32()? as usize;
                let mut storage = Storage::new(clsid);
                storage.children.reserve(n.min(4096));
                for _ in 0..n {
                    storage.children.push(self.node(clsids, depth + 1)?);
                }
                Ok((name, Node::Storage(storage)))
            }
            1 => {
                let name = self.name()?;
                let n = self.u32()? as usize;
                Ok((name, Node::Stream(self.take(n)?.to_vec())))
            }
            2 => {
                let n = self.u32()? as usize;
                Ok((
                    "properties".to_string(),
                    Node::Stream(self.take(n)?.to_vec()),
                ))
            }
            _ => Err(corrupt()),
        }
    }
}

impl Template {
    /// Decode the embedded blob.
    pub(crate) fn load() -> Result<Template, AafError> {
        let mut r = Reader { data: BLOB, pos: 0 };
        if r.take(16)? != MAGIC {
            return Err(corrupt());
        }
        let n = r.u32()? as usize;
        let mut consts = Vec::with_capacity(n.min(64));
        for _ in 0..n {
            let name = r.name()?;
            consts.push((name, r.u32()?));
        }
        let n = r.u16()? as usize;
        let mut clsids = Vec::with_capacity(n);
        for _ in 0..n {
            let mut c = [0u8; 16];
            c.copy_from_slice(r.take(16)?);
            clsids.push(c);
        }
        let n = r.u32()?;
        let (mut metadict, mut referenced) = (None, None);
        for _ in 0..n {
            match r.node(&clsids, 0)? {
                (name, Node::Storage(s)) if name == "MetaDictionary-1" => metadict = Some(s),
                (name, Node::Stream(d)) if name == "referenced properties" => referenced = Some(d),
                _ => return Err(corrupt()),
            }
        }
        if r.pos != BLOB.len() {
            return Err(corrupt());
        }
        Ok(Template {
            consts,
            metadict: metadict.ok_or_else(corrupt)?,
            referenced_properties: referenced.ok_or_else(corrupt)?,
        })
    }

    /// A named constant from the blob (e.g. a dynamically allocated property id).
    pub(crate) fn constant(&self, name: &str) -> Result<u32, AafError> {
        self.consts
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| *v)
            .ok_or_else(corrupt)
    }

    /// Index ("tag") of a property path in the `referenced properties` table.
    ///
    /// Stream layout: `u8 byte order ('L')`, `u16 path count`, `u32 pid count`,
    /// then the paths as zero-terminated `u16` pid lists.
    pub(crate) fn weak_ref_tag(&self, path: &[u16]) -> Result<u16, AafError> {
        let d = &self.referenced_properties;
        if d.len() < 7 || d[0] != 0x4C {
            return Err(corrupt());
        }
        let mut tag = 0u16;
        let mut current: Vec<u16> = Vec::new();
        for pair in d[7..].chunks_exact(2) {
            let pid = u16::from_le_bytes([pair[0], pair[1]]);
            if pid == 0 {
                if current == path {
                    return Ok(tag);
                }
                current.clear();
                tag += 1;
            } else {
                current.push(pid);
            }
        }
        Err(corrupt())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_loads_and_is_complete() {
        let t = Template::load().unwrap();
        assert_eq!(t.constant("count.classdefs").unwrap(), 118);
        assert_eq!(t.constant("count.typedefs").unwrap(), 188);
        assert!(t.constant("pid.CommentMarker.CommentMarkerUser").unwrap() >= 0x8000);
        // MetaDictionary weak references (class parents, property types) use tags 0 and 1
        assert_eq!(t.weak_ref_tag(&[0x0001, 0x0003]).unwrap(), 0);
        assert_eq!(t.weak_ref_tag(&[0x0001, 0x0004]).unwrap(), 1);
        assert!(t.weak_ref_tag(&[0x0002, 0x3b04, 0x2605]).is_ok());
        assert!(t.weak_ref_tag(&[0x0002, 0x3b04, 0x2608]).is_ok());
        assert!(t.weak_ref_tag(&[0x0002, 0x3b04, 0x2603]).is_err());
        // properties + 2 index streams + 118 classes + 188 types
        assert_eq!(t.metadict.children.len(), 3 + 118 + 188);
        assert!(crate::cfb::sibling_orders_agree(&t.metadict));
    }
}
