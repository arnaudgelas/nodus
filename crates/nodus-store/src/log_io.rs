//! The log's I/O points (D-23), behind one small seam, in the same style as
//! [`crate::ckpt_io`].
//!
//! Every mutation the log makes to the filesystem goes through the functions here: directory
//! creation, segment creation, appending bytes, fsyncing a segment, truncating a torn tail,
//! and fsyncing a directory. In non-test builds each is a direct call with no hook, so the
//! production path is unchanged. Under `cfg(test)` a thread-local [`fault::Plan`] can fail
//! the Nth step (and every step after it, modelling a dead process), tear the write at that
//! step, and afterwards apply a power-loss model to whatever was not yet made durable. See
//! `log_crash_tests.rs`.
//!
//! The model is a *simulation*: a process crash is an injected error plus the on-disk state
//! so far; power loss is a post-hoc mutation of the files. It is not `kill -9` of a real
//! process and not a real power cut.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

use crate::fsync::durable_flush;

/// `mkdir -p`. The directory entries it creates are made durable by [`sync_dir`] on the parent.
pub(crate) fn create_dir_all(path: &Path) -> io::Result<()> {
    #[cfg(test)]
    fault::point(fault::Op::Mkdir, path)?;
    fs::create_dir_all(path)
}

/// Opens `path` for append, creating it if needed. Returns whether it was created. A
/// created file's directory entry is not durable until [`sync_dir`] on the parent.
pub(crate) fn open_append(path: &Path) -> io::Result<(File, bool)> {
    let existed = path.exists();
    #[cfg(test)]
    fault::create_point(path, existed)?;
    let f = OpenOptions::new().create(true).append(true).open(path)?;
    Ok((f, !existed))
}

/// Creates (or truncates) `path` for writing. Not durable until [`fsync`] and [`sync_dir`].
pub(crate) fn create_truncate(path: &Path) -> io::Result<File> {
    #[cfg(test)]
    fault::create_point(path, path.exists())?;
    OpenOptions::new().create(true).write(true).truncate(true).open(path)
}

/// Atomically renames `from` over `to`. Not durable until [`sync_dir`].
pub(crate) fn rename(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(test)]
    fault::rename_point(to)?;
    fs::rename(from, to)
}

/// Appends all of `bytes` to `file` (which is `path`). Not durable until [`fsync`].
pub(crate) fn append(file: &mut File, path: &Path, bytes: &[u8]) -> io::Result<()> {
    #[cfg(test)]
    {
        let len_before = file.metadata()?.len();
        match fault::write_point(path, len_before, bytes.len())? {
            fault::WriteAction::Full => {}
            fault::WriteAction::Torn(n) => {
                file.write_all(&bytes[..n])?;
                return Err(fault::crashed());
            }
        }
    }
    #[cfg(not(test))]
    let _ = path;
    file.write_all(bytes)
}

/// Makes the contents of `file` durable (`F_FULLFSYNC` on macOS).
pub(crate) fn fsync(file: &File, path: &Path) -> io::Result<()> {
    #[cfg(test)]
    fault::point(fault::Op::Fsync, path)?;
    durable_flush(file)?;
    #[cfg(test)]
    fault::synced(path);
    #[cfg(not(test))]
    let _ = path;
    Ok(())
}

/// Cuts the file at `path` to `len` bytes. Not durable until [`fsync`] on that file.
pub(crate) fn truncate(path: &Path, len: u64) -> io::Result<()> {
    #[cfg(test)]
    fault::truncate_point(path)?;
    let f = OpenOptions::new().write(true).open(path)?;
    f.set_len(len)
}

/// Opens `path` and makes its contents durable (used after [`truncate`], which has no
/// handle of its own to flush).
pub(crate) fn fsync_path(path: &Path) -> io::Result<()> {
    let f = OpenOptions::new().write(true).open(path)?;
    fsync(&f, path)
}

/// Removes the file at `path`. Not durable until [`sync_dir`] on the parent.
pub(crate) fn remove_file(path: &Path) -> io::Result<()> {
    #[cfg(test)]
    fault::point(fault::Op::Remove, path)?;
    fs::remove_file(path)
}

/// Makes the directory entries of `dir` (creations) durable.
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(test)]
    fault::point(fault::Op::SyncDir, dir)?;
    #[cfg(unix)]
    {
        let d = File::open(dir)?;
        durable_flush(&d)?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    #[cfg(test)]
    fault::dir_synced(dir);
    Ok(())
}

