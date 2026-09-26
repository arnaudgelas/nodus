//! T-091 import/export: round-trip property tests over 25 seeds per format, plus the
//! malformed-input battery. Every malformed case must produce an [`Error`], never a panic --
//! the readers are the one place in the facade that parses foreign bytes.

use std::collections::BTreeSet;

use nodus::io::csv::LABEL_COLUMN;
use nodus::{
    export_csv_strings, export_hif_string, export_matrix_market_string, import_csv_str, import_hif_str,
    import_matrix_market_str, CsvOptions, CsvType, Database, Error, Field, MatrixMarketOptions, Result, Value,
};

/// A tiny deterministic PRNG (no dev-dependency, reproducible per seed).
struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// A random simple digraph as `(n, edges)`, edges sorted and deduplicated.
fn random_graph(seed: u64) -> (usize, Vec<(usize, usize)>) {
    let mut rng = Rng::new(seed);
    let n = 3 + rng.below(10);
    let mut edges = BTreeSet::new();
    let m = rng.below(n * 2 + 1);
    for _ in 0..m {
        edges.insert((rng.below(n), rng.below(n)));
    }
    (n, edges.into_iter().collect())
}

// ---------------------------------------------------------------------------------------
// MatrixMarket
// ---------------------------------------------------------------------------------------

fn mm_text(n: usize, edges: &[(usize, usize)]) -> String {
    let mut s = String::from("%%MatrixMarket matrix coordinate pattern general\n");
    s.push_str("% a test matrix\n");
    s.push_str(&format!("{n} {n} {}\n", edges.len()));
    for &(a, b) in edges {
        s.push_str(&format!("{} {}\n", a + 1, b + 1));
    }
    s
}

#[test]
fn matrix_market_round_trips_over_25_seeds() -> Result<()> {
    for seed in 0..25u64 {
        let (n, edges) = random_graph(seed);
        let text = mm_text(n, &edges);

        let db = Database::open_in_memory();
        let imported = import_matrix_market_str(&db, &text, "r")?;
        assert_eq!(imported.vertices.len(), n, "seed {seed}");
        assert_eq!(imported.edges, edges.len(), "seed {seed}");
        assert_eq!(imported.field, Field::Pattern);
        assert!(!imported.symmetric);

        let out = export_matrix_market_string(&db.snapshot(), "r", MatrixMarketOptions::default())?;

        // import -> export -> import is a fixed point.
        let db2 = Database::open_in_memory();
        let re = import_matrix_market_str(&db2, &out, "r")?;
        assert_eq!(re.vertices.len(), n, "seed {seed}");
        assert_eq!(re.edges, edges.len(), "seed {seed}");
        let out2 = export_matrix_market_string(&db2.snapshot(), "r", MatrixMarketOptions::default())?;
        assert_eq!(out, out2, "seed {seed}: export is not a fixed point");

        // And the edge set itself survived.
        let snap = db2.snapshot();
        for &(a, b) in &edges {
            assert!(snap.has_edge("r", re.vertices[a], re.vertices[b])?, "seed {seed}: missing {a}->{b}");
        }
    }
    Ok(())
}

#[test]
fn matrix_market_symmetric_read_and_write() -> Result<()> {
    let text = "%%MatrixMarket matrix coordinate pattern symmetric\n3 3 2\n2 1\n3 2\n";
    let db = Database::open_in_memory();
    let im = import_matrix_market_str(&db, text, "r")?;
    assert!(im.symmetric);
    assert_eq!(im.edges, 4, "each stored entry adds both directions");
    let snap = db.snapshot();
    assert!(snap.has_edge("r", im.vertices[0], im.vertices[1])?);
    assert!(snap.has_edge("r", im.vertices[1], im.vertices[0])?);

    // Writing it back as symmetric gives the lower triangle again.
    let out = export_matrix_market_string(&snap, "r", MatrixMarketOptions { field: Field::Pattern, symmetric: true })?;
    assert!(out.starts_with("%%MatrixMarket matrix coordinate pattern symmetric"));
    assert!(out.contains("3 3 2"), "{out}");
    let db2 = Database::open_in_memory();
    let re = import_matrix_market_str(&db2, &out, "r")?;
    assert_eq!(re.edges, 4);

    // An asymmetric matrix refuses to be written as symmetric rather than losing entries.
    let db3 = Database::open_in_memory();
    import_matrix_market_str(&db3, "%%MatrixMarket matrix coordinate pattern general\n2 2 1\n1 2\n", "r")?;
    let err = export_matrix_market_string(&db3.snapshot(), "r", MatrixMarketOptions { field: Field::Pattern, symmetric: true })
        .unwrap_err();
    assert!(matches!(err, Error::Format { .. }), "{err}");
    Ok(())
}

