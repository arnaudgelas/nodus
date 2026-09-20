//! Durable-flush helper (D-23: "`fsync` per commit or group commit; **`F_FULLFSYNC` on
//! macOS** (plain `fsync` does not flush the drive cache)").
//!
//! On Apple platforms, `fsync(2)` only pushes data out of the process into the OS page
//! cache / the drive's write queue — it does **not** ask the drive to flush its own volatile
//! write cache to stable storage, so a power loss right after a "successful" `fsync` can
//! still lose the write. Apple's own documentation is explicit that `F_FULLFSYNC` (an
//! `fcntl` command, not a different syscall) is required for that stronger guarantee. Linux
//! (and other unix-likes we don't specifically special-case) get the ordinary `fsync`
//! behaviour via [`std::fs::File::sync_all`], which the design doc calls out as already
//! sufficient there.
//!
//! `libc` is already present in the workspace's resolved dependency graph (it is a
//! transitive dependency of `graphblas-sys`) and its licence (MIT/Apache-2.0) is on the
//! `deny.toml` D-01 allow-list, so `nodus-store` taking a direct `libc` dependency for this
//! one `fcntl` call does not introduce a new licence question.

use std::fs::File;
use std::io;

/// Durably flushes `file`'s previously-written bytes to stable storage.
///
/// On macOS this issues `fcntl(fd, F_FULLFSYNC)`, which asks the drive itself to flush its
/// write cache (see module docs). If `F_FULLFSYNC` is refused by the underlying filesystem
/// (some virtual/network filesystems return `ENOTTY`/`EINVAL` for it), this falls back to
/// `sync_all` rather than failing the write outright — a documented, conservative choice:
/// we prefer "best available durability on this filesystem" over turning every commit into
/// a hard error on filesystems that cannot honour the stronger guarantee.
///
/// On every other platform this is exactly [`File::sync_all`].
pub fn durable_flush(file: &File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::io::AsRawFd;
        // SAFETY: `file.as_raw_fd()` is a valid, open file descriptor for the lifetime of
        // this call (borrowed from `file`, which outlives the call), and `F_FULLFSYNC`
        // takes no pointer argument, so this is a plain-old blocking `fcntl` with no memory
        // safety hazard beyond the FFI call boundary itself.
        let ret = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC) };
        if ret == 0 {
            return Ok(());
        }
        // Fall back to a plain fsync for filesystems that don't support F_FULLFSYNC.
        file.sync_all()
    }

    #[cfg(not(target_os = "macos"))]
    {
        file.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::temp_dir;
    use std::io::Write;

    #[test]
    fn durable_flush_succeeds_on_a_real_file() {
        let dir = temp_dir();
        let path = dir.join("fsync_test.bin");
        let mut file = File::create(&path).unwrap();
        file.write_all(b"hello").unwrap();
        durable_flush(&file).unwrap();
    }
}
