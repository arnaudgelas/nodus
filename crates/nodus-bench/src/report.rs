//! Machine-readable JSON (one object per run, newline-delimited) plus a readable table.
//!
//! JSON is written by hand rather than through `serde`, deliberately: the records are flat
//! and the crate adds **no new dependency** beyond `libc`, which the workspace already has —
//! so `cargo deny check` sees no new licence at all.

use crate::checkpoint::Record as CkRecord;
use crate::memory::Record;
use crate::split::Split;

/// Escape a string for a JSON string literal (the only values here are ASCII names and
/// filesystem paths, but paths can contain anything).
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn f(x: f64) -> String {
    if x.is_finite() {
        format!("{x:.4}")
    } else {
        "null".to_string()
    }
}

/// Describes the machine and build the numbers were taken on. Emitted into every record so a
/// JSON file is self-describing — a number without its machine is not a measurement.
pub fn environment() -> String {
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    format!(
        "{{\"os\":\"{}\",\"arch\":\"{}\",\"profile\":\"{}\",\"threads\":{}}}",
        esc(std::env::consts::OS),
        esc(std::env::consts::ARCH),
        profile,
        std::thread::available_parallelism().map_or(0, |n| n.get())
    )
}

/// One memory [`Record`] as a JSON object, on one line.
pub fn memory_json(r: &Record) -> String {
    format!(
        concat!(
            "{{\"record\":\"memory\",\"env\":{env}",
            ",\"kind\":\"{kind}\",\"source\":\"{source}\",\"seed\":{seed}",
            ",\"policy\":\"{policy}\",\"commits\":{commits},\"levels\":{levels}",
            ",\"transpose\":{transpose},\"with_column\":{with_column}",
            ",\"vertices\":{vertices},\"binary_edges\":{binary_edges},\"stored_entries\":{stored}",
            ",\"gb_level_bytes\":{gbl},\"gb_transpose_bytes\":{gbt}",
            ",\"rust_heap_bytes\":{rust},\"slot_gen_bytes\":{slots}",
            ",\"column_bytes\":{col},\"column_slots\":{colslots},\"column_type\":\"{coltype}\"",
            ",\"input_bytes\":{input},\"peak_rss_bytes\":{rss},\"peak_live_bytes\":{plive}",
            ",\"build_allocs\":{allocs},\"build_ms\":{build_ms},\"input_ms\":{input_ms}",
            ",\"total_bytes\":{total},\"bytes_per_vertex\":{bpv},\"bytes_per_edge\":{bpe}",
            ",\"gb_bytes_per_edge\":{gbpe}}}"
        ),
        env = environment(),
        kind = r.config.kind.name(),
        source = esc(&r.config.source.label()),
        seed = r.config.seed,
        policy = esc(&r.config.policy_label()),
        commits = r.config.commits,
        levels = r.levels,
        transpose = r.config.transpose,
        with_column = r.config.with_column,
        vertices = r.vertices,
        binary_edges = r.binary_edges,
        stored = r.stored_entries,
        gbl = r.gb_level_bytes,
        gbt = r.gb_transpose_bytes,
        rust = r.rust_heap_bytes,
        slots = r.slot_gen_bytes,
        col = r.column_bytes,
        colslots = r.column_slots,
        coltype = r.config.column_type.name(),
        input = r.input_bytes,
        rss = r.peak_rss_bytes,
        plive = r.peak_live_bytes,
        allocs = r.build_allocs,
        build_ms = f(r.build_ms),
        input_ms = f(r.input_ms),
        total = f(r.total_bytes()),
        bpv = f(r.bytes_per_vertex()),
        bpe = f(r.bytes_per_edge()),
        gbpe = f(r.gb_bytes_per_edge()),
    )
}

