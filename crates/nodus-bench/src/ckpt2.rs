//! Two-process checkpoint measurement (T-051/T-052 follow-up).
//!
//! `checkpoint --phase all` builds, saves and loads in one process, so its load peak RSS is
//! the build's peak plus a little (`load_rss_isolated=false`). This subcommand separates the
//! halves for real:
//!
//! - **process A** (`--mode a`): builds the database from `--path`, saves it to `--dir`, and
//!   exits. Its peak RSS is the build/save figure. It is [`crate::checkpoint::run`] with
//!   [`Phase::BuildSave`], unchanged.
//! - **process B** (`--mode b`): a fresh process that does nothing but open `--dir` and
//!   `load`. It reports its *own* peak RSS before and right after the load, the load wall
//!   time, and then (after the RSS reading is taken, so the check cannot pollute it) verifies
//!   the loaded relation against the **input file**, an independent source, not against
//!   process A's memory: every `(row, col)` entry of the loaded relation must equal the
//!   dataset's, and the allocator slot count must equal `|V|`.
//! - **`--mode both`** (default) is the orchestrator: it spawns A once (`--a-reps` times if
//!   asked) and then B `--reps` times, measuring each child's wall time from the outside, and
//!   prints every child's record plus a median/min/max summary.
//!
//! Caveat that no flag removes: B reads a file A wrote seconds earlier, so on macOS the load
//! comes from the page cache, not the disk (`purge` needs root; not used). Load times are
//! therefore the CPU/parse/allocate cost of the loader with warm I/O, not a cold-disk figure.
//!
//! `--kind structural` and `--kind hyper` are supported.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use nodus_core::Context;
use nodus_store::checkpoint::CheckpointStore;

use crate::build::{Kind, REL};
use crate::checkpoint::{self, Phase};
use crate::followups::{flag, has, parse_flag, Stat};
use crate::gen::{Family, SizeDist};
use crate::meter;
use crate::report;

const USAGE: &str = "\
nodus-bench ckpt2 --path FILE --dir DIR [--kind structural|hyper] [--mode a|b|both]
                  [--reps R] [--a-reps N] [--label TEXT] [--keep]
    a    build FILE and save to DIR, then exit
    b    load DIR in this (fresh) process, report its peak RSS and wall time, verify against FILE
    both spawn A then B x R as child processes (default)
";

fn kind_of(args: &[String]) -> Result<Kind, String> {
    let k = flag(args, "--kind").unwrap_or("structural");
    match Kind::parse(k) {
        Some(k @ (Kind::Structural | Kind::Hyper)) => Ok(k),
        _ => Err(format!("ckpt2 supports --kind structural|hyper, got {k}")),
    }
}

fn num_after(line: &str, key: &str) -> Option<f64> {
    let i = line.find(key)? + key.len();
    let rest = &line[i..];
    let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == 'e' || c == 'E' || c == '+')).unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// Entries the dataset says the relation must hold, sorted: `(row, col)` slots.
fn expected(kind: Kind, path: &Path) -> Result<(u64, Vec<(u64, u64)>), String> {
    match kind {
        Kind::Structural => {
            let g = crate::load::load(path, None).map_err(|e| e.to_string())?;
            Ok((g.n_vertices, g.edges))
        }
        Kind::Hyper => {
            let h = crate::load::load_hif(path).map_err(|e| e.to_string())?;
            let mut v: Vec<(u64, u64)> = Vec::with_capacity(h.memberships());
            for (i, e) in h.edges.iter().enumerate() {
                for &x in e {
                    v.push((x, i as u64));
                }
            }
            v.sort_unstable();
            Ok((h.n_vertices, v))
        }
        _ => Err("unsupported kind".into()),
    }
}

fn run_a(args: &[String]) -> Result<(), String> {
    let kind = kind_of(args)?;
    let path = flag(args, "--path").ok_or(USAGE)?.to_string();
    let dir = PathBuf::from(flag(args, "--dir").ok_or(USAGE)?);
    let _ = std::fs::remove_dir_all(&dir);
    let r = checkpoint::run(checkpoint::Config {
        kind,
        family: Family::ErdosRenyi,
        sizes: SizeDist::Uniform(2, 8),
        n_vertices: 0,
        n_edges: 0,
        seed: 1,
        path: Some(path),
        dir,
        with_column: false,
        phase: Phase::BuildSave,
        cleanup: false,
    });
    println!("{}", report::checkpoint_json(&r));
    Ok(())
}