#[test]
fn matrix_market_integer_field_round_trips_the_pattern() -> Result<()> {
    let text = "%%MatrixMarket matrix coordinate integer general\n2 2 2\n1 2 7\n2 1 9\n";
    let db = Database::open_in_memory();
    let im = import_matrix_market_str(&db, text, "r")?;
    assert_eq!(im.field, Field::Integer);
    assert_eq!(im.values_ignored, 2, "integer values are reported, not silently dropped");
    assert_eq!(im.edges, 2);
    let out = export_matrix_market_string(&db.snapshot(), "r", MatrixMarketOptions { field: Field::Integer, symmetric: false })?;
    assert!(out.contains("coordinate integer general"));
    let db2 = Database::open_in_memory();
    assert_eq!(import_matrix_market_str(&db2, &out, "r")?.edges, 2);
    Ok(())
}

#[test]
fn matrix_market_malformed_inputs_error_and_never_panic() {
    let cases: Vec<(&str, &str)> = vec![
        ("empty file", ""),
        ("bad header", "not a banner at all\n2 2 1\n1 2\n"),
        ("array format", "%%MatrixMarket matrix array pattern general\n2 2\n"),
        ("real field", "%%MatrixMarket matrix coordinate real general\n2 2 1\n1 2 0.5\n"),
        ("short banner", "%%MatrixMarket matrix coordinate\n2 2 1\n1 2\n"),
        ("wrong dimension", "%%MatrixMarket matrix coordinate pattern general\n2 3 1\n1 2\n"),
        ("truncated body", "%%MatrixMarket matrix coordinate pattern general\n2 2 3\n1 2\n"),
        ("out-of-range id", "%%MatrixMarket matrix coordinate pattern general\n2 2 1\n1 5\n"),
        ("zero index", "%%MatrixMarket matrix coordinate pattern general\n2 2 1\n0 1\n"),
        ("duplicate edge", "%%MatrixMarket matrix coordinate pattern general\n2 2 2\n1 2\n1 2\n"),
        ("too many entries", "%%MatrixMarket matrix coordinate pattern general\n2 2 1\n1 2\n2 1\n"),
        ("non-numeric index", "%%MatrixMarket matrix coordinate pattern general\n2 2 1\nx 2\n"),
        ("upper triangle in symmetric", "%%MatrixMarket matrix coordinate pattern symmetric\n2 2 1\n1 2\n"),
        ("missing dimension line", "%%MatrixMarket matrix coordinate pattern general\n"),
    ];
    for (what, text) in cases {
        let db = Database::open_in_memory();
        match import_matrix_market_str(&db, text, "r") {
            Err(Error::Format { format, .. }) => assert_eq!(format, "matrix-market", "{what}"),
            Err(other) => panic!("{what}: wrong error {other}"),
            Ok(ok) => panic!("{what}: accepted, got {ok:?}"),
        }
        // Nothing was written.
        assert!(db.snapshot().relation_kind("r").is_none(), "{what}: the database was touched");
    }
}

// ---------------------------------------------------------------------------------------
// CSV
// ---------------------------------------------------------------------------------------

fn csv_text(n: usize, edges: &[(usize, usize)]) -> (String, String) {
    let mut v = format!("id,name,age,{LABEL_COLUMN}\n");
    for i in 0..n {
        v.push_str(&format!("n{i},\"name {i}\",{},Person\n", 20 + i));
    }
    let mut e = String::from("src,dst\n");
    for &(a, b) in edges {
        e.push_str(&format!("n{a},n{b}\n"));
    }
    (v, e)
}

