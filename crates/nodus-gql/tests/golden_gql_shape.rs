//! Result shaping: `ORDER BY` (multi-key, `ASC`/`DESC`, null placement), `DISTINCT`,
//! `SKIP`/`OFFSET` + `LIMIT`, `AS` aliases, scalar expressions in `RETURN` / `WHERE` /
//! `ORDER BY`, and the explicit refusals around them.
//!
//! Every answer is checked against an independent naive oracle (`common::shape_oracle`: plain
//! values, a hand-written stable insertion sort, its own null rule) over the fixture constants,
//! and the unshaped golden answers of `docs/golden-queries.md` are re-derived through shaped
//! spellings. The semantics under test are written up in `nodus_gql::shape`.

mod common;
use std::cmp::Ordering;

use common::shape_oracle::{self as so, key, s, Key, V};
use common::*;
use nodus::Value;
use nodus_gql::shape::order_cmp;
use nodus_gql::{compile, execute, Cell, GqlError, Output};

fn v_of(fx: &Fx, c: &Cell) -> V {
    match c {
        Cell::Vertex(x) => s(fx.names_of(&[*x])[0]),
        Cell::Null => V::Null,
        Cell::Value(Value::String(x)) => V::S(x.clone()),
        Cell::Value(Value::I64(n)) => V::I(*n),
        Cell::Value(Value::F64(x)) => V::F(*x),
        Cell::Value(Value::Bool(b)) => V::B(*b),
        Cell::Value(Value::Null) => V::Null,
        other => panic!("unexpected cell {other:?}"),
    }
}

fn run(fx: &Fx, text: &str) -> (Vec<String>, Vec<Vec<V>>) {
    let snap = fx.db.snapshot();
    match execute(&snap, text).unwrap_or_else(|e| panic!("{text}: {e}")) {
        Output::Table { columns, rows } => (
            columns,
            rows.iter()
                .map(|r| r.iter().map(|c| v_of(fx, c)).collect())
                .collect(),
        ),
        other => panic!("{text}: expected a table, got {other:?}"),
    }
}

fn rows(fx: &Fx, text: &str) -> Vec<Vec<V>> {
    run(fx, text).1
}

fn err(fx: &Fx, text: &str) -> GqlError {
    let snap = fx.db.snapshot();
    match compile(text).and_then(|c| c.run(&snap)) {
        Err(e) => e,
        Ok(o) => panic!("{text}: expected an error, got {o:?}"),
    }
}

fn names(rows: &[Vec<V>]) -> Vec<String> {
    rows.iter()
        .map(|r| match &r[0] {
            V::S(x) => x.clone(),
            other => panic!("{other:?}"),
        })
        .collect()
}

const P: &str = "MATCH (p:Person) ";

// ------------------------------------------------------------------ ORDER BY

#[test]
fn order_by_single_key_both_directions() {
    let fx = build();
    let people = so::people();
    for (dir, desc) in [
        ("", false),
        (" ASC", false),
        (" ASCENDING", false),
        (" DESC", true),
        (" DESCENDING", true),
    ] {
        let got = rows(&fx, &format!("{P}RETURN p.name, p.age ORDER BY p.age{dir}"));
        let want = so::project(&so::order(&people, &[key(1, desc)]), &[0, 1]);
        assert_eq!(got, want, "direction `{dir}`");
    }
    // Keywords are case-insensitive, like every other keyword.
    assert_eq!(
        rows(
            &fx,
            &format!("{P}return p.name order by p.age desc limit 1")
        ),
        vec![vec![s("erin")]]
    );
}

#[test]
fn order_by_multi_key_with_ties() {
    let fx = build();
    let people = so::people();
    // city ascending (null = carol last), then age descending.
    let got = rows(
        &fx,
        &format!("{P}RETURN p.name, p.city, p.age ORDER BY p.city, p.age DESC"),
    );
    let want = so::project(
        &so::order(&people, &[key(2, false), key(1, true)]),
        &[0, 2, 1],
    );
    assert_eq!(got, want);
    assert_eq!(
        names(&got),
        ["erin", "dave", "heidi", "frank", "grace", "bob", "alice", "carol"].map(String::from)
    );
    // Ties fall through to the default (id) order, so a single tied key is stable.
    let got = rows(&fx, &format!("{P}RETURN p.name ORDER BY p.city"));
    let want = so::project(&so::order(&people, &[key(2, false)]), &[0]);
    assert_eq!(got, want);
    assert_eq!(
        names(&got),
        ["dave", "erin", "frank", "heidi", "alice", "bob", "grace", "carol"].map(String::from)
    );
}