#[cfg(test)]
pub(crate) mod fault {
    use std::cell::RefCell;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Op {
        Mkdir,
        Create,
        Write,
        Fsync,
        SyncDir,
        Truncate,
        Remove,
        Rename,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Tear {
        /// The step does not happen at all.
        None,
        /// If the step is a write, half of the bytes land.
        Half,
        /// If the step is a write, zero bytes land.
        Empty,
    }

    pub struct Plan {
        pub crash_at: usize,
        pub tear: Tear,
    }

    #[derive(Default)]
    pub struct State {
        plan: Option<Plan>,
        pub steps: usize,
        pub crashed: bool,
        pub trace: Vec<(Op, PathBuf)>,
        /// Files with bytes written since their last fsync: (path, length at the last
        /// fsync, i.e. the durable prefix).
        pub unsynced: Vec<(PathBuf, u64)>,
        /// Files created whose directory entry has not been fsynced.
        pub created_unsynced: Vec<PathBuf>,
        /// Truncations not yet fsynced: (path, bytes before the truncation).
        pub pending_truncs: Vec<(PathBuf, Vec<u8>)>,
        /// Renames not yet made durable by a directory fsync: (target, its previous
        /// contents, `None` if it did not exist).
        pub pending_renames: Vec<(PathBuf, Option<Vec<u8>>)>,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
    }

    pub fn crashed() -> io::Error {
        io::Error::other("injected crash")
    }

    /// Installs a plan (or `None` to just trace) and resets all state.
    pub fn install(plan: Option<Plan>) {
        STATE.with(|s| *s.borrow_mut() = State { plan, ..State::default() });
    }

    /// Removes and returns the state accumulated since [`install`].
    pub fn take() -> State {
        STATE.with(|s| std::mem::take(&mut *s.borrow_mut()))
    }

    fn step(op: Op, path: &Path) -> io::Result<bool> {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            if s.crashed {
                return Err(crashed());
            }
            let n = s.steps;
            s.steps += 1;
            s.trace.push((op, path.to_path_buf()));
            if s.plan.as_ref().is_some_and(|p| p.crash_at == n) {
                s.crashed = true;
                return Ok(true);
            }
            Ok(false)
        })
    }

    pub fn point(op: Op, path: &Path) -> io::Result<()> {
        if step(op, path)? {
            return Err(crashed());
        }
        Ok(())
    }

    pub fn create_point(path: &Path, existed: bool) -> io::Result<()> {
        point(Op::Create, path)?;
        if !existed {
            STATE.with(|s| s.borrow_mut().created_unsynced.push(path.to_path_buf()));
        }
        Ok(())
    }

    pub fn truncate_point(path: &Path) -> io::Result<()> {
        if step(Op::Truncate, path)? {
            return Err(crashed());
        }
        let old = fs::read(path).unwrap_or_default();
        STATE.with(|s| s.borrow_mut().pending_truncs.push((path.to_path_buf(), old)));
        Ok(())
    }

    pub fn rename_point(to: &Path) -> io::Result<()> {
        if step(Op::Rename, to)? {
            return Err(crashed());
        }
        let old = fs::read(to).ok();
        STATE.with(|s| s.borrow_mut().pending_renames.push((to.to_path_buf(), old)));
        Ok(())
    }

    pub enum WriteAction {
        Full,
        Torn(usize),
    }

    fn mark_unsynced(s: &mut State, path: &Path, len_before: u64) {
        if !s.unsynced.iter().any(|(p, _)| p == path) {
            s.unsynced.push((path.to_path_buf(), len_before));
        }
    }

    pub fn write_point(path: &Path, len_before: u64, nbytes: usize) -> io::Result<WriteAction> {
        if step(Op::Write, path)? {
            let tear = STATE.with(|s| s.borrow().plan.as_ref().map(|p| p.tear)).unwrap();
            return match tear {
                Tear::None => Err(crashed()),
                Tear::Half => {
                    STATE.with(|s| mark_unsynced(&mut s.borrow_mut(), path, len_before));
                    Ok(WriteAction::Torn(nbytes / 2))
                }
                Tear::Empty => {
                    STATE.with(|s| mark_unsynced(&mut s.borrow_mut(), path, len_before));
                    Ok(WriteAction::Torn(0))
                }
            };
        }
        STATE.with(|s| mark_unsynced(&mut s.borrow_mut(), path, len_before));
        Ok(WriteAction::Full)
    }

    pub fn synced(path: &Path) {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.unsynced.retain(|(p, _)| p != path);
            s.pending_truncs.retain(|(p, _)| p != path);
        });
    }

    pub fn dir_synced(dir: &Path) {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.created_unsynced.retain(|p| p.parent() != Some(dir));
            s.pending_renames.retain(|(p, _)| p.parent() != Some(dir));
        });
    }
}