#[test]
fn csv_round_trips_over_25_seeds() -> Result<()> {
    for seed in 0..25u64 {
        let (n, edges) = random_graph(seed);
        let (vtext, etext) = csv_text(n, &edges);
        let opts = CsvOptions::default();

        let db = Database::open_in_memory();
        let im = import_csv_str(&db, &vtext, &etext, "r", &opts)?;
        assert_eq!(im.vertices.len(), n, "seed {seed}");
        assert_eq!(im.edges, edges.len(), "seed {seed}");
        assert_eq!(im.labels, vec!["Person".to_string()]);
        assert_eq!(im.columns.iter().find(|(c, _)| c == "age").map(|(_, t)| *t), Some(CsvType::Int));
        assert_eq!(im.columns.iter().find(|(c, _)| c == "name").map(|(_, t)| *t), Some(CsvType::String));

        let snap = db.snapshot();
        assert_eq!(snap.get_property(im.vertices["n0"], "age")?, Some(Value::I64(20)));
        assert!(snap.has_label(im.vertices["n0"], "Person")?);

        let (vout, eout) = export_csv_strings(&snap, "r", &opts)?;
        let db2 = Database::open_in_memory();
        let re = import_csv_str(&db2, &vout, &eout, "r", &opts)?;
        assert_eq!(re.vertices.len(), n, "seed {seed}");
        assert_eq!(re.edges, edges.len(), "seed {seed}");
        let (vout2, eout2) = export_csv_strings(&db2.snapshot(), "r", &opts)?;
        assert_eq!(vout, vout2, "seed {seed}: vertices export is not a fixed point");
        assert_eq!(eout, eout2, "seed {seed}: edges export is not a fixed point");

        let snap2 = db2.snapshot();
        for &(a, b) in &edges {
            assert!(snap2.has_edge("r", re.vertices[&format!("n{a}")], re.vertices[&format!("n{b}")])?, "seed {seed}");
        }
    }
    Ok(())
}

#[test]
fn csv_declared_types_beat_inference_and_reject_bad_values() -> Result<()> {
    let v = "id,n\na,1\nb,2\n";
    let e = "src,dst\na,b\n";
    let mut opts = CsvOptions::default();
    opts.types.insert("n".into(), CsvType::String);
    let db = Database::open_in_memory();
    let im = import_csv_str(&db, v, e, "r", &opts)?;
    assert_eq!(im.columns, vec![("n".to_string(), CsvType::String)]);
    assert_eq!(db.snapshot().get_property(im.vertices["a"], "n")?, Some(Value::String("1".into())));

    // A declared Int that a row does not satisfy is a schema error carrying the line number.
    let mut opts2 = CsvOptions::default();
    opts2.types.insert("n".into(), CsvType::Int);
    let db2 = Database::open_in_memory();
    match import_csv_str(&db2, "id,n\na,1\nb,oops\n", e, "r", &opts2) {
        Err(Error::Format { stage, line, .. }) => {
            assert_eq!(stage, "schema");
            assert_eq!(line, Some(3));
        }
        other => panic!("expected a schema error at line 3, got {other:?}"),
    }
    // A declared type for a column that does not exist.
    let mut opts3 = CsvOptions::default();
    opts3.types.insert("nope".into(), CsvType::Int);
    assert!(matches!(import_csv_str(&Database::open_in_memory(), v, e, "r", &opts3), Err(Error::Format { .. })));
    Ok(())
}

#[test]
fn csv_quoting_survives_a_round_trip() -> Result<()> {
    let v = "id,note\na,\"has, comma\"\nb,\"has \"\"quotes\"\" inside\"\nc,\"two\nlines\"\n";
    let e = "src,dst\na,b\nb,c\n";
    let opts = CsvOptions::default();
    let db = Database::open_in_memory();
    let im = import_csv_str(&db, v, e, "r", &opts)?;
    let snap = db.snapshot();
    assert_eq!(snap.get_property(im.vertices["a"], "note")?, Some(Value::String("has, comma".into())));
    assert_eq!(snap.get_property(im.vertices["b"], "note")?, Some(Value::String("has \"quotes\" inside".into())));
    assert_eq!(snap.get_property(im.vertices["c"], "note")?, Some(Value::String("two\nlines".into())));
    let (vout, eout) = export_csv_strings(&snap, "r", &opts)?;
    let db2 = Database::open_in_memory();
    let re = import_csv_str(&db2, &vout, &eout, "r", &opts)?;
    assert_eq!(db2.snapshot().get_property(re.vertices["c"], "note")?, Some(Value::String("two\nlines".into())));
    Ok(())
}

