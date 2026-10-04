//! `nodus-bench` CLI.
//!
//! ```text
//! nodus-bench memory  [options]   one memory-model configuration -> one JSON record
//! nodus-bench split   [options]   the matrix/gather split per query class
//! nodus-bench gen     [options]   generate a graph and print its shape (no engine work)
//! nodus-bench load --path P       load a local dataset and print its shape
//! nodus-bench quick               the CI sweep: every kind, small, under a minute
//! ```
//!
//! Every subcommand writes newline-delimited JSON to stdout when `--json` is given, and a
//! readable table otherwise. Numbers are only meaningful from a `--release` build; the
//! binary says so on stderr when it detects a debug build.

use nodus_bench::build::Kind;
use nodus_bench::checkpoint;
use nodus_bench::gen::{self, Family, SizeDist};
use nodus_bench::memory::{self, ColumnType, Config, Source};
use nodus_bench::report;
use nodus_bench::{load, split};
use nodus_core::{Column, CompactionPolicy, Database, Value};
use std::process::ExitCode;

const USAGE: &str = "\
nodus-bench — T-005 harness / T-085 memory model

USAGE:
    nodus-bench <command> [options]

COMMANDS:
    memory      measure one memory-model configuration
    split       measure the matrix/gather split per query class
    readpath    T-026/T-027/T-029/T-031: before/after for the read-path operators
    gen         generate a synthetic graph and print its shape
    load        load a local MatrixMarket/SNAP file and print its shape
    checkpoint  time and memory-profile a D-24 save/load round trip (T-051/T-052)
    quick       the CI sweep (every relation kind, small, < 1 minute)

COMMON OPTIONS:
    --json                  newline-delimited JSON instead of a table
    --seed N                generator seed (default 1)
    --vertices N            vertices (default edges/10)
    --edges N               binary edges, or memberships for --kind hyper (default 1000000)

memory OPTIONS:
    --kind K                structural | identified | incidence | hyper (default structural)
    --family F              er | pa | grid (default er; ignored for --kind hyper)
    --hyper-sizes D         fixed:K | uniform:LO:HI | zipf:LO:HI:ALPHAx100 (default uniform:2:8)
    --policy P              every | tiered:FANOUT:MINLEVELS (default every)
    --commits N             topology commits = level count under a non-merging policy (default 1)
    --transpose             force the D-08 per-level transpose cache
    --column                also write one property per vertex and measure the column
    --column-type T         i64 | bool (default i64; bool is what a label costs)
    --path FILE             use a local dataset (MatrixMarket/SNAP; HIF JSON for --kind hyper)
                            instead of a generated graph (memory, split, readpath, checkpoint)
    --format F              mm | snap (default: sniffed)

split OPTIONS:
    --calls N               probes per class (default 200)
    --hops N                BFS depth (default 3)

readpath OPTIONS:
    --calls N               probes per traversal class (default 200; BFS uses calls/8)
    --hops N                the finite k_hop depth measured (default 3)
checkpoint OPTIONS:
    --kind K                structural | identified | incidence | hyper (default structural)
    --family F              er | pa | grid (default er)
    --hyper-sizes D         as for `memory` (default uniform:2:8)
    --dir PATH              checkpoint store directory (default a temp dir)
    --phase P               build-save | load | all (default all)
                            build-save and load isolate peak RSS to one half of the round
                            trip; run them as two processes against the same --dir.
    --column                also checkpoint one I64 property per vertex
    --keep                  do not delete --dir afterwards (implied by --phase build-save)
";

struct Args {
    command: String,
    json: bool,
    seed: u64,
    vertices: Option<u64>,
    edges: u64,
    kind: Kind,
    family: Family,
    sizes: SizeDist,
    policy: CompactionPolicy,
    commits: usize,
    transpose: bool,
    column: bool,
    column_type: ColumnType,
    path: Option<String>,
    format: Option<load::Format>,
    calls: u32,
    hops: usize,
    dir: Option<String>,
    phase: checkpoint::Phase,
    keep: bool,
}

fn parse_policy(s: &str) -> Option<CompactionPolicy> {
    if s == "every" || s == "EveryCommit" {
        return Some(CompactionPolicy::EveryCommit);
    }
    let parts: Vec<&str> = s.split(':').collect();
    match parts.as_slice() {
        ["tiered", f, m] => Some(CompactionPolicy::size_tiered(f.parse().ok()?, m.parse().ok()?)),
        _ => None,
    }
}

