//! Measurement (not a correctness test): ordered predicate cost on a larger graph.
//!
//! ```text
//! GQL_MEASURE_N=200000 cargo test -p nodus-gql --release --test measure_ordered -- --ignored --nocapture
//! ```
//!
//! Prints the median wall time per query shape; see `docs/measurements/gql/`.

use std::time::Instant;

use nodus::{Database, Value};

#[test]
#[ignore = "measurement, run explicitly in release mode"]
fn ordered_predicate_cost() {
    let n: usize = std::env::var("GQL_MEASURE_N").ok().and_then(|s| s.parse().ok()).unwrap_or(200_000);
    let db = Database::open_in_memory();
    {
        let mut t = db.write();
        t.declare_relation("knows").unwrap();
        let ids: Vec<_> = (0..n)
            .map(|i| {
                let v = t.add_vertex().unwrap();
                t.set_label(v, "Person").unwrap();
                t.set_property(v, "age", Value::I64((i % 100) as i64)).unwrap();
                v
            })
            .collect();
        for i in 0..n {
            t.add_edge("knows", ids[i], ids[(i * 7 + 1) % n]).unwrap();
        }
        t.commit().unwrap();
    }
    let snap = db.snapshot();
    let queries = [
        ("ordered, selective (age >= 98)", "MATCH (a:Person) WHERE a.age >= 98 RETURN COUNT(a)"),
        ("ordered after hop (x.age < 2)", "MATCH (a:Person)-[:knows]->(x) WHERE x.age < 2 RETURN COUNT(x)"),
        ("equality baseline (a.age = 98)", "MATCH (a:Person) WHERE a.age = 98 RETURN COUNT(a)"),
    ];
    for (name, q) in queries {
        let c = nodus_gql::compile(q).unwrap();
        let mut times: Vec<f64> = (0..7)
            .map(|_| {
                let t = Instant::now();
                let _ = c.run(&snap).unwrap();
                t.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("n={n} {name}: median {:.2} ms (min {:.2}, max {:.2})", times[3], times[0], times[6]);
    }
}