#[test]
fn csv_malformed_inputs_error_and_never_panic() {
    let good_v = "id,n\na,1\nb,2\n";
    let good_e = "src,dst\na,b\n";
    let cases: Vec<(&str, &str, &str)> = vec![
        ("empty vertices file", "", good_e),
        ("empty edges file", good_v, ""),
        ("no id column", "key,n\na,1\n", good_e),
        ("no src column", good_v, "from,to\na,b\n"),
        ("duplicate header", "id,n,n\na,1,2\n", good_e),
        ("empty header name", "id,\na,1\n", good_e),
        ("short row", "id,n\na\n", good_e),
        ("long row", "id,n\na,1,2\n", good_e),
        ("duplicate vertex id", "id,n\na,1\na,2\n", good_e),
        ("empty id", "id,n\n,1\n", good_e),
        ("unknown src", good_v, "src,dst\nzz,b\n"),
        ("unknown dst", good_v, "src,dst\na,zz\n"),
        ("duplicate edge", good_v, "src,dst\na,b\na,b\n"),
        ("truncated quote in vertices", "id,n\na,\"unterminated\n", good_e),
        ("truncated quote in edges", good_v, "src,dst\n\"a\n"),
    ];
    let opts = CsvOptions::default();
    for (what, v, e) in cases {
        let db = Database::open_in_memory();
        match import_csv_str(&db, v, e, "r", &opts) {
            Err(Error::Format { format, .. }) => assert_eq!(format, "csv", "{what}"),
            Err(other) => panic!("{what}: wrong error {other}"),
            Ok(ok) => panic!("{what}: accepted, got {ok:?}"),
        }
        assert!(db.snapshot().relation_kind("r").is_none(), "{what}: the database was touched");
    }
}

// ---------------------------------------------------------------------------------------
// HIF
// ---------------------------------------------------------------------------------------

fn hif_text(seed: u64) -> String {
    let mut rng = Rng::new(seed ^ 0xABCD);
    let nodes = 3 + rng.below(6);
    let hyperedges = 1 + rng.below(4);
    let roles = ["member", "organizer", "attendee"];
    let mut inc = BTreeSet::new();
    for e in 0..hyperedges {
        let k = 1 + rng.below(nodes);
        for _ in 0..k {
            inc.insert((e, rng.below(nodes), roles[rng.below(roles.len())]));
        }
    }
    let mut s = String::from("{\"network-type\": \"undirected\", \"nodes\": [");
    for i in 0..nodes {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!("{{\"node\": \"n{i}\", \"attrs\": {{\"w\": {i}}}}}"));
    }
    s.push_str("], \"edges\": [");
    for e in 0..hyperedges {
        if e > 0 {
            s.push(',');
        }
        s.push_str(&format!("{{\"edge\": \"e{e}\"}}"));
    }
    s.push_str("], \"incidences\": [");
    for (i, (e, n, r)) in inc.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!("{{\"edge\": \"e{e}\", \"node\": \"n{n}\", \"direction\": \"{r}\"}}"));
    }
    s.push_str("]}");
    s
}

/// The structure of a HIF-imported database: sorted `(hyperedge slot, node id, role)`.
fn hif_structure(db: &Database, hyper: &str) -> Result<BTreeSet<(u64, String, String)>> {
    let snap = db.snapshot();
    let mut out = BTreeSet::new();
    for role in snap.roles(hyper)? {
        for v in snap.vertices() {
            let id = match snap.get_property(v, nodus::hif::HIF_ID_COLUMN)? {
                Some(Value::String(s)) => s,
                Some(Value::I64(i)) => i.to_string(),
                _ => snap.slot_of(v)?.to_string(),
            };
            for e in snap.incident(hyper, v, &role)? {
                out.insert((snap.hyperedge_slot_of(e)?, id.clone(), role.clone()));
            }
        }
    }
    Ok(out)
}