fn parse_args() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let command = it.next().ok_or_else(|| USAGE.to_string())?;
    let mut a = Args {
        command,
        json: false,
        seed: 1,
        vertices: None,
        edges: 1_000_000,
        kind: Kind::Structural,
        family: Family::ErdosRenyi,
        sizes: SizeDist::Uniform(2, 8),
        policy: CompactionPolicy::EveryCommit,
        commits: 1,
        transpose: false,
        column: false,
        column_type: ColumnType::I64,
        path: None,
        format: None,
        calls: 200,
        hops: 3,
        dir: None,
        phase: checkpoint::Phase::All,
        keep: false,
    };
    let next = |it: &mut dyn Iterator<Item = String>, flag: &str| -> Result<String, String> {
        it.next().ok_or_else(|| format!("{flag} needs a value"))
    };
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--json" => a.json = true,
            "--transpose" => a.transpose = true,
            "--column" => a.column = true,
            "-h" | "--help" => return Err(USAGE.to_string()),
            "--seed" => a.seed = next(&mut it, "--seed")?.parse().map_err(|_| "bad --seed")?,
            "--vertices" => a.vertices = Some(next(&mut it, "--vertices")?.parse().map_err(|_| "bad --vertices")?),
            "--edges" => a.edges = next(&mut it, "--edges")?.parse().map_err(|_| "bad --edges")?,
            "--commits" => a.commits = next(&mut it, "--commits")?.parse().map_err(|_| "bad --commits")?,
            "--calls" => a.calls = next(&mut it, "--calls")?.parse().map_err(|_| "bad --calls")?,
            "--hops" => a.hops = next(&mut it, "--hops")?.parse().map_err(|_| "bad --hops")?,
            "--kind" => {
                let v = next(&mut it, "--kind")?;
                a.kind = Kind::parse(&v).ok_or(format!("unknown kind {v}"))?;
            }
            "--family" => {
                let v = next(&mut it, "--family")?;
                a.family = Family::parse(&v).ok_or(format!("unknown family {v}"))?;
            }
            "--hyper-sizes" => {
                let v = next(&mut it, "--hyper-sizes")?;
                a.sizes = SizeDist::parse(&v).ok_or(format!("unparsable size distribution {v}"))?;
            }
            "--policy" => {
                let v = next(&mut it, "--policy")?;
                a.policy = parse_policy(&v).ok_or(format!("unparsable policy {v}"))?;
            }
            "--column-type" => {
                let v = next(&mut it, "--column-type")?;
                a.column_type = ColumnType::parse(&v).ok_or(format!("unknown column type {v}"))?;
            }
            "--path" => a.path = Some(next(&mut it, "--path")?),
            "--dir" => a.dir = Some(next(&mut it, "--dir")?),
            "--keep" => a.keep = true,
            "--phase" => {
                let v = next(&mut it, "--phase")?;
                a.phase = checkpoint::Phase::parse(&v).ok_or(format!("unknown phase {v}"))?;
            }
            "--format" => {
                let v = next(&mut it, "--format")?;
                a.format = Some(load::Format::parse(&v).ok_or(format!("unknown format {v}"))?);
            }
            other => return Err(format!("unknown option {other}\n\n{USAGE}")),
        }
    }
    Ok(a)
}

impl Args {
    fn n_vertices(&self) -> u64 {
        self.vertices.unwrap_or((self.edges / 10).max(2))
    }

    fn source(&self) -> Source {
        match (&self.path, self.kind) {
            (Some(p), _) => Source::File(p.clone()),
            (None, Kind::Hyper) => Source::SyntheticHyper(self.sizes),
            (None, _) => Source::Synthetic(self.family),
        }
    }

    /// The binary graph this run measures: `--path` when given, else generated.
    fn graph(&self) -> gen::EdgeList {
        match &self.path {
            Some(p) => load::load(std::path::Path::new(p), self.format).expect("dataset load failed"),
            None => gen::generate(self.family, self.n_vertices(), self.edges, self.seed),
        }
    }

    fn config(&self) -> Config {
        Config {
            kind: self.kind,
            source: self.source(),
            n_vertices: self.n_vertices(),
            n_edges: self.edges,
            seed: self.seed,
            policy: self.policy,
            commits: self.commits,
            transpose: self.transpose,
            with_column: self.column,
            column_type: self.column_type,
        }
    }
}

fn cmd_memory(a: &Args) {
    let r = memory::run(a.config());
    if a.json {
        println!("{}", report::memory_json(&r));
    } else {
        print!("{}", report::memory_table(std::slice::from_ref(&r)));
    }
}

