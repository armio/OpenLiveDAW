//! Free space on the recording volume.

use std::path::Path;

/// Bytes available to this process on the volume that holds `path`, or `None` when
/// the platform cannot tell.
pub(crate) fn free_bytes(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
        // SAFETY: `c_path` is a valid NUL-terminated string and `stat` points to
        // writable memory of the right size; `statvfs` fills it in on success.
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), stat.as_mut_ptr()) };
        if rc != 0 {
            return None;
        }
        // SAFETY: `statvfs` returned 0, so the structure is initialized.
        let stat = unsafe { stat.assume_init() };
        // The field types differ between platforms (u32 on macOS, u64 on Linux).
        #[allow(clippy::unnecessary_cast)]
        let (blocks, block_size) = (stat.f_bavail as u64, stat.f_frsize as u64);
        Some(blocks.saturating_mul(block_size))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_free_space_for_an_existing_directory() {
        let dir = tempfile::tempdir().unwrap();
        if cfg!(unix) {
            assert!(free_bytes(dir.path()).is_some_and(|n| n > 0));
            assert_eq!(free_bytes(&dir.path().join("does/not/exist")), None);
        } else {
            assert_eq!(free_bytes(dir.path()), None);
        }
    }
}