#[test]
fn nulls_ordering_rule() {
    let fx = build();
    let people = so::people();
    // Null is the greatest value: last ascending, first descending.
    let asc = names(&rows(&fx, &format!("{P}RETURN p.name ORDER BY p.city")));
    assert_eq!(asc.last().unwrap(), "carol");
    let desc = names(&rows(
        &fx,
        &format!("{P}RETURN p.name ORDER BY p.city DESC"),
    ));
    assert_eq!(desc.first().unwrap(), "carol");
    assert_eq!(desc, names(&so::order(&people, &[key(2, true)])));
    // Explicit placement overrides, per key.
    for (clause, desc, nf) in [
        ("p.city NULLS FIRST", false, Some(true)),
        ("p.city NULLS LAST", false, Some(false)),
        ("p.city DESC NULLS FIRST", true, Some(true)),
        ("p.city DESC NULLS LAST", true, Some(false)),
    ] {
        let got = rows(&fx, &format!("{P}RETURN p.name ORDER BY {clause}"));
        let want = so::project(
            &so::order(
                &people,
                &[Key {
                    col: 2,
                    desc,
                    nulls_first: nf,
                }],
            ),
            &[0],
        );
        assert_eq!(got, want, "{clause}");
    }
    // A property missing everywhere (Org has no age) is all-null: order falls back to ids.
    let got = rows(&fx, "MATCH (o:Org) RETURN o.name ORDER BY o.age DESC");
    assert_eq!(names(&got), ["acme", "globex", "initech"].map(String::from));
}

#[test]
fn order_by_alias_expression_and_unreturned_variable() {
    let fx = build();
    let people = so::people();
    // Alias.
    let got = rows(
        &fx,
        &format!("{P}RETURN p.name AS who, p.age AS a ORDER BY a DESC"),
    );
    assert_eq!(
        got,
        so::project(&so::order(&people, &[key(1, true)]), &[0, 1])
    );
    // Expression key: name length, then name descending.
    let got = rows(
        &fx,
        &format!("{P}RETURN p.name ORDER BY size(p.name), p.name DESC"),
    );
    let mut want: Vec<&str> = PEOPLE.iter().map(|p| p.0).collect();
    want.sort_by(|a, b| a.chars().count().cmp(&b.chars().count()).then(b.cmp(a)));
    assert_eq!(names(&got), want);
    // A key that the RETURN does not mention.
    let got = rows(&fx, &format!("{P}RETURN p.name ORDER BY p.age"));
    assert_eq!(
        got,
        so::project(&so::order(&people, &[key(1, false)]), &[0])
    );
    // Alias wins over a variable of the same name.
    let got = rows(
        &fx,
        &format!("{P}RETURN p.age AS p ORDER BY p DESC LIMIT 2"),
    );
    assert_eq!(got, vec![vec![V::I(52)], vec![V::I(44)]]);
    // Ordering vertices themselves: by id.
    let got = rows(&fx, &format!("{P}RETURN p ORDER BY p DESC LIMIT 3"));
    assert_eq!(names(&got), ["heidi", "grace", "frank"].map(String::from));
}

#[test]
fn order_by_over_a_join_and_optional_match() {
    let fx = build();
    let got = rows(
        &fx,
        "MATCH (a:Person)-[:knows]->(b:Person) RETURN a.name, b.name ORDER BY b.age DESC, a.name LIMIT 4",
    );
    let age = |n: &str| PEOPLE.iter().find(|p| p.0 == n).unwrap().1;
    let mut want: Vec<(&str, &str)> = KNOWS.to_vec();
    want.sort_by(|x, y| age(y.1).cmp(&age(x.1)).then(x.0.cmp(y.0)));
    let want: Vec<Vec<V>> = want.iter().take(4).map(|(a, b)| vec![s(a), s(b)]).collect();
    assert_eq!(got, want);

    // OPTIONAL MATCH: heidi knows nobody; her null sorts last ascending, first descending.
    let q = "MATCH (p:Person) OPTIONAL MATCH (p)-[:knows]->(x) RETURN p.name, x.name AS friend ORDER BY friend";
    let got = rows(&fx, q);
    assert_eq!(got.len(), 9, "8 knows edges + heidi with no friend");
    assert_eq!(got.last().unwrap(), &vec![s("heidi"), V::Null]);
    let got = rows(&fx, &format!("{q} DESC"));
    assert_eq!(got[0], vec![s("heidi"), V::Null]);
}

// --------------------------------------------------------------- SKIP / OFFSET / LIMIT

#[test]
fn skip_offset_limit_interplay() {
    let fx = build();
    let people = so::people();
    let ordered = so::order(&people, &[key(1, true)]);
    for (skip, limit) in [
        (0, Some(3)),
        (2, Some(3)),
        (2, None),
        (7, Some(5)),
        (8, None),
        (20, Some(3)),
        (3, Some(0)),
    ] {
        for word in ["SKIP", "OFFSET"] {
            let lim = limit.map_or(String::new(), |n| format!(" LIMIT {n}"));
            let got = rows(
                &fx,
                &format!("{P}RETURN p.name, p.age ORDER BY p.age DESC {word} {skip}{lim}"),
            );
            let want = so::project(&so::slice(ordered.clone(), skip, limit), &[0, 1]);
            assert_eq!(got, want, "{word} {skip}{lim}");
        }
    }
    // Without ORDER BY the slice is of the default (identity) order, the same order the
    // unshaped query has.
    let got = rows(&fx, &format!("{P}RETURN p SKIP 2 LIMIT 3"));
    assert_eq!(names(&got), ["carol", "dave", "erin"].map(String::from));
    assert_eq!(
        verts(&fx, &format!("{P}RETURN p LIMIT 5")),
        ["alice", "bob", "carol", "dave", "erin"]
    );
    let got = rows(&fx, &format!("{P}RETURN p SKIP 0 LIMIT 5"));
    assert_eq!(
        names(&got),
        ["alice", "bob", "carol", "dave", "erin"].map(String::from)
    );
    // The unshaped `LIMIT` keeps its Output shape.
    assert!(matches!(
        execute(&fx.db.snapshot(), &format!("{P}RETURN p LIMIT 2")).unwrap(),
        Output::Vertices(_)
    ));
}