/// One [`Split`] as a JSON object, on one line.
pub fn split_json(s: &Split, scale: u64, kind: &str) -> String {
    format!(
        concat!(
            "{{\"record\":\"split\",\"env\":{env},\"class\":\"{class}\",\"kind\":\"{kind}\"",
            ",\"stored_entries\":{scale},\"calls\":{calls}",
            ",\"total_ns\":{total},\"topology_ns\":{topo},\"gather_ns\":{gather}",
            ",\"gather_fraction\":{frac},\"gather_bound\":{bound},\"result_size\":{size}}}"
        ),
        env = environment(),
        class = s.class,
        kind = esc(kind),
        scale = scale,
        calls = s.calls,
        total = s.total.as_nanos(),
        topo = s.topology.as_nanos(),
        gather = s.total.as_nanos().saturating_sub(s.topology.as_nanos()),
        frac = f(s.gather_fraction()),
        bound = s.gather_bound(),
        size = f(s.result_size),
    )
}

// ---------------------------------------------------------------------------
// Read-path (T-026/T-027/T-029/T-031) records
// ---------------------------------------------------------------------------

/// One before/after pair as a JSON record.
pub fn pair_json(p: &crate::readpath::Pair, vertices: u64, edges: u64) -> String {
    format!(
        concat!(
            "{{\"record\":\"readpath_pair\",\"env\":{env},\"label\":\"{label}\"",
            ",\"vertices\":{v},\"edges\":{e},\"calls\":{calls}",
            ",\"before_ns\":{before},\"after_ns\":{after},\"speedup\":{sp},\"result_size\":{size}}}"
        ),
        env = environment(),
        label = esc(&p.label),
        v = vertices,
        e = edges,
        calls = p.calls,
        before = p.before.as_nanos(),
        after = p.after.as_nanos(),
        sp = f(p.speedup()),
        size = f(p.size),
    )
}

/// A readable table of before/after pairs.
pub fn pair_table(pairs: &[crate::readpath::Pair]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{:<34} {:>6} {:>16} {:>16} {:>9} {:>12}\n",
        "measurement", "calls", "before", "after", "speedup", "result"
    ));
    out.push_str(&"-".repeat(98));
    out.push('\n');
    for p in pairs {
        out.push_str(&format!(
            "{:<34} {:>6} {:>16?} {:>16?} {:>8.2}x {:>12.1}\n",
            p.label,
            p.calls,
            p.before,
            p.after,
            p.speedup(),
            p.size,
        ));
    }
    out
}

/// One gather measurement as a JSON record (T-026: rows/s, matrix and gather time apart).
pub fn gather_json(label: &str, g: &crate::readpath::GatherResult) -> String {
    format!(
        concat!(
            "{{\"record\":\"readpath_gather\",\"env\":{env},\"label\":\"{label}\"",
            ",\"rows\":{rows},\"columns\":{cols}",
            ",\"before_ns\":{before},\"after_ns\":{after}",
            ",\"rows_per_sec_before\":{rpsb},\"rows_per_sec_after\":{rpsa}",
            ",\"matrix_ns\":{matrix},\"gather_ns\":{gather}}}"
        ),
        env = environment(),
        label = esc(label),
        rows = g.rows,
        cols = g.columns,
        before = g.before.as_nanos(),
        after = g.after.as_nanos(),
        rpsb = f(g.rows_per_sec_before()),
        rpsa = f(g.rows_per_sec_after()),
        matrix = g.matrix.as_nanos(),
        gather = g.gather.as_nanos(),
    )
}

/// A readable table of gather measurements.
pub fn gather_table(rows: &[(&str, crate::readpath::GatherResult)]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{:<18} {:>9} {:>5} {:>14} {:>14} {:>14} {:>14} {:>14}\n",
        "gather", "rows", "cols", "before", "after", "rows/s before", "rows/s after", "matrix (1-hop)"
    ));
    out.push_str(&"-".repeat(110));
    out.push('\n');
    for (label, g) in rows {
        out.push_str(&format!(
            "{:<18} {:>9} {:>5} {:>14?} {:>14?} {:>14.0} {:>14.0} {:>14?}\n",
            label,
            g.rows,
            g.columns,
            g.before,
            g.after,
            g.rows_per_sec_before(),
            g.rows_per_sec_after(),
            g.matrix,
        ));
    }
    out
}

