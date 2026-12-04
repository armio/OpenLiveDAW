//! Platform file primitives: positioned I/O, durability levels, preallocation and
//! the open-file limit.

use std::fs::File;
use std::io;

/// How hard to push data towards the storage medium.
///
/// On macOS a plain `fsync` only hands data to the drive; the drive may still hold
/// it in a volatile cache. `Full` (`F_FULLFSYNC`) is the only level that survives a
/// power cut, and it is slow, so a recorder uses it sparingly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum SyncMode {
    /// Do not sync; rely on the operating system's write-back.
    None,
    /// `fsync`: data reaches the drive (not necessarily its platters/flash on macOS).
    Flush,
    /// macOS `F_BARRIERFSYNC`: like `Flush` plus a write-ordering barrier, much
    /// cheaper than `Full`. Elsewhere identical to `Full`.
    Barrier,
    /// Data is on stable storage when the call returns (`F_FULLFSYNC` on Apple
    /// platforms, `fdatasync` on Linux, `FlushFileBuffers` on Windows).
    #[default]
    Full,
}

/// Sync a file at the requested level.
pub fn sync_file(file: &File, mode: SyncMode) -> io::Result<()> {
    match mode {
        SyncMode::None => Ok(()),
        SyncMode::Full => file.sync_data(),
        SyncMode::Barrier => barrier_sync(file),
        SyncMode::Flush => flush_sync(file),
    }
}

#[cfg(target_vendor = "apple")]
fn barrier_sync(file: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    /// `fcntl` command: flush with a barrier but without waiting for the drive cache.
    const F_BARRIERFSYNC: libc::c_int = 85;
    // SAFETY: fcntl on a valid, owned file descriptor with a command that takes no
    // pointer argument.
    let rc = unsafe { libc::fcntl(file.as_raw_fd(), F_BARRIERFSYNC) };
    if rc == -1 {
        // Not supported by this file system (for example some network or FAT
        // volumes): fall back to an ordinary fsync.
        return flush_sync(file);
    }
    Ok(())
}

#[cfg(not(target_vendor = "apple"))]
fn barrier_sync(file: &File) -> io::Result<()> {
    file.sync_data()
}

#[cfg(unix)]
fn flush_sync(file: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: fsync on a valid, owned file descriptor.
    let rc = unsafe { libc::fsync(file.as_raw_fd()) };
    if rc == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(unix))]
fn flush_sync(file: &File) -> io::Result<()> {
    file.sync_data()
}

/// Write all of `buf` at absolute `offset` without relying on the file cursor.
pub fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        while !buf.is_empty() {
            match file.write_at(buf, offset) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    buf = &buf[n..];
                    offset += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        while !buf.is_empty() {
            match file.seek_write(buf, offset) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    buf = &buf[n..];
                    offset += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

/// Read into `buf` at absolute `offset`; returns the number of bytes read, which is
/// less than `buf.len()` only at end of file.
pub fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    let mut done = 0usize;
    while done < buf.len() {
        #[cfg(unix)]
        let r = {
            use std::os::unix::fs::FileExt;
            file.read_at(&mut buf[done..], offset + done as u64)
        };
        #[cfg(windows)]
        let r = {
            use std::os::windows::fs::FileExt;
            file.seek_read(&mut buf[done..], offset + done as u64)
        };
        match r {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(done)
}

/// Ask the file system to reserve `len` bytes for the file starting at `offset`
/// **without changing the file's length** (recovery derives the audio length from
/// the file length, so the length must only ever reflect written data).
///
/// Best effort: returns `Ok(false)` when the platform or file system cannot do it.
/// An out-of-space error is returned as `Err`, which lets a recorder find out that
/// the disk is too small before the show rather than during it.
pub fn preallocate(file: &File, offset: u64, len: u64) -> io::Result<bool> {
    if len == 0 {
        return Ok(true);
    }
    preallocate_impl(file, offset, len)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn preallocate_impl(file: &File, offset: u64, len: u64) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    // SAFETY: fallocate on a valid, owned file descriptor.
    let rc = unsafe {
        libc::fallocate(
            file.as_raw_fd(),
            libc::FALLOC_FL_KEEP_SIZE,
            offset as libc::off_t,
            len as libc::off_t,
        )
    };
    if rc == 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EOPNOTSUPP) | Some(libc::ENOSYS) | Some(libc::EINVAL) => Ok(false),
        _ => Err(err),
    }
}

#[cfg(target_vendor = "apple")]
fn preallocate_impl(file: &File, offset: u64, len: u64) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    let _ = offset; // F_PEOFPOSMODE allocates from the current physical end of file.
    let mut store = libc::fstore_t {
        fst_flags: libc::F_ALLOCATECONTIG | libc::F_ALLOCATEALL,
        fst_posmode: libc::F_PEOFPOSMODE,
        fst_offset: 0,
        fst_length: len as libc::off_t,
        fst_bytesalloc: 0,
    };
    // SAFETY: F_PREALLOCATE takes a pointer to an fstore_t that lives for the call.
    let mut rc = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PREALLOCATE, &mut store) };
    if rc == -1 {
        // A contiguous extent was not available: accept a fragmented one.
        store.fst_flags = libc::F_ALLOCATEALL;
        // SAFETY: as above.
        rc = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PREALLOCATE, &mut store) };
    }
    if rc != -1 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::ENOSPC) => Err(err),
        _ => Ok(false), // not supported on this volume (exFAT, network shares, ...)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn preallocate_impl(_file: &File, _offset: u64, _len: u64) -> io::Result<bool> {
    Ok(false)
}