fn cmd_split(a: &Args) {
    let graph = a.graph();
    let n_vertices = graph.n_vertices;

    // Structural, for the four binary classes.
    let (db, _) = nodus_bench::build::build_binary(a.policy, Kind::Structural, &graph, a.commits)
        .expect("structural build failed");
    let snap = db.read();
    let mut column = Column::new();
    for i in 0..n_vertices {
        column.set_at_index(i, Value::I64(i as i64));
    }
    let entries = nodus_bench::build::nnz(&snap, Kind::Structural);
    let mut splits = vec![
        split::one_hop(&snap, a.calls),
        split::reverse_neighbours(&snap, a.calls),
        split::bfs(&snap, (a.calls / 8).max(1), a.hops),
        split::property_gather(&snap, &column, a.calls),
    ];
    drop(snap);
    drop(db);

    // 2-role incidence, for co-membership.
    let db2 = Database::with_policy(a.policy);
    nodus_bench::build::incidence(&db2, &graph, a.commits).expect("incidence build failed");
    let snap2 = db2.read();
    splits.push(split::comembership(&snap2, Kind::Incidence, a.calls));
    let entries2 = nodus_bench::build::nnz(&snap2, Kind::Incidence);

    if a.json {
        for s in &splits {
            let (scale, kind) = if s.class == "co_membership" {
                (entries2, "incidence_2role")
            } else {
                (entries, "structural")
            };
            println!("{}", report::split_json(s, scale, kind));
        }
    } else {
        print!("{}", report::split_table(&splits));
    }
}

/// T-026/T-027/T-029/T-031: every read-path operator, pre-existing path vs new, on one
/// generated graph. Prints one line per measurement; `--json` gives one record per line.
fn cmd_readpath(a: &Args) {
    use nodus_bench::readpath::{self, Depth};

    let graph = a.graph();
    let n_vertices = graph.n_vertices;
    let (db, _) = nodus_bench::build::build_binary(a.policy, Kind::Structural, &graph, a.commits)
        .expect("structural build failed");
    let snap = db.read();
    let levels = snap.structural(nodus_bench::build::REL).expect("relation").levels().len();

    println!(
        "# machine=14-core arm64 (Darwin) build=release kind=structural family={} vertices={} edges={} policy_levels={} seed={}",
        a.path.as_deref().map_or_else(|| a.family.name().to_string(), |p| format!("file:{p}")),
        n_vertices,
        graph.edges.len(),
        levels,
        a.seed
    );

    // --- 1. traversal -----------------------------------------------------
    let bfs_calls = (a.calls / 8).max(1);
    let mut pairs = vec![
        readpath::traversal(&snap, a.calls, Depth::Hops(1)),
        readpath::traversal(&snap, bfs_calls, Depth::Hops(a.hops)),
        readpath::traversal(&snap, bfs_calls.min(8), Depth::Unbounded),
    ];

    // --- 2. T-085 §7 split, re-measured on the new path -------------------
    let split_fast = readpath::traversal_split(&snap, bfs_calls, a.hops);
    let split_fast_floor = readpath::traversal_split_kind(&snap, bfs_calls, a.hops, false);
    let split_old = nodus_bench::split::bfs(&snap, bfs_calls, a.hops);

    // --- 3. gather --------------------------------------------------------
    let mut col_i64 = Column::new();
    let mut col_bool = Column::new();
    let mut col_str = Column::new();
    let mut col_sparse = Column::new();
    for i in 0..n_vertices {
        col_i64.set_at_index(i, Value::I64(i as i64));
        col_bool.set_at_index(i, Value::Bool(i % 3 == 0));
        col_str.set_at_index(i, Value::String(format!("tag{}", i % 16)));
        // Null-heavy: only one slot in 32 is written at all.
        if i % 32 == 0 {
            col_sparse.set_at_index(i, Value::I64(i as i64));
        }
    }
    db.commit(|s| {
        s.insert_column("p_i64", col_i64)?;
        s.insert_column("p_bool", col_bool)?;
        s.insert_column("p_str", col_str)?;
        s.insert_column("p_sparse", col_sparse)
    })
    .expect("column commit failed");
    let snap2 = db.read();
    let rows = (n_vertices as usize).min(1_000_000);
    let g1 = readpath::gather(&snap2, rows, &["p_i64"], 3);
    let g3 = readpath::gather(&snap2, rows, &["p_i64", "p_bool", "p_str"], 3);

    // --- 4. ExpandRows crossover (single-level only) ----------------------
    let sizes = [1usize, 2, 4, 8, 16, 64, 256, 512, 1024, 1536, 2048, 3072, 4096, 8192, 16384, 65536];
    let (rows_sweep, vxm_sweep) = if levels == 1 {
        (
            readpath::expand_rows_sweep(&snap, &sizes, 5),
            readpath::vxm_sweep(&snap, &sizes, 5),
        )
    } else {
        (Vec::new(), Vec::new())
    };

    // --- 5. predicates ----------------------------------------------------
    let verts = snap2.vertex_allocator();
    let pslots: Vec<u64> = (0..verts.gens().len() as u64).filter(|&s| verts.is_live_slot(s)).collect();
    pairs.push(readpath::predicate(
        "i64_eq",
        snap2.column("p_i64").unwrap(),
        verts,
        &pslots,
        &nodus_algo::Predicate::Eq(Value::I64(7)),
        3,
    ));
    pairs.push(readpath::predicate(
        "bool_eq",
        snap2.column("p_bool").unwrap(),
        verts,
        &pslots,
        &nodus_algo::Predicate::Eq(Value::Bool(true)),
        3,
    ));
    pairs.push(readpath::predicate(
        "string_interned_eq",
        snap2.column("p_str").unwrap(),
        verts,
        &pslots,
        &nodus_algo::Predicate::Eq(Value::String("tag3".to_string())),
        3,
    ));
    pairs.push(readpath::predicate(
        "null_heavy_is_not_null",
        snap2.column("p_sparse").unwrap(),
        verts,
        &pslots,
        &nodus_algo::Predicate::IsNotNull,
        3,
    ));

    if a.json {
        for p in &pairs {
            println!("{}", report::pair_json(p, n_vertices, graph.edges.len() as u64));
        }
        println!("{}", report::split_json(&split_old, graph.edges.len() as u64, "structural"));
        println!("{}", report::split_json(&split_fast, graph.edges.len() as u64, "structural"));
        println!("{}", report::split_json(&split_fast_floor, graph.edges.len() as u64, "structural"));
        for (label, g) in [("gather_1col", &g1), ("gather_3col", &g3)] {
            println!("{}", report::gather_json(label, g));
        }
        for (label, pts) in [("expand_rows", &rows_sweep), ("small_frontier_vxm", &vxm_sweep)] {
            for pt in pts {
                println!("{}", report::sweep_json(label, pt));
            }
        }
    } else {
        print!("{}", report::pair_table(&pairs));
        print!("{}", report::split_table(&[split_old, split_fast, split_fast_floor]));
        print!("{}", report::gather_table(&[("gather_1col", g1), ("gather_3col", g3)]));
        print!("{}", report::sweep_table("expand_rows (T-029): rust vs GrB_extract A(I,:)", &rows_sweep));
        print!("{}", report::sweep_table("small frontier (T-027): rust arrays vs vxm", &vxm_sweep));
    }
}