/// One crossover-sweep point as a JSON record.
pub fn sweep_json(label: &str, p: &crate::readpath::SweepPoint) -> String {
    format!(
        concat!(
            "{{\"record\":\"readpath_sweep\",\"env\":{env},\"label\":\"{label}\"",
            ",\"frontier\":{fr},\"rust_ns\":{rust},\"graphblas_ns\":{grb},\"out\":{out}",
            ",\"graphblas_wins\":{wins}}}"
        ),
        env = environment(),
        label = esc(label),
        fr = p.frontier,
        rust = p.rust.as_nanos(),
        grb = p.graphblas.as_nanos(),
        out = p.out,
        wins = p.graphblas < p.rust,
    )
}

/// A readable table of a crossover sweep.
pub fn sweep_table(title: &str, pts: &[crate::readpath::SweepPoint]) -> String {
    if pts.is_empty() {
        return format!("{title}: not measured (needs a single-level relation)\n");
    }
    let mut out = format!("{title}\n");
    out.push_str(&format!(
        "{:>10} {:>10} {:>16} {:>16} {:>10}\n",
        "|I|", "out pairs", "rust", "graphblas", "grb wins?"
    ));
    out.push_str(&"-".repeat(66));
    out.push('\n');
    for p in pts {
        out.push_str(&format!(
            "{:>10} {:>10} {:>16?} {:>16?} {:>10}\n",
            p.frontier,
            p.out,
            p.rust,
            p.graphblas,
            if p.graphblas < p.rust { "yes" } else { "no" },
        ));
    }
    out
}

/// A readable table of memory records.
pub fn memory_table(records: &[Record]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{:<16} {:>10} {:>10} {:>6} {:>5} {:>13} {:>13} {:>13} {:>12} {:>9} {:>9}\n",
        "kind", "vertices", "entries", "levels", "T", "gb_levels_B", "gb_transp_B", "rust_heap_B", "peak_rss_B",
        "B/vertex", "B/edge"
    ));
    out.push_str(&"-".repeat(134));
    out.push('\n');
    for r in records {
        out.push_str(&format!(
            "{:<16} {:>10} {:>10} {:>6} {:>5} {:>13} {:>13} {:>13} {:>12} {:>9.2} {:>9.2}\n",
            r.config.kind.name(),
            r.vertices,
            r.stored_entries,
            r.levels,
            if r.config.transpose { "on" } else { "off" },
            r.gb_level_bytes,
            r.gb_transpose_bytes,
            r.rust_heap_bytes,
            r.peak_rss_bytes,
            r.bytes_per_vertex(),
            r.bytes_per_edge(),
        ));
    }
    out
}

/// A readable table of query-class splits.
pub fn split_table(splits: &[Split]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{:<24} {:>6} {:>14} {:>14} {:>14} {:>9} {:>13} {:>11}\n",
        "class", "calls", "total", "topology", "gather", "gather%", "gather-bound", "result"
    ));
    out.push_str(&"-".repeat(112));
    out.push('\n');
    for s in splits {
        let gather = s.total.saturating_sub(s.topology);
        out.push_str(&format!(
            "{:<24} {:>6} {:>14?} {:>14?} {:>14?} {:>8.1}% {:>13} {:>11.1}\n",
            s.class,
            s.calls,
            s.total,
            s.topology,
            gather,
            s.gather_fraction() * 100.0,
            if s.gather_bound() { "yes" } else { "no" },
            s.result_size,
        ));
    }
    out
}