/// Make sure the process may hold at least `wanted` files open, raising the soft
/// limit if necessary. Returns the limit in force afterwards.
///
/// A 128-track take keeps 128 audio files open (twice that with a mirror drive) and
/// the default soft limit on macOS is 256.
pub fn raise_open_file_limit(wanted: u64) -> io::Result<u64> {
    raise_open_file_limit_impl(wanted)
}

#[cfg(unix)]
// `rlim_t` is not `u64` on every Unix, so the casts below are needed for portability.
#[allow(clippy::unnecessary_cast)]
fn raise_open_file_limit_impl(wanted: u64) -> io::Result<u64> {
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit writes into the struct we pass.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let current = lim.rlim_cur as u64;
    if current >= wanted {
        return Ok(current);
    }
    #[allow(unused_mut)]
    let mut target = wanted.min(lim.rlim_max as u64);
    // macOS rejects soft limits above OPEN_MAX even when the hard limit is
    // "unlimited".
    #[cfg(target_vendor = "apple")]
    {
        target = target.min(10_240);
    }
    if target <= current {
        return Ok(current);
    }
    lim.rlim_cur = target as libc::rlim_t;
    // SAFETY: setrlimit reads the struct we pass.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lim) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(target)
}

#[cfg(not(unix))]
fn raise_open_file_limit_impl(wanted: u64) -> io::Result<u64> {
    Ok(wanted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn positioned_io_round_trip() {
        let mut f = tempfile::tempfile().unwrap();
        f.write_all(&[0u8; 16]).unwrap();
        write_all_at(&f, b"abcd", 4).unwrap();
        write_all_at(&f, b"xyz", 20).unwrap(); // past the end: extends the file
        let mut buf = [0u8; 8];
        assert_eq!(read_at(&f, &mut buf, 2).unwrap(), 8);
        assert_eq!(&buf, b"\0\0abcd\0\0");
        let mut tail = [0u8; 10];
        assert_eq!(read_at(&f, &mut tail, 18).unwrap(), 5);
        assert_eq!(&tail[..5], b"\0\0xyz");
        assert_eq!(read_at(&f, &mut tail, 1000).unwrap(), 0);
    }

    #[test]
    fn every_sync_mode_succeeds_on_a_regular_file() {
        let mut f = tempfile::tempfile().unwrap();
        f.write_all(b"audio").unwrap();
        for mode in [
            SyncMode::None,
            SyncMode::Flush,
            SyncMode::Barrier,
            SyncMode::Full,
        ] {
            sync_file(&f, mode).unwrap();
        }
    }

    #[test]
    fn preallocation_does_not_change_the_length() {
        let mut f = tempfile::tempfile().unwrap();
        f.write_all(&[1u8; 100]).unwrap();
        let _supported = preallocate(&f, 100, 1 << 20).unwrap();
        assert_eq!(f.metadata().unwrap().len(), 100);
    }

    #[test]
    fn open_file_limit_never_decreases() {
        let before = raise_open_file_limit(1).unwrap();
        let after = raise_open_file_limit(before.saturating_add(16)).unwrap();
        assert!(after >= before);
    }
}
