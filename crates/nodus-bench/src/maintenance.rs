//! v1 maintenance lane measurements: the cost of the **opt-in** compaction and slot-retirement
//! policies against the default `EveryCommit`/`Immediate` configuration
//! (`docs/design/06-concurrency-v1.md` sections 2 and 3).
//!
//! `nodus-bench maintenance [--edges N] [--commits K] [--batch B] [--calls C] [--seed S] [--json]`
//!
//! For each configuration the harness builds the same generated `Structural` relation (in one
//! commit, under `EveryCommit`), switches to the configuration under test, then times `K`
//! commits of `B` fresh random edges each. It reports commit latency percentiles, the level
//! count the policy left, the one-hop read cost at that level count, and what the compactor did.
//! A second section pins a snapshot and churns vertex slots to show the slot-space cost of
//! epoch retirement.
//!
//! Numbers are only meaningful from a `--release` build, on a quiet machine, and describe the
//! recorded engine revision. They are measurements, not a throughput guarantee, and they
//! deliberately do not argue for changing the default (design: OLTP tiering stays opt-in until
//! P-005 shows OLTP-like writes).

use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nodus_core::{CompactionPolicy, Database, SlotReusePolicy};

use crate::build;
use crate::gen::{self, Family};
use crate::rng::Rng;

/// One configuration under test.
#[derive(Clone, Copy)]
struct Config {
    name: &'static str,
    foreground: CompactionPolicy,
    /// `Some(policy)`: a background compactor runs this policy every millisecond.
    background: Option<CompactionPolicy>,
    /// Compactor interval in milliseconds.
    interval_ms: u64,
    /// Use `spawn_compactor_on_commit` (wake-on-commit) instead of a plain interval timer.
    wake: bool,
}