// ------------------------------------------------------------------------ DISTINCT

#[test]
fn distinct_is_explicit_and_results_are_sets() {
    let fx = build();
    let people = so::people();
    let want_city = so::dedup(so::project(&so::order(&people, &[key(2, false)]), &[2]));
    let a = rows(&fx, &format!("{P}RETURN DISTINCT p.city ORDER BY p.city"));
    assert_eq!(a, want_city);
    assert_eq!(
        a,
        vec![
            vec![s("Bern")],
            vec![s("Geneva")],
            vec![s("Zurich")],
            vec![V::Null]
        ]
    );
    // Set semantics: DISTINCT changes nothing (there is no bag mode to opt out of).
    let b = rows(&fx, &format!("{P}RETURN p.city ORDER BY p.city"));
    assert_eq!(a, b);
    // Expression results are de-duplicated too.
    let got = rows(
        &fx,
        &format!("{P}RETURN DISTINCT p.age > 35 AS senior ORDER BY senior"),
    );
    assert_eq!(got, vec![vec![V::B(false)], vec![V::B(true)]]);
    let got = rows(
        &fx,
        &format!("{P}RETURN p.age > 35 AS senior ORDER BY senior DESC"),
    );
    assert_eq!(got, vec![vec![V::B(true)], vec![V::B(false)]]);
    // De-duplication keeps the best-ordered match: oldest first picks the city's oldest person's slot.
    let got = rows(&fx, &format!("{P}RETURN p.city ORDER BY p.age DESC"));
    assert_eq!(
        got,
        vec![
            vec![s("Bern")],
            vec![s("Zurich")],
            vec![s("Geneva")],
            vec![V::Null]
        ]
    );
    // Combined with the window.
    let got = rows(
        &fx,
        &format!("{P}RETURN DISTINCT p.city ORDER BY p.city DESC SKIP 1 LIMIT 2"),
    );
    assert_eq!(got, vec![vec![s("Zurich")], vec![s("Geneva")]]);
}

// ------------------------------------------------------------- golden answers, shaped

#[test]
fn golden_answers_survive_shaped_spellings() {
    let fx = build();
    // GQ-07..09 style: alice -[:knows*1..2]-> x is {bob, carol, dave} (golden literal).
    let q = "MATCH (a:Person)-[:knows*1..2]->(x) WHERE a.name = 'alice'";
    let golden = ["bob", "carol", "dave"];
    assert_eq!(verts(&fx, &format!("{q} RETURN x")), golden);
    let by_name = rows(&fx, &format!("{q} RETURN DISTINCT x.name ORDER BY x.name"));
    assert_eq!(names(&by_name), golden);
    let desc = rows(&fx, &format!("{q} RETURN x.name AS n ORDER BY n DESC"));
    assert_eq!(names(&desc), ["dave", "carol", "bob"].map(String::from));
    let by_age = rows(
        &fx,
        &format!("{q} RETURN x.name ORDER BY x.age DESC LIMIT 2"),
    );
    assert_eq!(names(&by_age), ["bob", "dave"].map(String::from)); // 41, 35, 29
                                                                   // GQ-05/06: Zurich people alice, bob, grace; carol (null city) is excluded by `=`.
    let z = rows(
        &fx,
        &format!("{P}WHERE p.city = 'Zurich' RETURN p.name ORDER BY p.name DESC"),
    );
    assert_eq!(names(&z), ["grace", "bob", "alice"].map(String::from));
    // The same answer through an expression-only WHERE (residual path).
    let z2 = rows(
        &fx,
        &format!("{P}WHERE lower(p.city) = 'zurich' RETURN p.name ORDER BY p.name DESC"),
    );
    assert_eq!(z, z2);
    // COUNT golden (3 orgs) shaped with an alias.
    assert_eq!(
        rows(&fx, "MATCH (o:Org) RETURN COUNT(o) AS n"),
        vec![vec![V::I(3)]]
    );
}

// -------------------------------------------------------------- aliases and columns

#[test]
fn aliases_and_default_column_names() {
    let fx = build();
    let (cols, r) = run(
        &fx,
        &format!("{P}WHERE p.name = 'alice' RETURN p.name AS who, p.age + 1 AS next, p.age * 2"),
    );
    assert_eq!(cols, ["who", "next", "p.age * 2"]);
    assert_eq!(r, vec![vec![s("alice"), V::I(31), V::I(60)]]);
    let (cols, _) = run(
        &fx,
        &format!("{P}RETURN lower(p.name), p.age % 7, COUNT(p), SUM(p.age) AS total"),
    );
    assert_eq!(cols, ["lower(p.name)", "p.age % 7", "COUNT(p)", "total"]);
    let (cols, _) = run(
        &fx,
        &format!("{P}RETURN p.age + 1 * 2 - (3 - 1), -p.age, NOT p.active, p.city IS NOT NULL"),
    );
    assert_eq!(
        cols,
        [
            "(p.age + (1 * 2)) - (3 - 1)",
            "-p.age",
            "NOT p.active",
            "p.city IS NOT NULL"
        ]
    );
    // Duplicate column names are refused, with a way out.
    match err(&fx, &format!("{P}RETURN p.name AS x, p.age AS x")) {
        GqlError::Bind(m) => assert!(m.contains("duplicate result column `x`"), "{m}"),
        e => panic!("{e:?}"),
    }
    assert!(matches!(
        err(&fx, &format!("{P}RETURN p.name + 'x', p.name + 'x'")),
        GqlError::Bind(_)
    ));
}