#[test]
fn hif_import_export_import_is_structurally_equal_over_25_seeds() -> Result<()> {
    for seed in 0..25u64 {
        let text = hif_text(seed);
        let db = Database::open_in_memory();
        let im = import_hif_str(&db, &text, "h")?;
        assert!(im.incidences > 0, "seed {seed}");
        let first = hif_structure(&db, "h")?;

        let out = export_hif_string(&db.snapshot(), "h")?;
        let db2 = Database::open_in_memory();
        import_hif_str(&db2, &out, "h")?;
        let second = hif_structure(&db2, "h")?;
        assert_eq!(first, second, "seed {seed}: structure changed across the round trip");

        // And the export is itself a fixed point.
        let out2 = export_hif_string(&db2.snapshot(), "h")?;
        let db3 = Database::open_in_memory();
        import_hif_str(&db3, &out2, "h")?;
        assert_eq!(second, hif_structure(&db3, "h")?, "seed {seed}");
    }
    Ok(())
}

#[test]
fn hif_export_preserves_node_attributes() -> Result<()> {
    let text = r#"{"nodes":[{"node":"a","attrs":{"w":3,"tag":"x"}}],
                  "edges":[{"edge":"e"}],
                  "incidences":[{"edge":"e","node":"a"}]}"#;
    let db = Database::open_in_memory();
    let im = import_hif_str(&db, text, "h")?;
    let out = export_hif_string(&db.snapshot(), "h")?;
    assert!(out.contains("\"w\""), "{out}");
    assert!(out.contains("\"tag\""), "{out}");
    let db2 = Database::open_in_memory();
    let im2 = import_hif_str(&db2, &out, "h")?;
    let snap2 = db2.snapshot();
    let v = im2.vertices["a"];
    assert_eq!(snap2.get_property(v, "w")?, Some(Value::I64(3)));
    assert_eq!(snap2.get_property(v, "tag")?, Some(Value::String("x".into())));
    assert_eq!(im.roles, im2.roles);
    Ok(())
}

#[test]
fn hif_malformed_inputs_error_and_never_panic() {
    let cases: Vec<(&str, &str)> = vec![
        ("not JSON", "{"),
        ("not an object", "[]"),
        ("no incidences", "{\"nodes\":[]}"),
        ("incidences not an array", "{\"incidences\":{}}"),
        ("incidence without edge", "{\"incidences\":[{\"node\":\"a\"}]}"),
        ("incidence without node", "{\"incidences\":[{\"edge\":\"e\"}]}"),
        ("bad id type", "{\"incidences\":[{\"edge\":true,\"node\":\"a\"}]}"),
        ("duplicate node id", "{\"nodes\":[{\"node\":\"a\"},{\"node\":\"a\"}],\"incidences\":[]}"),
        (
            "unknown edge",
            "{\"edges\":[{\"edge\":\"e\"}],\"incidences\":[{\"edge\":\"zz\",\"node\":\"a\"}]}",
        ),
        (
            "duplicate incidence",
            "{\"incidences\":[{\"edge\":\"e\",\"node\":\"a\"},{\"edge\":\"e\",\"node\":\"a\"}]}",
        ),
        ("attrs not an object", "{\"incidences\":[],\"nodes\":[{\"node\":\"a\",\"attrs\":3}]}"),
        ("direction not a string", "{\"incidences\":[{\"edge\":\"e\",\"node\":\"a\",\"direction\":7}]}"),
    ];
    for (what, text) in cases {
        let db = Database::open_in_memory();
        match import_hif_str(&db, text, "h") {
            Err(Error::Hif { .. }) => {}
            Err(other) => panic!("{what}: wrong error {other}"),
            Ok(ok) => panic!("{what}: accepted, got {ok:?}"),
        }
        assert!(db.snapshot().relation_kind("h").is_none(), "{what}: the database was touched");
    }
}

