//! `file://` URLs for `NetworkLocator::URLString`.
//!
//! RFC 8089 form with the path percent-encoded as UTF-8, the same shape
//! pyaaf2 (`pathlib.Path.as_uri`), Resolve and Premiere write:
//! `file:///Volumes/Rec/My%20Show/Kick_01.wav`, `file:///C:/Rec/Kick_01.wav`,
//! `file://server/share/Kick_01.wav`.

use std::path::{Component, Path, Prefix};

fn push_encoded(out: &mut String, bytes: &[u8]) {
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
}

#[cfg(unix)]
fn os_bytes(s: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    s.as_bytes().to_vec()
}

#[cfg(not(unix))]
fn os_bytes(s: &std::ffi::OsStr) -> Vec<u8> {
    s.to_string_lossy().as_bytes().to_vec()
}

/// URL for an absolute path, `None` if the path is not absolute.
pub(crate) fn file_url(path: &Path) -> Option<String> {
    if !path.is_absolute() {
        return None;
    }
    let mut url = String::from("file://");
    let mut segments: Vec<Vec<u8>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => match p.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                    segments.push(vec![d.to_ascii_uppercase(), b':']);
                }
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    push_encoded(&mut url, &os_bytes(server));
                    segments.push(os_bytes(share));
                }
                _ => segments.push(os_bytes(p.as_os_str())),
            },
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => segments.push(b"..".to_vec()),
            Component::Normal(s) => segments.push(os_bytes(s)),
        }
    }
    if segments.is_empty() {
        url.push('/');
    }
    for seg in &segments {
        url.push('/');
        if seg.len() == 2 && seg[1] == b':' && seg[0].is_ascii_alphabetic() {
            // drive letter: keep the colon readable (RFC 8089 appendix E.2)
            url.push(seg[0] as char);
            url.push(':');
        } else {
            push_encoded(&mut url, seg);
        }
    }
    Some(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn unix_paths() {
        assert_eq!(
            file_url(Path::new("/Volumes/Rec/My Show/Kick_01.wav")).unwrap(),
            "file:///Volumes/Rec/My%20Show/Kick_01.wav"
        );
        assert_eq!(
            file_url(Path::new("/tmp/Grün/花#1?.wav")).unwrap(),
            "file:///tmp/Gr%C3%BCn/%E8%8A%B1%231%3F.wav"
        );
        assert_eq!(file_url(Path::new("/")).unwrap(), "file:///");
        assert!(file_url(Path::new("relative/x.wav")).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths() {
        assert_eq!(
            file_url(Path::new(r"C:\Rec\My Show\Kick_01.wav")).unwrap(),
            "file:///C:/Rec/My%20Show/Kick_01.wav"
        );
        assert_eq!(
            file_url(Path::new(r"\\nas\audio\Kick 01.wav")).unwrap(),
            "file://nas/audio/Kick%2001.wav"
        );
    }
}
