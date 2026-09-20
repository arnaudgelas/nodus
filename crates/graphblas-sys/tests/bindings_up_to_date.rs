//! T-011: regenerating the bindings should produce no diff against the
//! committed copy at `src/bindings_generated.rs`.
//!
//! The committed copy is *not* `include!`d by `lib.rs` (which always uses
//! the freshly generated `$OUT_DIR/bindings.rs` for the actual build, so a
//! stale commit never breaks compilation) -- it exists purely so this test,
//! reviewers, and diffs across GraphBLAS/bindgen upgrades have something
//! stable to compare against, and so `git log` on this file records exactly
//! how the FFI surface changed over time.
//!
//! This test compares the two files' content ignoring only bindgen's own
//! "Generated on/by" header comment (which embeds a timestamp/hash and is
//! expected to churn on every regeneration regardless of ABI changes).

use std::path::Path;

fn strip_header(src: &str) -> String {
    src.lines()
        .filter(|line| !line.starts_with("/* automatically generated"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn generated_bindings_match_committed_snapshot() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let committed_path = manifest_dir.join("src/bindings_generated.rs");
    let generated_path = Path::new(env!("OUT_DIR")).join("bindings.rs");

    let committed = std::fs::read_to_string(&committed_path).unwrap_or_else(|e| {
        panic!(
            "could not read committed bindings snapshot at {}: {e}. \
             Run `GRAPHBLAS_SYS_UPDATE_BINDINGS=1 cargo build -p graphblas-sys` \
             once to create it.",
            committed_path.display()
        )
    });
    let generated = std::fs::read_to_string(&generated_path).unwrap_or_else(|e| {
        panic!(
            "could not read freshly generated bindings at {}: {e}",
            generated_path.display()
        )
    });

    assert_eq!(
        strip_header(&committed),
        strip_header(&generated),
        "\n\ncrates/graphblas-sys/src/bindings_generated.rs is stale.\n\
         Regenerate with:\n\
         \n    GRAPHBLAS_SYS_UPDATE_BINDINGS=1 cargo build -p graphblas-sys\n\
         \nand commit the result.\n"
    );
}