// ---------------------------------------------------------------------------------------
// Batch build (T-025)
// ---------------------------------------------------------------------------------------

#[test]
fn add_edges_batch_matches_the_per_edge_path() -> Result<()> {
    for seed in 0..25u64 {
        let (n, edges) = random_graph(seed);

        let per_edge = Database::open_in_memory();
        let mut txn = per_edge.write();
        txn.declare_relation("r")?;
        let a: Vec<_> = (0..n).map(|_| txn.add_vertex().unwrap()).collect();
        let mut added_one_by_one = 0;
        for &(s, t) in &edges {
            if txn.add_edge("r", a[s], a[t])? {
                added_one_by_one += 1;
            }
        }
        txn.commit()?;

        let batched = Database::open_in_memory();
        let mut txn = batched.write();
        txn.declare_relation("r")?;
        let b: Vec<_> = (0..n).map(|_| txn.add_vertex().unwrap()).collect();
        let pairs: Vec<_> = edges.iter().map(|&(s, t)| (b[s], b[t])).collect();
        let added_batched = txn.add_edges_batch("r", &pairs)?;
        txn.commit()?;

        assert_eq!(added_one_by_one, added_batched, "seed {seed}");
        let (s1, s2) = (per_edge.snapshot(), batched.snapshot());
        for i in 0..n {
            for j in 0..n {
                assert_eq!(s1.has_edge("r", a[i], a[j])?, s2.has_edge("r", b[i], b[j])?, "seed {seed}: {i}->{j}");
            }
        }
        // One level either way: the batch builds a level, it does not accumulate.
        assert_eq!(s2.csr("r")?.level_count(), 1, "seed {seed}");
        assert_eq!(s1.csr("r")?.nnz(), s2.csr("r")?.nnz(), "seed {seed}");
    }
    Ok(())
}

#[test]
fn add_edges_batch_is_idempotent_and_rejects_bad_input() -> Result<()> {
    let db = Database::open_in_memory();
    let mut txn = db.write();
    txn.declare_relation("r")?;
    txn.declare_identified_relation("id")?;
    let v: Vec<_> = (0..3).map(|_| txn.add_vertex().unwrap()).collect();
    assert_eq!(txn.add_edges_batch("r", &[(v[0], v[1]), (v[1], v[2]), (v[0], v[1])])?, 2, "duplicates collapse");
    assert_eq!(txn.add_edges_batch("r", &[(v[0], v[1])])?, 0, "already present");
    assert!(matches!(txn.add_edges_batch("nope", &[]), Err(Error::UnknownName(_))));
    assert!(matches!(txn.add_edges_batch("id", &[]), Err(Error::WrongRelationKind { .. })));
    let stale = v[2];
    txn.remove_vertex(stale)?;
    assert!(matches!(txn.add_edges_batch("r", &[(v[0], stale)]), Err(Error::StaleId(_))));
    txn.commit()?;
    Ok(())
}

#[test]
fn add_hyperedges_batch_matches_the_per_hyperedge_path() -> Result<()> {
    let db = Database::open_in_memory();
    let mut txn = db.write();
    txn.declare_hyper_relation("h", &["a", "b"])?;
    let v: Vec<_> = (0..4).map(|_| txn.add_vertex().unwrap()).collect();
    let one = txn.add_hyperedge("h", &[("a", &v[0..1]), ("b", &v[1..3])])?;
    let group_a: &[(&str, &[nodus::VertexId])] = &[("a", &v[1..2]), ("b", &v[2..4])];
    let group_b: &[(&str, &[nodus::VertexId])] = &[("a", &v[3..4])];
    let many = txn.add_hyperedges_batch("h", &[group_a, group_b])?;
    txn.commit()?;
    assert_eq!(many.len(), 2);
    let snap = db.snapshot();
    assert_eq!(snap.members("h", one, "b")?, vec![v[1], v[2]]);
    assert_eq!(snap.members("h", many[0], "b")?, vec![v[2], v[3]]);
    assert_eq!(snap.members("h", many[1], "a")?, vec![v[3]]);
    assert!(snap.members("h", many[1], "b")?.is_empty());
    Ok(())
}