/// One checkpoint [`CkRecord`] as a JSON object, on one line (T-051/T-052).
pub fn checkpoint_json(r: &CkRecord) -> String {
    format!(
        concat!(
            "{{\"record\":\"checkpoint\",\"env\":{env},\"phase\":\"{phase}\"",
            ",\"kind\":\"{kind}\",\"seed\":{seed},\"with_column\":{col}",
            ",\"vertices\":{vertices},\"binary_edges\":{be},\"stored_entries\":{stored}",
            ",\"gb_level_bytes\":{gbl},\"rust_heap_bytes\":{rust}",
            ",\"build_ms\":{build},\"save_ms\":{save},\"load_ms\":{load}",
            ",\"file_bytes\":{fb},\"file_count\":{fc},\"bytes_per_entry\":{bpe}",
            ",\"disk_over_memory\":{dom}",
            ",\"write_mb_per_s\":{wmb},\"write_entries_per_s\":{wes}",
            ",\"read_mb_per_s\":{rmb},\"read_entries_per_s\":{res}",
            ",\"rss_after_build\":{r1},\"rss_after_save\":{r2},\"rss_after_load\":{r3}",
            ",\"save_rss_delta\":{rd},\"save_peak_live_delta\":{spl}",
            ",\"load_peak_live_delta\":{lpl},\"load_rss_isolated\":{iso}",
            ",\"verified\":{ver},\"verify_detail\":\"{vd}\"}}"
        ),
        env = environment(),
        phase = r.config.phase.name(),
        kind = r.config.kind.name(),
        seed = r.config.seed,
        col = r.config.with_column,
        vertices = r.vertices,
        be = r.binary_edges,
        stored = r.stored_entries,
        gbl = r.gb_level_bytes,
        rust = r.rust_heap_bytes,
        build = f(r.build_ms),
        save = f(r.save_ms),
        load = f(r.load_ms),
        fb = r.file_bytes,
        fc = r.file_count,
        bpe = f(r.bytes_per_entry()),
        dom = f(r.disk_over_memory()),
        wmb = f(r.write_mb_per_s()),
        wes = f(r.write_entries_per_s()),
        rmb = f(r.read_mb_per_s()),
        res = f(r.read_entries_per_s()),
        r1 = r.rss_after_build,
        r2 = r.rss_after_save,
        r3 = r.rss_after_load,
        rd = r.rss_after_save as i64 - r.rss_after_build as i64,
        spl = r.save_peak_live_delta,
        lpl = r.load_peak_live_delta,
        iso = r.load_rss_isolated,
        ver = match r.verified {
            Some(v) => v.to_string(),
            None => "null".to_string(),
        },
        vd = esc(&r.verify_detail),
    )
}