fn run_b(args: &[String]) -> Result<(), String> {
    let kind = kind_of(args)?;
    let path = flag(args, "--path").ok_or(USAGE)?;
    let dir = PathBuf::from(flag(args, "--dir").ok_or(USAGE)?);
    let label = flag(args, "--label").unwrap_or("");
    let (file_bytes, file_count) = checkpoint::dir_size(&dir);
    let rss_before = meter::peak_rss_bytes();
    let ctx = Context::new();
    let store = CheckpointStore::open(&dir).map_err(|e| e.to_string())?;
    meter::reset_peak_live();
    let live_before = meter::live_bytes();
    let t = Instant::now();
    let loaded = store.load(&ctx).map_err(|e| format!("load failed: {e}"))?.ok_or("no checkpoint in the store")?;
    let load_ms = t.elapsed().as_secs_f64() * 1e3;
    let rss_after = meter::peak_rss_bytes();
    let peak_live_delta = meter::peak_live_bytes() - live_before;

    // Verification (after the RSS reading): the loaded entries against the input file.
    let snap = loaded.snapshot();
    let (n_vertices, want) = expected(kind, Path::new(path))?;
    let mut got: Vec<(u64, u64)> = match kind {
        Kind::Structural => snap.structural(REL).ok_or("structural relation missing")?.entries(),
        _ => snap.hyper(REL).ok_or("hyper relation missing")?.role_entries(Kind::Hyper.roles()[0]).ok_or("role missing")?,
    };
    got.sort_unstable();
    let slots = snap.vertex_allocator().gens().len() as u64;
    let (verified, detail) = if slots != n_vertices {
        (false, format!("vertex slots {slots} != {n_vertices}"))
    } else if got != want {
        (false, format!("entry sets differ ({} vs {})", got.len(), want.len()))
    } else {
        (true, format!("{} entries equal the input file's, {} vertex slots", got.len(), slots))
    };
    let rss_after_verify = meter::peak_rss_bytes();
    println!(
        "{{\"record\":\"ckpt2_load\",\"label\":\"{}\",\"kind\":\"{}\",\"path\":\"{}\",\"file_bytes\":{},\"file_count\":{},\"load_ms\":{:.3},\"rss_before_load\":{},\"rss_after_load\":{},\"load_rss_delta\":{},\"load_peak_live_delta\":{},\"rss_after_verify\":{},\"stored_entries\":{},\"load_rss_isolated\":true,\"verified\":{},\"verify_detail\":\"{}\"}}",
        label, kind.name(), path.replace('"', "'"), file_bytes, file_count, load_ms, rss_before, rss_after,
        rss_after.saturating_sub(rss_before), peak_live_delta, rss_after_verify, got.len(), verified, detail
    );
    if verified {
        Ok(())
    } else {
        Err(format!("verification failed: {detail}"))
    }
}

fn spawn(args: &[String], mode: &str) -> Result<(String, f64), String> {
    // Drop the parent's --mode; the child gets its own.
    let mut full: Vec<String> = Vec::new();
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
            continue;
        }
        if a == "--mode" {
            skip = true;
            continue;
        }
        full.push(a.clone());
    }
    let mut cmd2 = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    cmd2.arg("ckpt2").arg("--mode").arg(mode).args(&full).stdout(Stdio::piped()).stderr(Stdio::inherit());
    let t = Instant::now();
    let out = cmd2.output().map_err(|e| e.to_string())?;
    let wall = t.elapsed().as_secs_f64() * 1e3;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    if !out.status.success() {
        return Err(format!("child `{mode}` failed ({}): {text}", out.status));
    }
    Ok((text, wall))
}

/// CLI entry: `ckpt2`.
pub fn cli(args: &[String]) -> Result<(), String> {
    if has(args, "--help") || has(args, "-h") {
        print!("{USAGE}");
        return Ok(());
    }
    match flag(args, "--mode").unwrap_or("both") {
        "a" => return run_a(args),
        "b" => return run_b(args),
        "both" => {}
        m => return Err(format!("unknown mode {m}")),
    }
    let reps: usize = parse_flag(args, "--reps", 3)?;
    let a_reps: usize = parse_flag(args, "--a-reps", 1)?;
    let dir = flag(args, "--dir").ok_or(USAGE)?.to_string();
    let (mut a_wall, mut a_rss_build, mut a_rss_save, mut a_save) = (vec![], vec![], vec![], vec![]);
    for _ in 0..a_reps {
        let (out, wall) = spawn(args, "a")?;
        print!("{}", out.lines().map(|l| format!("{{\"proc\":\"A\",\"wall_ms\":{wall:.0},\"rec\":{l}}}\n")).collect::<String>());
        a_wall.push(wall);
        for l in out.lines() {
            a_rss_build.extend(num_after(l, "\"rss_after_build\":"));
            a_rss_save.extend(num_after(l, "\"rss_after_save\":"));
            a_save.extend(num_after(l, "\"save_ms\":"));
        }
    }
    let (mut b_wall, mut b_load, mut b_rss, mut b_delta) = (vec![], vec![], vec![], vec![]);
    for _ in 0..reps {
        let (out, wall) = spawn(args, "b")?;
        print!("{}", out.lines().map(|l| format!("{{\"proc\":\"B\",\"wall_ms\":{wall:.0},\"rec\":{l}}}\n")).collect::<String>());
        b_wall.push(wall);
        for l in out.lines() {
            b_load.extend(num_after(l, "\"load_ms\":"));
            b_rss.extend(num_after(l, "\"rss_after_load\":"));
            b_delta.extend(num_after(l, "\"load_rss_delta\":"));
        }
    }
    println!(
        "{{\"record\":\"ckpt2_summary\",\"label\":\"{}\",\"path\":\"{}\",\"a_reps\":{},\"b_reps\":{},\"a_wall_ms\":{},\"a_save_ms\":{},\"a_rss_after_build\":{},\"a_rss_after_save\":{},\"b_wall_ms\":{},\"b_load_ms\":{},\"b_rss_after_load\":{},\"b_load_rss_delta\":{}}}",
        flag(args, "--label").unwrap_or(""),
        flag(args, "--path").unwrap_or("").replace('"', "'"),
        a_reps, reps,
        Stat::of(&a_wall).json(), Stat::of(&a_save).json(), Stat::of(&a_rss_build).json(), Stat::of(&a_rss_save).json(),
        Stat::of(&b_wall).json(), Stat::of(&b_load).json(), Stat::of(&b_rss).json(), Stat::of(&b_delta).json()
    );
    if !has(args, "--keep") {
        let _ = std::fs::remove_dir_all(&dir);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn num_after_parses_json_numbers() {
        let l = "{\"a\":1.5,\"load_ms\":12.25,\"b\":3}";
        assert_eq!(num_after(l, "\"load_ms\":"), Some(12.25));
        assert_eq!(num_after(l, "\"nope\":"), None);
    }
}