fn cmd_checkpoint(a: &Args) {
    let dir = a.dir.clone().map(std::path::PathBuf::from).unwrap_or_else(|| {
        std::env::temp_dir().join(format!("nodus-ck-{}-{}", a.kind.name(), std::process::id()))
    });
    let keep = a.keep || a.phase == checkpoint::Phase::BuildSave;
    let r = checkpoint::run(checkpoint::Config {
        kind: a.kind,
        family: a.family,
        sizes: a.sizes,
        n_vertices: a.n_vertices(),
        n_edges: a.edges,
        seed: a.seed,
        path: a.path.clone(),
        dir,
        with_column: a.column,
        phase: a.phase,
        cleanup: !keep,
    });
    if a.json {
        println!("{}", report::checkpoint_json(&r));
    } else {
        print!("{}", report::checkpoint_table(std::slice::from_ref(&r)));
    }
}

fn cmd_gen(a: &Args) {
    if a.kind == Kind::Hyper {
        let n = gen::hyperedges_for_memberships(a.edges, a.sizes);
        let h = gen::hypergraph(a.n_vertices(), n, a.sizes, a.seed);
        println!(
            "hypergraph sizes={} vertices={} hyperedges={} memberships={} mean_size={:.2}",
            a.sizes.label(),
            h.n_vertices,
            h.edges.len(),
            h.memberships(),
            h.memberships() as f64 / h.edges.len() as f64
        );
    } else {
        let g = gen::generate(a.family, a.n_vertices(), a.edges, a.seed);
        println!(
            "{} vertices={} edges={} seed={}",
            a.family.name(),
            g.n_vertices,
            g.edges.len(),
            a.seed
        );
    }
}

fn cmd_load(a: &Args) -> Result<(), String> {
    let path = a.path.as_ref().ok_or("load needs --path")?;
    let g = load::load(std::path::Path::new(path), a.format).map_err(|e| e.to_string())?;
    println!("{path}: vertices={} edges={}", g.n_vertices, g.edges.len());
    Ok(())
}