// --------------------------------------------------------------------- expressions

#[test]
fn arithmetic_comparison_and_precedence() {
    let fx = build();
    let alice = format!("{P}WHERE p.name = 'alice' RETURN ");
    let one = |expr: &str| -> V { rows(&fx, &format!("{alice}{expr} AS x"))[0][0].clone() };
    // alice.age = 30
    assert_eq!(one("p.age + 2 * 3"), V::I(36));
    assert_eq!(one("(p.age + 2) * 3"), V::I(96));
    assert_eq!(one("p.age - 10 - 5"), V::I(15), "left associative");
    assert_eq!(one("-p.age + 100"), V::I(70));
    assert_eq!(one("p.age / 4"), V::I(7), "integer division truncates");
    assert_eq!(one("-p.age / 4"), V::I(-7));
    assert_eq!(one("p.age % 7"), V::I(2));
    assert_eq!(
        one("-p.age % 7"),
        V::I(-2),
        "remainder takes the dividend's sign"
    );
    assert_eq!(one("p.age / 4.0"), V::F(7.5));
    assert_eq!(one("p.age * 0.5 + 1"), V::F(16.0));
    assert_eq!(one("p.age > 29"), V::B(true));
    assert_eq!(one("p.age >= 31"), V::B(false));
    assert_eq!(one("p.age <> 30"), V::B(false));
    assert_eq!(one("p.age != 31"), V::B(true));
    assert_eq!(
        one("p.age = 30.0"),
        V::B(true),
        "numbers compare as numbers"
    );
    assert_eq!(
        one("p.name = 30"),
        V::B(false),
        "a kind mismatch is not equal"
    );
    assert_eq!(one("p.name < 30"), V::Null, "a kind mismatch is unordered");
    assert_eq!(one("p.age < -1"), V::B(false));
    assert_eq!(one("p.age <-1"), V::B(false), "`<-` is read as `< -`");
    assert_eq!(one("1 + 2 * 3 - 4 / 2"), V::I(5));
    assert_eq!(one("p.active AND p.age > 18 OR false"), V::B(true));
    assert_eq!(one("NOT p.active OR p.age = 30"), V::B(true));
    assert_eq!(one("p.active XOR true"), V::B(false));
    assert_eq!(one("p.city IS NULL"), V::B(false));
    assert_eq!(one("p.city IS NOT NULL"), V::B(true));
    // Over every person, against the oracle.
    let got = rows(
        &fx,
        &format!("{P}RETURN p.name, p.age * 2 + 1 AS x ORDER BY x DESC"),
    );
    let want = so::project(&so::order(&so::people(), &[key(1, true)]), &[0, 1]);
    let want: Vec<Vec<V>> = want
        .into_iter()
        .map(|r| {
            let V::I(a) = r[1] else { panic!() };
            vec![r[0].clone(), V::I(a * 2 + 1)]
        })
        .collect();
    assert_eq!(got, want);
}

#[test]
fn null_propagation_and_three_valued_logic() {
    let fx = build();
    // carol has no city.
    let carol = format!("{P}WHERE p.name = 'carol' RETURN ");
    let one = |expr: &str| -> V { rows(&fx, &format!("{carol}{expr} AS x"))[0][0].clone() };
    assert_eq!(one("p.city || '!'"), V::Null);
    assert_eq!(one("size(p.city)"), V::Null);
    assert_eq!(one("p.city = 'Zurich'"), V::Null);
    assert_eq!(one("p.city <> 'Zurich'"), V::Null);
    assert_eq!(one("p.city = 'Zurich' OR p.age > 20"), V::B(true));
    assert_eq!(one("p.city = 'Zurich' OR p.age > 50"), V::Null);
    assert_eq!(one("p.city = 'Zurich' AND p.age > 50"), V::B(false));
    assert_eq!(one("p.city = 'Zurich' AND p.age > 20"), V::Null);
    assert_eq!(one("NOT (p.city = 'Zurich')"), V::Null);
    assert_eq!(
        one("p.city = NULL"),
        V::Null,
        "= NULL is never true: use IS NULL"
    );
    assert_eq!(one("coalesce(p.city, 'n/a')"), s("n/a"));
    assert_eq!(one("coalesce(p.city, p.city)"), V::Null);
    // Short-circuit: the right side is never evaluated when the left decides.
    assert_eq!(one("false AND p.age / 0 > 1"), V::B(false));
    assert_eq!(one("true OR p.age / 0 > 1"), V::B(true));
    // WHERE keeps only exact `true`.
    let kept = rows(
        &fx,
        &format!("{P}WHERE p.city = 'Zurich' OR p.age > 50 RETURN p.name"),
    );
    assert_eq!(
        names(&kept),
        ["alice", "bob", "erin", "grace"].map(String::from)
    );
    let kept = rows(
        &fx,
        &format!("{P}WHERE NOT (p.city = 'Zurich') RETURN p.name"),
    );
    assert_eq!(
        names(&kept),
        ["dave", "erin", "frank", "heidi"].map(String::from),
        "carol's null is not true"
    );
}