/// A readable table of checkpoint records.
pub fn checkpoint_table(rs: &[CkRecord]) -> String {
    let mut out = String::new();
    out.push_str(
        "kind             phase       entries    save_ms   load_ms   file_MB  B/ent  disk/mem           wMB/s   wEnt/s      rMB/s   rEnt/s      rssBuild  rssSave  dRSS     savePeakRust  ver\n",
    );
    for r in rs {
        out.push_str(&format!(
            "{:<16} {:<11} {:<10} {:<9.1} {:<9.1} {:<8.1} {:<6.2} {:<9.3} {:<7.1} {:<11.3e} {:<7.1} {:<11.3e} {:<9.2} {:<8.2} {:<8.2} {:<13.2} {}\n",
            r.config.kind.name(),
            r.config.phase.name(),
            r.stored_entries,
            r.save_ms,
            r.load_ms,
            r.file_bytes as f64 / 1e6,
            r.bytes_per_entry(),
            r.disk_over_memory(),
            r.write_mb_per_s(),
            r.write_entries_per_s(),
            r.read_mb_per_s(),
            r.read_entries_per_s(),
            r.rss_after_build as f64 / 1e9,
            r.rss_after_save as f64 / 1e9,
            (r.rss_after_save as f64 - r.rss_after_build as f64) / 1e9,
            r.save_peak_live_delta as f64 / 1e9,
            match r.verified {
                Some(true) => "ok",
                Some(false) => "FAILED",
                None => "-",
            },
        ));
    }
    out.push_str("(rss/peak columns are GB; disk/mem = file bytes over GraphBLAS arrays + engine Rust heap)\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::Kind;
    use crate::gen::Family;
    use crate::memory::{self, Config, Source};
    use nodus_core::CompactionPolicy;

    fn a_record() -> crate::memory::Record {
        memory::run(Config {
            kind: Kind::Structural,
            source: Source::Synthetic(Family::Grid),
            n_vertices: 1_000,
            n_edges: 4_000,
            seed: 1,
            policy: CompactionPolicy::EveryCommit,
            commits: 1,
            transpose: true,
            with_column: false,
            column_type: crate::memory::ColumnType::I64,
        })
    }

    /// A tiny structural check that the emitted line is well-formed JSON: balanced braces,
    /// balanced quotes, one line, and every key we promised present.
    fn looks_like_one_json_object(s: &str) {
        assert!(!s.contains('\n'), "a record must be one line");
        assert!(s.starts_with('{') && s.ends_with('}'), "not an object: {s}");
        let mut depth = 0i32;
        let mut in_str = false;
        let mut esc = false;
        for c in s.chars() {
            match (in_str, esc, c) {
                (true, true, _) => esc = false,
                (true, false, '\\') => esc = true,
                (true, false, '"') => in_str = false,
                (true, false, _) => {}
                (false, _, '"') => in_str = true,
                (false, _, '{') => depth += 1,
                (false, _, '}') => depth -= 1,
                _ => {}
            }
            assert!(depth >= 0, "unbalanced braces in {s}");
        }
        assert_eq!(depth, 0, "unbalanced braces in {s}");
        assert!(!in_str, "unterminated string in {s}");
    }

    #[test]
    fn a_memory_record_serialises_to_one_well_formed_json_object() {
        let r = a_record();
        let j = memory_json(&r);
        looks_like_one_json_object(&j);
        for key in [
            "\"record\":\"memory\"",
            "\"kind\":\"structural\"",
            "\"gb_level_bytes\"",
            "\"gb_transpose_bytes\"",
            "\"rust_heap_bytes\"",
            "\"peak_rss_bytes\"",
            "\"bytes_per_vertex\"",
            "\"bytes_per_edge\"",
            "\"profile\":\"",
        ] {
            assert!(j.contains(key), "missing {key} in {j}");
        }
    }

    #[test]
    fn a_split_record_serialises_to_one_well_formed_json_object() {
        let s = crate::split::Split {
            class: "1_hop_neighbours",
            calls: 10,
            total: std::time::Duration::from_nanos(500),
            topology: std::time::Duration::from_nanos(200),
            result_size: 4.0,
        };
        let j = split_json(&s, 1000, "structural");
        looks_like_one_json_object(&j);
        assert!(j.contains("\"gather_ns\":300"));
        assert!(j.contains("\"gather_bound\":true"));
    }

    #[test]
    fn escaping_survives_a_hostile_path() {
        assert_eq!(esc("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
        let s = crate::split::Split {
            class: "1_hop_neighbours",
            calls: 1,
            total: std::time::Duration::from_nanos(1),
            topology: std::time::Duration::from_nanos(1),
            result_size: 0.0,
        };
        looks_like_one_json_object(&split_json(&s, 0, "a\"weird\\kind"));
    }

    #[test]
    fn the_tables_render_a_header_and_one_row_per_record() {
        let r = a_record();
        let t = memory_table(std::slice::from_ref(&r));
        assert!(t.lines().count() == 3, "header, rule, one row:\n{t}");
        assert!(t.contains("structural"));
    }
}