fn configs() -> Vec<Config> {
    vec![
        Config {
            name: "every-commit (default)",
            foreground: CompactionPolicy::EveryCommit,
            background: None,
            interval_ms: 1,
            wake: false,
        },
        Config {
            name: "tiered:4:4 (foreground)",
            foreground: CompactionPolicy::size_tiered(4, 4),
            background: None,
            interval_ms: 1,
            wake: false,
        },
        Config {
            name: "deferred:8 + background full",
            foreground: CompactionPolicy::deferred(8),
            background: Some(CompactionPolicy::EveryCommit),
            interval_ms: 1,
            wake: false,
        },
        Config {
            name: "deferred:8 + background tiered:4:2",
            foreground: CompactionPolicy::deferred(8),
            background: Some(CompactionPolicy::size_tiered(4, 2)),
            interval_ms: 1,
            wake: false,
        },
        Config {
            name: "deferred:8 + bg full, 50 ms timer",
            foreground: CompactionPolicy::deferred(8),
            background: Some(CompactionPolicy::EveryCommit),
            interval_ms: 50,
            wake: false,
        },
        Config {
            name: "deferred:8 + bg full, 50 ms + wake",
            foreground: CompactionPolicy::deferred(8),
            background: Some(CompactionPolicy::EveryCommit),
            interval_ms: 50,
            wake: true,
        },
    ]
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

struct Row {
    name: &'static str,
    p50_us: f64,
    p99_us: f64,
    max_us: f64,
    total_ms: f64,
    final_levels: usize,
    max_levels: usize,
    onehop_ns: f64,
    bg_runs: u64,
    bg_merges_applied: u64,
    bg_merges_stale: u64,
    /// Commits that ran a merge on the committing thread (backpressure or tiering).
    fg_merge_commits: usize,
}

fn run_one(
    cfg: Config,
    n_vertices: u64,
    edges: u64,
    commits: usize,
    batch: usize,
    calls: usize,
    seed: u64,
) -> Result<Row, String> {
    let graph = gen::generate(Family::ErdosRenyi, n_vertices, edges, seed);
    let db = Arc::new(Database::new());
    let ids = build::structural(&db, &graph, 1).map_err(|e| e.to_string())?;
    db.set_policy(cfg.foreground);
    let interval = Duration::from_millis(cfg.interval_ms);
    let compactor = cfg.background.map(|p| {
        if cfg.wake {
            db.spawn_compactor_on_commit(p, interval)
        } else {
            db.spawn_compactor(p, interval)
        }
    });

    let mut rng = Rng::new(seed ^ 0xC0FFEE);
    let mut lat = Vec::with_capacity(commits);
    let mut max_levels = 0usize;
    let mut fg_merge_commits = 0usize;
    let t_all = Instant::now();
    for _ in 0..commits {
        let pairs: Vec<(u64, u64)> = (0..batch)
            .map(|_| (rng.next_u64() % n_vertices, rng.next_u64() % n_vertices))
            .collect();
        let t = Instant::now();
        let stats = db
            .commit_with_stats(|w| {
                let verts = w.vertex_allocator().clone();
                let rel = w.structural_mut(build::REL).expect("declared");
                for &(s, t) in &pairs {
                    rel.add_edge(&verts, ids[s as usize], ids[t as usize])?;
                }
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        fg_merge_commits += usize::from(stats.compactions > 0);
        lat.push(t.elapsed().as_secs_f64() * 1e6);
        max_levels = max_levels.max(
            db.read()
                .structural(build::REL)
                .map_or(0, |r| r.levels().len()),
        );
    }
    let total_ms = t_all.elapsed().as_secs_f64() * 1e3;
    let stats = compactor.map(|c| c.stop());

    // Read cost at whatever level count the policy left (no merging can happen from here on).
    let snap = db.read();
    let rel = snap.structural(build::REL).ok_or("relation missing")?;
    let final_levels = rel.levels().len();
    let verts = snap.vertex_allocator();
    let mut probe = Rng::new(seed ^ 0xBEEF);
    let probes: Vec<usize> = (0..calls)
        .map(|_| (probe.next_u64() % n_vertices) as usize)
        .collect();
    let mut sink = 0usize;
    for &v in probes.iter().take(calls.min(200)) {
        sink += rel
            .neighbours_out(verts, ids[v])
            .map_err(|e| e.to_string())?
            .len(); // warm
    }
    let t = Instant::now();
    for &v in &probes {
        sink += rel
            .neighbours_out(verts, ids[v])
            .map_err(|e| e.to_string())?
            .len();
    }
    let onehop_ns = t.elapsed().as_secs_f64() * 1e9 / calls.max(1) as f64;
    std::hint::black_box(sink);

    lat.sort_by(f64::total_cmp);
    Ok(Row {
        name: cfg.name,
        p50_us: pct(&lat, 0.5),
        p99_us: pct(&lat, 0.99),
        max_us: lat.last().copied().unwrap_or(0.0),
        total_ms,
        final_levels,
        max_levels,
        onehop_ns,
        bg_runs: stats.map_or(0, |s| s.runs),
        bg_merges_applied: stats.map_or(0, |s| s.merges_applied),
        bg_merges_stale: stats.map_or(0, |s| s.merges_stale),
        fg_merge_commits,
    })
}

/// Slot-space cost of epoch retirement: churn `cycles` rounds of (free `per_round` vertices, mint
/// `per_round` new ones) while one reader holds the starting snapshot, then release it.
fn retirement_churn(
    reuse: SlotReusePolicy,
    live: usize,
    per_round: usize,
    rounds: usize,
    pinned: bool,
) -> Result<(usize, usize, usize), String> {
    let db = Database::with_options(CompactionPolicy::EveryCommit, reuse);
    let mut ids = Vec::new();
    db.commit(|w| {
        for _ in 0..live {
            ids.push(w.vertex_allocator_mut().allocate_id());
        }
        Ok(())
    })
    .map_err(|e| e.to_string())?;
    let pin = pinned.then(|| db.read());
    for r in 0..rounds {
        let start = (r * per_round) % live;
        db.commit(|w| {
            for k in 0..per_round {
                let i = (start + k) % live;
                let slot = w
                    .vertex_allocator()
                    .resolve(ids[i])
                    .map_err(|e| e.to_string())
                    .expect("live");
                w.vertex_allocator_mut().free(slot);
            }
            for k in 0..per_round {
                ids[(start + k) % live] = w.vertex_allocator_mut().allocate_id();
            }
            Ok(())
        })
        .map_err(|e| e.to_string())?;
    }
    let during = db.read().vertex_allocator().slot_count();
    drop(pin);
    // One more commit: with the pin gone, retired slots are released for reuse.
    db.commit(|_| Ok(())).map_err(|e| e.to_string())?;
    let pending_after = db.read().vertex_allocator().retired_slots().len();
    Ok((
        during,
        db.read().vertex_allocator().slot_count(),
        pending_after,
    ))
}

/// `nodus-bench maintenance ...`
pub fn cli(args: &[String]) -> Result<(), String> {
    let (mut edges, mut commits, mut batch, mut calls, mut seed, mut json) =
        (1_000_000u64, 400usize, 1usize, 20_000usize, 1u64, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |f: &str| {
            it.next()
                .ok_or(format!("{f} needs a value"))?
                .parse::<u64>()
                .map_err(|_| format!("bad {f}"))
        };
        match a.as_str() {
            "--json" => json = true,
            "--edges" => edges = val("--edges")?,
            "--commits" => commits = val("--commits")? as usize,
            "--batch" => batch = val("--batch")? as usize,
            "--calls" => calls = val("--calls")? as usize,
            "--seed" => seed = val("--seed")?,
            other => return Err(format!("unknown option {other}")),
        }
    }
    let n_vertices = (edges / 10).max(2);
    if !json {
        println!("maintenance: {edges} edges / {n_vertices} vertices, {commits} commits x {batch} edge(s), {calls} one-hop probes");
        println!(
            "{:<36} {:>9} {:>9} {:>10} {:>10} {:>6} {:>6} {:>10}  bg(runs/applied/stale) fg-merge-commits",
            "configuration", "p50 us", "p99 us", "max us", "total ms", "lvls", "max", "1hop ns"
        );
    }
    for cfg in configs() {
        let r = run_one(cfg, n_vertices, edges, commits, batch, calls, seed)?;
        if json {
            println!(
                "{{\"config\":\"{}\",\"edges\":{edges},\"commits\":{commits},\"batch\":{batch},\"p50_us\":{:.1},\"p99_us\":{:.1},\"max_us\":{:.1},\"total_ms\":{:.1},\"final_levels\":{},\"max_levels\":{},\"onehop_ns\":{:.1},\"bg_runs\":{},\"bg_merges_applied\":{},\"bg_merges_stale\":{},\"fg_merge_commits\":{}}}",
                r.name, r.p50_us, r.p99_us, r.max_us, r.total_ms, r.final_levels, r.max_levels, r.onehop_ns, r.bg_runs, r.bg_merges_applied, r.bg_merges_stale, r.fg_merge_commits
            );
        } else {
            println!(
                "{:<36} {:>9.1} {:>9.1} {:>10.1} {:>10.1} {:>6} {:>6} {:>10.1}  {}/{}/{}  {}",
                r.name,
                r.p50_us,
                r.p99_us,
                r.max_us,
                r.total_ms,
                r.final_levels,
                r.max_levels,
                r.onehop_ns,
                r.bg_runs,
                r.bg_merges_applied,
                r.bg_merges_stale,
                r.fg_merge_commits
            );
        }
    }

    let (live, per_round, rounds) = (10_000usize, 1_000usize, 50usize);
    if !json {
        println!("\nslot churn: {live} live vertices, {rounds} rounds x ({per_round} freed + {per_round} minted); slots minted while pinned / after release / pending after");
    }
    for (label, reuse, pinned) in [
        ("immediate, no pin", SlotReusePolicy::Immediate, false),
        ("immediate, reader pinned", SlotReusePolicy::Immediate, true),
        (
            "epoch-retired, no pin",
            SlotReusePolicy::EpochRetired,
            false,
        ),
        (
            "epoch-retired, reader pinned",
            SlotReusePolicy::EpochRetired,
            true,
        ),
    ] {
        let (during, after, pending) = retirement_churn(reuse, live, per_round, rounds, pinned)?;
        if json {
            println!("{{\"slot_churn\":\"{label}\",\"slots_during\":{during},\"slots_after\":{after},\"pending_after\":{pending}}}");
        } else {
            println!("{label:<32} {during:>8} {after:>8} {pending:>8}");
        }
    }
    Ok(())
}

/// Entry point used by `followups::dispatch`-style routing in `main`.
pub fn dispatch(args: &[String]) -> Option<ExitCode> {
    if args.first().map(String::as_str) != Some("maintenance") {
        return None;
    }
    Some(match cli(&args[1..]) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    })
}