#[test]
fn builtin_functions() {
    let fx = build();
    let alice = format!("{P}WHERE p.name = 'alice' RETURN ");
    let one = |expr: &str| -> V { rows(&fx, &format!("{alice}{expr} AS x"))[0][0].clone() };
    assert_eq!(one("size(p.name)"), V::I(5));
    assert_eq!(one("length(p.city)"), V::I(6));
    assert_eq!(
        one("char_length('héllo')"),
        V::I(5),
        "characters, not bytes"
    );
    assert_eq!(one("abs(p.age - 40)"), V::I(10));
    assert_eq!(one("abs(0 - 2.5)"), V::F(2.5));
    assert_eq!(one("lower('AbC')"), s("abc"));
    assert_eq!(one("UPPER(p.name)"), s("ALICE"));
    assert_eq!(one("trim('  x ')"), s("x"));
    assert_eq!(one("substring(p.name, 1, 3)"), s("lic"));
    assert_eq!(one("substring(p.name, 3)"), s("ce"));
    assert_eq!(one("substring(p.name, 9)"), s(""));
    assert_eq!(one("p.name || '@' || p.city"), s("alice@Zurich"));
    assert_eq!(one("p.name + '-' + p.city"), s("alice-Zurich"));
    assert_eq!(one("coalesce(NULL, p.city, 'x')"), s("Zurich"));
    assert_eq!(one("floor(2.7)"), V::F(2.0));
    assert_eq!(one("ceil(2.1)"), V::F(3.0));
    assert_eq!(one("round(2.5)"), V::F(3.0));
    assert_eq!(one("round(0 - 2.5)"), V::F(-3.0), "half away from zero");
    assert_eq!(one("tostring(p.age) || '!'"), s("30!"));
    assert_eq!(one("tostring(1.0)"), s("1.0"));
    assert_eq!(one("tointeger('42')"), V::I(42));
    assert_eq!(one("tointeger('x')"), V::Null);
    assert_eq!(one("tointeger(2.9)"), V::I(2));
    assert_eq!(one("tofloat('1.5')"), V::F(1.5));
    assert_eq!(one("tofloat(p.age)"), V::F(30.0));
    // Over all people: lengths against the oracle.
    let got = rows(
        &fx,
        &format!("{P}RETURN DISTINCT size(p.name) AS n ORDER BY n"),
    );
    let mut lens: Vec<i64> = PEOPLE.iter().map(|p| p.0.chars().count() as i64).collect();
    lens.sort();
    lens.dedup();
    assert_eq!(got, lens.iter().map(|n| vec![V::I(*n)]).collect::<Vec<_>>());
}

// ------------------------------------------------------------------ WHERE expressions