/// The CI sweep: every relation kind at a size that finishes in well under a minute in
/// release, plus the query-class split. Deliberately small — its job is to prove the harness
/// still runs and still agrees with itself, not to produce publishable constants.
fn cmd_quick(json: bool) {
    let mut records = Vec::new();
    for kind in [Kind::Structural, Kind::Identified, Kind::Incidence, Kind::Hyper] {
        for transpose in [false, true] {
            records.push(memory::run(Config {
                kind,
                source: if kind == Kind::Hyper {
                    Source::SyntheticHyper(SizeDist::Uniform(2, 8))
                } else {
                    Source::Synthetic(Family::ErdosRenyi)
                },
                n_vertices: 20_000,
                n_edges: 200_000,
                seed: 1,
                policy: CompactionPolicy::EveryCommit,
                commits: 1,
                transpose,
                with_column: true,
                column_type: ColumnType::I64,
            }));
        }
    }
    // Level-count sensitivity, one kind, both policies.
    for commits in [1usize, 5] {
        records.push(memory::run(Config {
            kind: Kind::Structural,
            source: Source::Synthetic(Family::ErdosRenyi),
            n_vertices: 20_000,
            n_edges: 200_000,
            seed: 1,
            policy: CompactionPolicy::size_tiered(1, 8),
            commits,
            transpose: false,
            with_column: false,
            column_type: ColumnType::I64,
        }));
    }
    if json {
        for r in &records {
            println!("{}", report::memory_json(r));
        }
    } else {
        print!("{}", report::memory_table(&records));
    }
}

/// 1-hop regression probe: old path vs slot path (reused and fresh `Scratch`) vs a bare
/// mask-reset of the same size, at this graph's vertex count.
fn cmd_onehop(a: &Args) {
    let graph = a.graph();
    let identified = a.kind == Kind::Identified;
    let (db, _) = nodus_bench::build::build_binary(a.policy, a.kind, &graph, a.commits).expect("build failed");
    let snap = db.read();
    let r = nodus_bench::readpath::one_hop_probe_kind(&snap, a.calls, identified);
    println!(
        "onehop kind={} source={} vertices={} edges={} calls={} old_us={:.2} new_us={:.2} new_fresh_us={:.2} new_pooled_us={:.2} reset_only_us={:.2} ratio_old_over_new={:.2} mean_result={:.1}",
        a.kind.name(),
        a.path.as_deref().map_or_else(|| a.family.name().to_string(), |p| format!("file:{p}")),
        graph.n_vertices,
        graph.edges.len(),
        a.calls,
        r.old_us,
        r.new_us,
        r.fresh_us,
        r.pooled_us,
        r.reset_us,
        r.old_us / r.new_us,
        r.size
    );
    // Deeper traversals share the visited-set code; guard them in the same run.
    use nodus_bench::readpath::{traversal_kind, Depth};
    let bfs_calls = (a.calls / 8).max(1);
    for (name, p) in [
        ("3_hop", traversal_kind(&snap, bfs_calls, Depth::Hops(3), identified)),
        ("unbounded", traversal_kind(&snap, bfs_calls.min(8), Depth::Unbounded, identified)),
    ] {
        println!(
            "onehop-deeper kind={name} calls={} old_us={:.1} new_us={:.1} ratio_old_over_new={:.2} mean_result={:.0}",
            p.calls,
            p.before.as_secs_f64() * 1e6,
            p.after.as_secs_f64() * 1e6,
            p.speedup(),
            p.size
        );
    }
}

fn main() -> ExitCode {
    if cfg!(debug_assertions) {
        eprintln!("warning: this is a debug build; every number below is meaningless for the record. Use --release.");
    }
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = nodus_bench::followups::dispatch(&raw) {
        return code;
    }
    if let Some(code) = nodus_bench::maintenance::dispatch(&raw) {
        return code;
    }
    let a = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    match a.command.as_str() {
        "memory" => cmd_memory(&a),
        "split" => cmd_split(&a),
        "readpath" => cmd_readpath(&a),
        "onehop" => cmd_onehop(&a),
        "gen" => cmd_gen(&a),
        "load" => {
            if let Err(e) = cmd_load(&a) {
                eprintln!("{e}");
                return ExitCode::FAILURE;
            }
        }
        "checkpoint" => cmd_checkpoint(&a),
        "quick" => cmd_quick(a.json),
        other => {
            eprintln!("unknown command {other}\n\n{USAGE}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}
