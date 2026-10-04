//! The checkpoint writer's I/O points (D-24 write protocol), behind one small seam.
//!
//! Every mutation `CheckpointStore::save` makes to the filesystem goes through the
//! functions here, so a test build can crash the save at each one. In non-test builds the
//! functions are direct calls with no hook. Under `cfg(test)` a thread-local [`fault::Plan`]
//! can fail the Nth step (and every step after it, modelling a dead process), tear the
//! write at that step, and afterwards apply a power-loss model to whatever was not yet made
//! durable. See `checkpoint.rs`'s `crash_tests` module.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

use crate::fsync::durable_flush;

/// `mkdir -p`. (Directory entries it creates are made durable by [`sync_dir`] on the parent.)
pub(crate) fn create_dir_all(path: &Path) -> io::Result<()> {
    #[cfg(test)]
    fault::point(fault::Op::Mkdir, path)?;
    fs::create_dir_all(path)
}

/// Creates/truncates `path`, writes all of `bytes`, and makes the *contents* durable
/// (`F_FULLFSYNC` on macOS). Two injectable steps: the write, then the fsync. The new
/// directory entry is not durable until [`sync_dir`] on the parent.
pub(crate) fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_bytes_synced(path, bytes, false)
}

fn create_output(path: &Path, new_file: bool) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.write(true);
    if new_file {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    options.open(path)
}

fn write_bytes_synced(path: &Path, bytes: &[u8], new_file: bool) -> io::Result<()> {
    #[cfg(test)]
    let bytes_to_write = match fault::write_point(path, bytes)? {
        fault::WriteAction::Full => bytes,
        fault::WriteAction::Torn(n) => {
            // Torn write: a prefix lands, then the process dies before fsync.
            create_output(path, new_file)?.write_all(&bytes[..n])?;
            return Err(fault::crashed());
        }
    };
    #[cfg(not(test))]
    let bytes_to_write = bytes;
    let mut f = create_output(path, new_file)?;
    f.write_all(bytes_to_write)?;
    #[cfg(test)]
    fault::point(fault::Op::Fsync, path)?;
    durable_flush(&f)?;
    #[cfg(test)]
    fault::synced(path);
    Ok(())
}

/// Creates a fresh checkpoint data file and streams it before a durable flush.
/// Never truncates an existing file: this also rejects filesystem-normalized name
/// aliases inside an unpublished checkpoint. MANIFEST staging uses [`write_synced`].
/// Only an explicitly installed test fault/trace session collects the body for
/// precise half-write simulation. Ordinary unit tests and production both stream.
pub(crate) fn write_synced_with(
    path: &Path,
    write: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<()> {
    #[cfg(test)]
    if fault::active() {
        let mut bytes = Vec::new();
        write(&mut bytes)?;
        return write_bytes_synced(path, &bytes, true);
    }
    let mut f = create_output(path, true)?;
    write(&mut f)?;
    durable_flush(&f)
}

/// Makes the directory entries of `dir` (creations, renames) durable.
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
        // Windows cannot open a directory as a File; NTFS journals metadata, so there is
        // no equivalent call to make here. Not a guarantee this crate gives on Windows.
        let _ = dir;
    }
    #[cfg(test)]
    fault::dir_synced(dir);
    Ok(())
}

/// `rename(2)`. Atomic, but not durable until [`sync_dir`] on the destination's parent.
pub(crate) fn rename(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(test)]
    fault::rename_point(from, to)?;
    fs::rename(from, to)
}

#[cfg(test)]
pub(crate) mod fault {
    use std::cell::RefCell;
    use std::io;
    use std::path::{Path, PathBuf};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Op {
        Mkdir,
        Write,
        Fsync,
        SyncDir,
        Rename,
    }

    /// What to do at the step numbered `crash_at` (0-based, counting every injectable step).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Tear {
        /// The step does not happen at all.
        None,
        /// If the step is a write, half of the bytes land (non-empty files only).
        Half,
        /// If the step is a write, zero bytes land (file exists, empty).
        Empty,
    }

    pub struct Plan {
        pub crash_at: usize,
        pub tear: Tear,
    }

    #[derive(Default)]
    pub struct State {
        plan: Option<Plan>,
        installed: bool,
        pub steps: usize,
        pub crashed: bool,
        pub trace: Vec<(Op, PathBuf)>,
        /// Files whose contents were written but not yet fsynced.
        pub unsynced_files: Vec<PathBuf>,
        /// Directories with creations/renames not yet fsynced.
        pub unsynced_dirs: Vec<PathBuf>,
        /// Renames whose directory is not yet synced: (destination, previous content).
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
        STATE.with(|s| {
            *s.borrow_mut() = State {
                plan,
                installed: true,
                ..State::default()
            }
        });
    }

    pub fn active() -> bool {
        STATE.with(|s| s.borrow().installed)
    }

    /// Removes and returns the state accumulated since [`install`].
    pub fn take() -> State {
        STATE.with(|s| std::mem::take(&mut *s.borrow_mut()))
    }

    fn step(op: Op, path: &Path) -> io::Result<bool> {
        // Returns Ok(true) if this is the planned crash step.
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
        if op == Op::Mkdir {
            STATE.with(|s| {
                s.borrow_mut()
                    .unsynced_dirs
                    .push(path.parent().unwrap_or(path).to_path_buf())
            });
        }
        Ok(())
    }

    pub enum WriteAction {
        Full,
        Torn(usize),
    }

    pub fn write_point(path: &Path, bytes: &[u8]) -> io::Result<WriteAction> {
        if step(Op::Write, path)? {
            let tear = STATE.with(|s| s.borrow().plan.as_ref().map(|p| p.tear)).unwrap();
            return match tear {
                Tear::None => Err(crashed()),
                Tear::Half => {
                    STATE.with(|s| s.borrow_mut().unsynced_files.push(path.to_path_buf()));
                    Ok(WriteAction::Torn(bytes.len() / 2))
                }
                Tear::Empty => {
                    STATE.with(|s| s.borrow_mut().unsynced_files.push(path.to_path_buf()));
                    Ok(WriteAction::Torn(0))
                }
            };
        }
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.unsynced_files.push(path.to_path_buf());
            s.unsynced_dirs.push(path.parent().unwrap().to_path_buf());
        });
        Ok(WriteAction::Full)
    }

    pub fn synced(path: &Path) {
        STATE.with(|s| s.borrow_mut().unsynced_files.retain(|p| p != path));
    }

    pub fn dir_synced(dir: &Path) {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.unsynced_dirs.retain(|p| p != dir);
            s.pending_renames.retain(|(d, _)| d.parent() != Some(dir));
        });
    }

    pub fn rename_point(from: &Path, to: &Path) -> io::Result<()> {
        if step(Op::Rename, to)? {
            return Err(crashed());
        }
        let old = std::fs::read(to).ok();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.pending_renames.push((to.to_path_buf(), old));
            s.unsynced_files.retain(|p| p != from);
        });
        Ok(())
    }
}