#[test]
fn where_expressions_residual_and_engine_forms() {
    let fx = build();
    let snap = fx.db.snapshot();
    // Engine forms are unchanged: still one set-valued chain, filter before expand.
    let c = compile("MATCH (p:Person) WHERE p.age > 30 AND p.city = 'Zurich' RETURN p").unwrap();
    assert!(c.spec(&snap).unwrap().is_some());
    assert_eq!(
        verts(
            &fx,
            "MATCH (p:Person) WHERE p.age > 30 AND p.city = 'Zurich' RETURN p"
        ),
        ["bob", "grace"]
    );

    type Person = (&'static str, i64, Option<&'static str>, bool);
    type Case = (&'static str, Box<dyn Fn(&Person) -> bool>);
    let cases: Vec<Case> = vec![
        ("p.age + 1 > 40", Box::new(|p| p.1 + 1 > 40)),
        (
            "p.city = 'Zurich' OR p.city = 'Bern'",
            Box::new(|p| matches!(p.2, Some("Zurich" | "Bern"))),
        ),
        ("NOT p.active", Box::new(|p| !p.3)),
        (
            "p.active AND p.age < 40 AND p.city IS NOT NULL",
            Box::new(|p| p.3 && p.1 < 40 && p.2.is_some()),
        ),
        (
            "size(p.name) = 5 AND p.age > 30",
            Box::new(|p| p.0.len() == 5 && p.1 > 30),
        ),
        ("40 < p.age", Box::new(|p| 40 < p.1)),
        (
            "p.age % 2 = 0 AND (p.city = 'Bern' OR p.age > 40)",
            Box::new(|p| p.1 % 2 == 0 && (p.2 == Some("Bern") || p.1 > 40)),
        ),
        (
            "p.age > 30 AND p.age + p.age > 80",
            Box::new(|p| p.1 > 30 && p.1 * 2 > 80),
        ),
        (
            "coalesce(p.city, 'none') = 'none'",
            Box::new(|p| p.2.is_none()),
        ),
    ];
    for (cond, f) in cases {
        let got = rows(&fx, &format!("{P}WHERE {cond} RETURN p.name"));
        let want: Vec<&str> = PEOPLE.iter().filter(|p| f(p)).map(|p| p.0).collect();
        assert_eq!(names(&got), want, "{cond}");
    }
    // Two variables in one comparison, over a join: who knows someone older?
    let got = rows(
        &fx,
        "MATCH (a:Person)-[:knows]->(b:Person) WHERE a.age < b.age RETURN a.name, b.name",
    );
    let age = |n: &str| PEOPLE.iter().find(|p| p.0 == n).unwrap().1;
    let mut want: Vec<Vec<V>> = KNOWS
        .iter()
        .filter(|(a, b)| age(a) < age(b))
        .map(|(a, b)| vec![s(a), s(b)])
        .collect();
    // default order = identity of a then b = fixture insertion order
    want.sort_by_key(|r| {
        let n = |v: &V| {
            PEOPLE
                .iter()
                .position(|p| V::S(p.0.to_string()) == *v)
                .unwrap()
        };
        (n(&r[0]), n(&r[1]))
    });
    assert_eq!(got, want);
    // A residual WHERE over a variable that is not returned (joined through).
    let got = rows(&fx, "MATCH (a:Person)-[:knows]->(b:Person) WHERE b.age > a.age + 10 RETURN a.name ORDER BY a.name");
    let mut want: Vec<&str> = KNOWS
        .iter()
        .filter(|(a, b)| age(b) > age(a) + 10)
        .map(|(a, _)| *a)
        .collect();
    want.sort();
    want.dedup();
    assert_eq!(names(&got), want);
    // Residual mixed with an engine predicate (which is still pushed down).
    let got = rows(
        &fx,
        &format!("{P}WHERE p.city = 'Zurich' AND p.age % 2 = 0 RETURN p.name"),
    );
    assert_eq!(names(&got), ["alice", "grace"].map(String::from)); // 30 and 44 are even
}

// ----------------------------------------------------------------------- aggregates

#[test]
fn grouped_queries_with_aliases_and_ordering() {
    let fx = build();
    // count and average age per city, biggest group first, then city.
    let got = rows(
        &fx,
        &format!(
            "{P}RETURN p.city AS city, COUNT(p) AS n, AVG(p.age) AS mean ORDER BY n DESC, city"
        ),
    );
    let mut cities: Vec<Option<&str>> = PEOPLE.iter().map(|p| p.2).collect();
    cities.sort();
    cities.dedup();
    let mut want: Vec<Vec<V>> = cities
        .iter()
        .map(|c| {
            let ages: Vec<i64> = PEOPLE.iter().filter(|p| p.2 == *c).map(|p| p.1).collect();
            vec![
                c.map_or(V::Null, s),
                V::I(ages.len() as i64),
                V::F(ages.iter().sum::<i64>() as f64 / ages.len() as f64),
            ]
        })
        .collect();
    want = so::order(&want, &[key(1, true), key(0, false)]);
    assert_eq!(got, want);
    assert_eq!(got[0][0], s("Zurich"));
    assert_eq!(
        got.last().unwrap()[0],
        V::Null,
        "the null group sorts last ascending"
    );

    // Expression group key; ordering by the structurally-equal expression of the return item.
    let got = rows(
        &fx,
        &format!("{P}RETURN lower(p.city) AS c, MAX(p.age) AS oldest ORDER BY lower(p.city) DESC"),
    );
    let want: Vec<Vec<V>> = vec![
        vec![s("zurich"), V::I(44)],
        vec![s("geneva"), V::I(38)],
        vec![s("bern"), V::I(52)],
        vec![V::Null, V::I(29)],
    ];
    // DESC: null first.
    let want: Vec<Vec<V>> = std::iter::once(want[3].clone())
        .chain(want[..3].iter().cloned())
        .collect();
    assert_eq!(got, want);

    // Ordering by a returned aggregate written out, window, SUM and MIN.
    let got = rows(&fx, &format!("{P}RETURN p.active AS a, SUM(p.age) AS total, MIN(p.age) ORDER BY SUM(p.age) DESC LIMIT 1"));
    let total = |act: bool| {
        PEOPLE
            .iter()
            .filter(|p| p.3 == act)
            .map(|p| p.1)
            .sum::<i64>()
    };
    let best = total(true) > total(false);
    assert_eq!(got[0][..2], [V::B(best), V::I(total(best))]);
    assert_eq!(got.len(), 1);

    // Sole aggregate, aliased: a one-row table (the unshaped sole COUNT is Output::Count).
    assert_eq!(
        rows(&fx, &format!("{P}RETURN COUNT(p) AS n SKIP 0")),
        vec![vec![V::I(8)]]
    );
    assert_eq!(
        rows(&fx, &format!("{P}RETURN COUNT(p) AS n SKIP 1")),
        Vec::<Vec<V>>::new()
    );
}

// ------------------------------------------------------------------------- refusals

#[test]
fn refusals_are_explicit() {
    let fx = build();
    let un = |text: &str, needle: &str| match err(&fx, text) {
        GqlError::Unsupported(m) => assert!(m.contains(needle), "{text}: {m}"),
        e => panic!("{text}: expected Unsupported, got {e:?}"),
    };
    let bind = |text: &str, needle: &str| match err(&fx, text) {
        GqlError::Bind(m) => assert!(m.contains(needle), "{text}: {m}"),
        e => panic!("{text}: expected Bind, got {e:?}"),
    };
    let eval = |text: &str, needle: &str| match err(&fx, text) {
        GqlError::Eval(m) => assert!(m.contains(needle), "{text}: {m}"),
        e => panic!("{text}: expected Eval, got {e:?}"),
    };
    let syn = |text: &str| {
        assert!(
            matches!(err(&fx, text), GqlError::Syntax { .. }),
            "{text}: {:?}",
            err(&fx, text)
        )
    };

    // Not supported with shaping.
    un(
        "MATCH (p:Person) RETURN p ORDER BY p.age UNION MATCH (q:Org) RETURN q",
        "UNION",
    );
    un(
        "MATCH (p:Person) RETURN p UNION MATCH (q:Org) RETURN q.name AS n",
        "UNION",
    );
    un(
        "MATCH (b) =[h:meeting {organizer: a}]= RETURN b ORDER BY b",
        "hyperedge role-constraint",
    );
    un("MATCH (p:Person) WHERE p.name = 'alice' WITH p.name MATCH (p)-[:knows]->(x) RETURN x.name ORDER BY x.name", "WITH");
    un(
        "MATCH (p:Person) WHERE p.name = 'alice' RETURN COUNT(p) + 1 AS n",
        "over aggregates",
    );
    un("MATCH (p:Person) RETURN COUNT(*) AS n", "COUNT(*)");
    un(
        "MATCH (p:Person) RETURN COUNT(p.age) AS n",
        "COUNT(var.col)",
    );
    un("MATCH (:Person) RETURN 1 + 1 AS two", "no variable");
    // An unknown column is the engine's typed error, as in unshaped queries.
    assert!(matches!(
        err(&fx, &format!("{P}RETURN p.nosuch + 1 AS x")),
        GqlError::Engine(_)
    ));
    un(
        "MATCH (p:Person) OPTIONAL MATCH (p)-[:knows]->(x) WHERE size(x.name) > 3 RETURN p",
        "OPTIONAL MATCH",
    );
    // Bind-time errors.
    bind(
        "MATCH (p:Person) RETURN nosuch(p.name) AS x",
        "unknown function `nosuch`",
    );
    bind(
        "MATCH (p:Person) RETURN size(p.name, 1) AS x",
        "takes 1 argument",
    );
    bind(
        "MATCH (p:Person) RETURN substring(p.name) AS x",
        "takes 2 to 3",
    );
    bind("MATCH (p:Person) RETURN coalesce() AS x", "at least 1");
    bind(
        "MATCH (p:Person) RETURN q.name AS x",
        "unbound variable `q`",
    );
    bind(
        "MATCH (p:Person) RETURN p.name ORDER BY q.age",
        "unbound variable `q`",
    );
    bind(
        "MATCH (p:Person) WHERE q.age + 1 > 3 RETURN p.name",
        "unbound variable `q`",
    );
    bind(
        "MATCH (p:Person) WHERE COUNT(p) > 1 RETURN p.name",
        "aggregate cannot appear in WHERE",
    );
    bind(
        "MATCH (p:Person) RETURN p.name ORDER BY COUNT(p)",
        "must be returned",
    );
    bind(
        "MATCH (p:Person) RETURN p.city AS c, COUNT(p) AS n ORDER BY p.age",
        "grouped query",
    );
    bind(
        "MATCH (a:Person)-[e:sent]->(b) RETURN e.weight + 1 AS w",
        "edge variable",
    );
    // A residual WHERE may only mention variables of the first MATCH.
    bind(
        "MATCH (p:Person) WHERE x.age + 1 > 2 OPTIONAL MATCH (p)-[:knows]->(x) RETURN p.name AS n",
        "unbound variable `x`",
    );
    // ... while the engine forms are fine inside OPTIONAL MATCH next to a shaped RETURN.
    assert_eq!(
        rows(
            &fx,
            "MATCH (p:Person) OPTIONAL MATCH (p)-[:knows]->(x) WHERE x.age > 40 RETURN p.name AS n"
        )
        .len(),
        8
    );
    // Data-dependent evaluation errors (clear, typed, never a panic or a wrap).
    eval(&format!("{P}RETURN p.age + 'x' AS x"), "cannot apply `+`");
    eval(&format!("{P}RETURN p.name - 1 AS x"), "cannot apply `-`");
    eval(
        &format!("{P}RETURN p.age || 'x' AS x"),
        "`||` needs two strings",
    );
    eval(&format!("{P}RETURN p.age / 0 AS x"), "division by zero");
    eval(&format!("{P}RETURN p.age % 0 AS x"), "division by zero");
    eval(&format!("{P}RETURN p.age / 0.0 AS x"), "division by zero");
    eval(
        &format!("{P}RETURN p.age * 9223372036854775807 AS x"),
        "overflow",
    );
    eval(
        &format!("{P}RETURN 9223372036854775807 + p.age AS x"),
        "overflow",
    );
    eval(
        &format!("{P}RETURN size(p.age) AS x"),
        "size() needs a string",
    );
    eval(
        &format!("{P}RETURN lower(p.age) AS x"),
        "lower() needs a string",
    );
    eval(
        &format!("{P}RETURN abs(p.name) AS x"),
        "abs() needs a number",
    );
    eval(
        &format!("{P}RETURN substring(p.name, 0 - 1) AS x"),
        "non-negative",
    );
    eval(&format!("{P}WHERE p.age RETURN p.name"), "needs a boolean");
    eval(
        &format!("{P}WHERE NOT p.age RETURN p.name"),
        "NOT needs a boolean",
    );
    eval(
        &format!("{P}RETURN p.name AND true AS x"),
        "AND needs a boolean",
    );
    eval(&format!("{P}RETURN -p.name AS x"), "cannot negate");
    eval(
        &format!("{P}RETURN tostring(p) AS x"),
        "tostring() cannot convert",
    );
    // An aggregate over a non-numeric column keeps the unshaped error.
    eval(&format!("{P}RETURN SUM(p.name) AS x"), "non-numeric");
    // Syntax errors.
    syn(&format!("{P}RETURN p ORDER p.age"));
    syn(&format!("{P}RETURN p ORDER BY"));
    syn(&format!("{P}RETURN p LIMIT 2 SKIP 1"));
    syn(&format!("{P}RETURN p SKIP -1"));
    syn(&format!("{P}RETURN p SKIP x"));
    syn(&format!("{P}RETURN p ORDER BY p.age NULLS"));
    syn(&format!("{P}RETURN p ORDER BY p.age NULLS MAYBE"));
    syn(&format!("{P}RETURN p.age + AS x"));
    syn(&format!("{P}RETURN (p.age"));
    syn(&format!("{P}RETURN p.age AS"));
    syn(&format!("{P}RETURN"));
    syn(&format!("{P}RETURN p.age IS 3"));
    syn(&format!("{P}RETURN p.age =="));
    syn(&format!("{P}WHERE p.age > RETURN p"));
    syn(&format!("{P}RETURN SUM(p) AS x"));
}

// ------------------------------------------------------------------ total order, determinism

#[test]
fn order_cmp_is_a_total_order_with_null_greatest() {
    let c = |v: Value| Cell::Value(v);
    let vals = [
        c(Value::Bool(false)),
        c(Value::Bool(true)),
        c(Value::I64(-3)),
        c(Value::F64(-0.5)),
        c(Value::I64(2)),
        c(Value::F64(2.5)),
        c(Value::F64(f64::NAN)),
        c(Value::String("a".into())),
        c(Value::String("b".into())),
        c(Value::Timestamp(5)),
        c(Value::Bytes(vec![1])),
        Cell::Null,
    ];
    // Already listed in ascending order: bool < numbers (NaN last among them) < string <
    // timestamp < bytes < null.
    for (i, a) in vals.iter().enumerate() {
        for (j, b) in vals.iter().enumerate() {
            assert_eq!(order_cmp(a, b), i.cmp(&j), "{a:?} vs {b:?}");
            assert_eq!(order_cmp(a, b), order_cmp(b, a).reverse(), "antisymmetry");
        }
    }
    assert_eq!(
        order_cmp(&c(Value::I64(2)), &c(Value::F64(2.0))),
        Ordering::Equal,
        "int and float are one kind"
    );
    assert_eq!(order_cmp(&Cell::Null, &c(Value::Null)), Ordering::Equal);
}

#[test]
fn shaped_results_are_deterministic() {
    let fx = build();
    for q in [
        "MATCH (p:Person) RETURN p.city, p.age % 3 AS m ORDER BY m DESC, p.city",
        "MATCH (a:Person)-[:knows]->(b) RETURN a.name, COUNT(b) AS n ORDER BY n DESC",
        "MATCH (a:Person)-[:knows*1..3]->(b) RETURN DISTINCT b.name ORDER BY b.age SKIP 1 LIMIT 4",
    ] {
        let first = rows(&fx, q);
        for _ in 0..5 {
            assert_eq!(rows(&fx, q), first, "{q}");
        }
    }
}

#[test]
fn shaped_query_plans_and_explains() {
    let fx = build();
    let snap = fx.db.snapshot();
    let c =
        compile("MATCH (p:Person) WHERE p.age > 30 RETURN p.name AS n ORDER BY n LIMIT 2").unwrap();
    let text = c.explain(&snap).unwrap();
    assert!(text.contains("shaped result"), "{text}");
    // The plan of the base query is scope-verified like any other.
    nodus_gql::verify_scopes(&c.plan_origins(&snap).unwrap()).unwrap();
    assert!(
        c.spec(&snap).unwrap().is_none(),
        "a shaped query is not one engine spec"
    );
}

/// `COUNT(DISTINCT v)` is accepted (by the staged pipeline): every aggregate here already ranges
/// over distinct bindings, so it must equal `COUNT(v)`.
#[test]
fn count_distinct_equals_count_under_set_semantics() {
    let fx = build();
    let snap = fx.db.snapshot();
    let n = |o: &nodus_gql::Output| match o {
        nodus_gql::Output::Count(n) => *n as i64,
        nodus_gql::Output::Table { rows, .. } => match &rows[0][0] {
            nodus_gql::Cell::Value(nodus::Value::I64(n)) => *n,
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    let a = nodus_gql::execute(&snap, "MATCH (p:Person) RETURN COUNT(DISTINCT p) AS n").unwrap();
    let b = nodus_gql::execute(&snap, "MATCH (p:Person) RETURN COUNT(p) AS n").unwrap();
    assert_eq!(n(&a), n(&b));
}
