//! Build script for `graphblas-sys`.
//!
//! Two modes, selected by the `system` Cargo feature:
//!
//! - default: drive the vendored `vendor/GraphBLAS` git submodule (pinned to
//!   tag `v10.5.1`) through its CMake build, with the JIT and the "compact"
//!   (no factory kernels) build disabled, and link the resulting shared
//!   library. This is the project's real vendoring path (D-04): the
//!   crates.io GraphBLAS bindings are CC BY-NC, so this crate owns its own.
//! - `system`: skip the submodule build entirely and link against a
//!   system-installed SuiteSparse:GraphBLAS (e.g. the Homebrew `suite-sparse`
//!   formula). See `docs/V0-SCAFFOLD-STATUS.md` for the header/lib paths
//!   used in this environment and why the feature exists.
//!
//! Either way, bindgen runs over `wrapper.h`, which `#include`s the real
//! `GraphBLAS.h` and allow-lists only the subset of the API the `graphblas`
//! safe core (T-012) needs right now.

use std::env;
use std::path::PathBuf;

fn main() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());

    let header_dir = if cfg!(feature = "system") {
        link_system()
    } else {
        link_vendored(&manifest_dir, &out_dir)
    };

    generate_bindings(&header_dir, &manifest_dir, &out_dir);
}

/// Link against a system-installed SuiteSparse:GraphBLAS.
///
/// Honours `GRAPHBLAS_SYSTEM_INCLUDE`/`GRAPHBLAS_SYSTEM_LIB` env vars when
/// set; otherwise falls back to the Homebrew Cellar path confirmed present
/// in this project's development environment (see
/// `docs/V0-SCAFFOLD-STATUS.md`).
fn link_system() -> PathBuf {
    let include = env::var("GRAPHBLAS_SYSTEM_INCLUDE").unwrap_or_else(|_| {
        "/opt/homebrew/Cellar/suite-sparse/7.14.1/include/suitesparse".to_string()
    });
    let lib = env::var("GRAPHBLAS_SYSTEM_LIB")
        .unwrap_or_else(|_| "/opt/homebrew/Cellar/suite-sparse/7.14.1/lib".to_string());

    println!("cargo:rustc-link-search=native={lib}");
    println!("cargo:rustc-link-lib=dylib=graphblas");
    println!("cargo:rerun-if-env-changed=GRAPHBLAS_SYSTEM_INCLUDE");
    println!("cargo:rerun-if-env-changed=GRAPHBLAS_SYSTEM_LIB");

    PathBuf::from(include)
}

/// Build the vendored submodule via CMake and link the resulting library.
fn link_vendored(manifest_dir: &PathBuf, _out_dir: &PathBuf) -> PathBuf {
    // The submodule lives at the workspace root, two levels up from this
    // crate (crates/graphblas-sys -> workspace root -> vendor/GraphBLAS).
    let workspace_root = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("crates/graphblas-sys should be two levels under the workspace root");
    let src_dir = workspace_root.join("vendor/GraphBLAS");

    assert!(
        src_dir.join("CMakeLists.txt").exists(),
        "vendor/GraphBLAS submodule not checked out at {}. Run \
         `git submodule update --init --depth 1 vendor/GraphBLAS`, or build with \
         `--features system` to link a system install instead.",
        src_dir.display()
    );

    println!("cargo:rerun-if-changed={}", src_dir.join("Source").display());
    println!("cargo:rerun-if-changed={}", src_dir.join("Include").display());

    let dst = cmake::Config::new(&src_dir)
        .define("GRAPHBLAS_USE_JIT", "OFF")
        .define("GRAPHBLAS_COMPACT", "OFF")
        .define("GRAPHBLAS_USE_OPENMP", "OFF")
        .define("BUILD_SHARED_LIBS", "ON")
        .define("GRAPHBLAS_DEMOS", "OFF")
        .profile("Release")
        .very_verbose(false)
        .build_target("GraphBLAS")
        .build();

    // `cmake::Config::build()` runs `cmake --build`+ optionally install; we
    // did not ask it to install, so the shared lib sits under the build
    // tree it reports back.
    let build_dir = dst.join("build");
    println!("cargo:rustc-link-search=native={}", build_dir.display());
    println!("cargo:rustc-link-lib=dylib=graphblas");
    // So the built dylib is found at test/run time without a manual
    // DYLD_LIBRARY_PATH / LD_LIBRARY_PATH export.
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", build_dir.display());

    src_dir.join("Include")
}

fn generate_bindings(header_dir: &PathBuf, manifest_dir: &PathBuf, out_dir: &PathBuf) {
    let wrapper = manifest_dir.join("wrapper.h");
    println!("cargo:rerun-if-changed={}", wrapper.display());

    let bindings = bindgen::Builder::default()
        .header(wrapper.to_string_lossy())
        .clang_arg(format!("-I{}", header_dir.display()))
        // Allow-list: only what T-012's safe core needs right now. See
        // docs/V0-SCAFFOLD-STATUS.md for the rationale and what's deferred.
        .allowlist_type("GrB_Info")
        .allowlist_type("GrB_Mode")
        .allowlist_type("GrB_WaitMode")
        .allowlist_type("GrB_Type")
        .allowlist_type("GrB_Matrix")
        .allowlist_type("GrB_Vector")
        .allowlist_type("GrB_Scalar")
        .allowlist_type("GrB_Descriptor")
        .allowlist_type("GrB_Semiring")
        .allowlist_type("GrB_Monoid")
        .allowlist_type("GrB_BinaryOp")
        .allowlist_type("GrB_UnaryOp")
        .allowlist_type("GrB_IndexUnaryOp")
        .allowlist_type("GrB_Desc_Field")
        .allowlist_type("GrB_Desc_Value")
        .allowlist_type("GxB_Option_Field")
        .allowlist_type("GxB_Context")
        .allowlist_type("GxB_Container")
        .allowlist_type("GxB_Container_struct")
        .allowlist_function("GrB_init")
        .allowlist_function("GrB_finalize")
        .allowlist_function("GxB_init")
        .allowlist_function("GxB_Context_new")
        .allowlist_function("GxB_Context_free")
        .allowlist_function("GxB_Context_engage")
        .allowlist_function("GxB_Context_disengage")
        .allowlist_function("GxB_Context_set_INT32")
        .allowlist_function("GxB_Context_get_INT32")
        .allowlist_function("GxB_Context_set_FP64")
        .allowlist_function("GxB_Context_get_FP64")
        .allowlist_function("GrB_Matrix_new")
        .allowlist_function("GrB_Matrix_free")
        .allowlist_function("GrB_Matrix_dup")
        .allowlist_function("GrB_Matrix_resize")
        .allowlist_function("GrB_Matrix_nrows")
        .allowlist_function("GrB_Matrix_ncols")
        .allowlist_function("GrB_Matrix_nvals")
        .allowlist_function("GrB_Matrix_clear")
        .allowlist_function("GrB_Matrix_wait")
        .allowlist_function("GrB_Matrix_setElement_.*")
        .allowlist_function("GrB_Matrix_extractElement_.*")
        .allowlist_function("GrB_Matrix_get_.*")
        .allowlist_function("GrB_Matrix_set_.*")
        .allowlist_function("GrB_Matrix_build_.*")
        .allowlist_function("GrB_Matrix_extractTuples_.*")
        .allowlist_function("GrB_Matrix_extract")
        .allowlist_function("GrB_Matrix_assign")
        .allowlist_function("GrB_Matrix_assign_Scalar")
        .allowlist_function("GrB_Matrix_apply")
        .allowlist_function("GrB_Matrix_apply_BinaryOp1st_Scalar")
        .allowlist_function("GrB_Matrix_apply_BinaryOp2nd_Scalar")
        .allowlist_function("GrB_Matrix_select_Scalar")
        .allowlist_function("GrB_Matrix_reduce_Monoid")
        .allowlist_function("GrB_Matrix_reduce_Monoid_Scalar")
        .allowlist_function("GrB_Matrix_reduce_BinaryOp")
        .allowlist_function("GrB_Matrix_reduce_BinaryOp_Scalar")
        .allowlist_function("GrB_Matrix_eWiseMult_Semiring")
        .allowlist_function("GrB_Matrix_eWiseMult_Monoid")
        .allowlist_function("GrB_Matrix_eWiseMult_BinaryOp")
        .allowlist_function("GrB_Matrix_eWiseAdd_Semiring")
        .allowlist_function("GrB_Matrix_eWiseAdd_Monoid")
        .allowlist_function("GrB_Matrix_eWiseAdd_BinaryOp")
        .allowlist_function("GrB_transpose")
        .allowlist_function("GrB_Vector_new")
        .allowlist_function("GrB_Vector_free")
        .allowlist_function("GrB_Vector_dup")
        .allowlist_function("GrB_Vector_resize")
        .allowlist_function("GrB_Vector_size")
        .allowlist_function("GrB_Vector_nvals")
        .allowlist_function("GrB_Vector_clear")
        .allowlist_function("GrB_Vector_wait")
        .allowlist_function("GrB_Vector_setElement_.*")
        .allowlist_function("GrB_Vector_extractElement_.*")
        .allowlist_function("GrB_Vector_get_.*")
        .allowlist_function("GrB_Vector_set_.*")
        .allowlist_function("GrB_Vector_build_.*")
        .allowlist_function("GrB_Vector_extractTuples_.*")
        .allowlist_function("GrB_Vector_extract")
        .allowlist_function("GrB_Vector_assign")
        .allowlist_function("GrB_Vector_assign_Scalar")
        .allowlist_function("GrB_Vector_apply")
        .allowlist_function("GrB_Vector_select_Scalar")
        .allowlist_function("GrB_Vector_reduce_Monoid_Scalar")
        .allowlist_function("GrB_Vector_reduce_BinaryOp_Scalar")
        .allowlist_function("GrB_Vector_eWiseMult_Semiring")
        .allowlist_function("GrB_Vector_eWiseMult_Monoid")
        .allowlist_function("GrB_Vector_eWiseMult_BinaryOp")
        .allowlist_function("GrB_Vector_eWiseAdd_Semiring")
        .allowlist_function("GrB_Vector_eWiseAdd_Monoid")
        .allowlist_function("GrB_Vector_eWiseAdd_BinaryOp")
        .allowlist_function("GrB_Scalar_new")
        .allowlist_function("GrB_Scalar_free")
        .allowlist_function("GrB_Scalar_dup")
        .allowlist_function("GrB_Scalar_setElement_.*")
        .allowlist_function("GrB_Scalar_extractElement_.*")
        .allowlist_function("GrB_Descriptor_new")
        .allowlist_function("GrB_Descriptor_free")
        .allowlist_function("GrB_Descriptor_set_INT32")
        .allowlist_function("GrB_mxm")
        .allowlist_function("GrB_mxv")
        .allowlist_function("GrB_vxm")
        .allowlist_function("GxB_Vector_load")
        .allowlist_function("GxB_Vector_unload")
        .allowlist_function("GxB_Matrix_load")
        .allowlist_function("GxB_Matrix_unload")
        .allowlist_function("GxB_Container_new")
        .allowlist_function("GxB_Container_free")
        .allowlist_function("GxB_load_Matrix_from_Container")
        .allowlist_function("GxB_unload_Matrix_into_Container")
        .allowlist_function("GxB_load_Vector_from_Container")
        .allowlist_function("GxB_unload_Vector_into_Container")
        .allowlist_function("GrB_Global_set_Scalar")
        .allowlist_function("GrB_Global_get_Scalar")
        // D-15'/D-16' (Stage 1 levels): `GrB_Global_get_VOID` is how a caller obtains
        // the malloc function of GraphBLAS's default arena (`GxB_ARENA_MALLOC + 0`), so a
        // CSR merged in Rust can be placed in memory GraphBLAS itself would have
        // allocated and reclaimed through the same path as every unloaded array.
        .allowlist_function("GrB_Global_get_VOID")
        .allowlist_var("GrB_BOOL")
        .allowlist_var("GrB_INT8")
        .allowlist_var("GrB_INT16")
        .allowlist_var("GrB_INT32")
        .allowlist_var("GrB_INT64")
        .allowlist_var("GrB_UINT8")
        .allowlist_var("GrB_UINT16")
        .allowlist_var("GrB_UINT32")
        .allowlist_var("GrB_UINT64")
        .allowlist_var("GrB_FP32")
        .allowlist_var("GrB_FP64")
        .allowlist_var("GxB_IS_READONLY")
        .allowlist_var("GxB_OUTPUT_IS_READONLY")
        .allowlist_var("GxB_SPARSITY_CONTROL")
        .allowlist_var("GxB_HYPERSPARSE")
        .allowlist_var("GxB_SPARSE")
        .allowlist_var("GxB_BITMAP")
        .allowlist_var("GxB_FULL")
        .allowlist_var("GxB_HYPER_HASH")
        .allowlist_var("GxB_SPARSITY_STATUS")
        .allowlist_var("GxB_WILL_WAIT")
        .allowlist_var("GrB_MATERIALIZE")
        .allowlist_var("GrB_SUCCESS")
        .allowlist_var("GxB_IMPLEMENTATION_MAJOR")
        .allowlist_var("GxB_IMPLEMENTATION_MINOR")
        .allowlist_var("GxB_IMPLEMENTATION_SUB")
        .allowlist_var("GrB_DEFAULT")
        .allowlist_var("GxB_NTHREADS")
        .allowlist_var("GxB_CHUNK")
        .allowlist_var("GrB_GLOBAL")
        // Descriptor fields/values and predefined descriptors.
        .allowlist_var("GrB_OUTP")
        .allowlist_var("GrB_MASK")
        .allowlist_var("GrB_INP0")
        .allowlist_var("GrB_INP1")
        .allowlist_var("GrB_REPLACE")
        .allowlist_var("GrB_COMP")
        .allowlist_var("GrB_STRUCTURE")
        .allowlist_var("GrB_COMP_STRUCTURE")
        .allowlist_var("GrB_TRAN")
        .allowlist_var("GrB_DESC_T0")
        .allowlist_var("GrB_DESC_T1")
        .allowlist_var("GrB_DESC_T0T1")
        .allowlist_var("GrB_DESC_R")
        .allowlist_var("GrB_DESC_RT0")
        // Built-in monoids/semirings/binary/unary/index-unary ops actually
        // used by the `graphblas` crate's op wrappers (T-013). Not the full
        // built-in catalogue -- widen further as callers need more.
        .allowlist_var("GrB_FIRST_BOOL")
        .allowlist_var("GrB_SECOND_BOOL")
        .allowlist_var("GrB_ONEB_BOOL")
        .allowlist_var("GrB_SECOND_FP64")
        .allowlist_var("GrB_SECOND_INT64")
        .allowlist_var("GrB_SECOND_INT32")
        .allowlist_var("GrB_UINT32")
        .allowlist_var("GrB_UINT64")
        .allowlist_var("GrB_LOR")
        .allowlist_var("GrB_LAND")
        .allowlist_var("GrB_LXOR")
        .allowlist_var("GrB_EQ_BOOL")
        .allowlist_var("GrB_PLUS_FP64")
        .allowlist_var("GrB_TIMES_FP64")
        .allowlist_var("GrB_MIN_FP64")
        .allowlist_var("GrB_MAX_FP64")
        .allowlist_var("GrB_PLUS_INT64")
        .allowlist_var("GrB_TIMES_INT64")
        .allowlist_var("GrB_MIN_INT64")
        .allowlist_var("GrB_MAX_INT64")
        .allowlist_var("GrB_IDENTITY_BOOL")
        .allowlist_var("GrB_IDENTITY_FP64")
        .allowlist_var("GrB_IDENTITY_INT64")
        .allowlist_var("GrB_AINV_FP64")
        .allowlist_var("GrB_AINV_INT64")
        .allowlist_var("GrB_LNOT")
        .allowlist_var("GrB_VALUENE_BOOL")
        .allowlist_var("GrB_VALUENE_FP64")
        .allowlist_var("GrB_VALUENE_INT64")
        .allowlist_var("GrB_VALUEGT_FP64")
        .allowlist_var("GrB_VALUEGT_INT64")
        .allowlist_var("GrB_OFFDIAG")
        .allowlist_var("GrB_ROWLE")
        .allowlist_var("GrB_ROWINDEX_INT64")
        .allowlist_var("GrB_LOR_MONOID_BOOL")
        .allowlist_var("GrB_LAND_MONOID_BOOL")
        .allowlist_var("GrB_PLUS_MONOID_FP64")
        .allowlist_var("GrB_PLUS_MONOID_INT64")
        .allowlist_var("GrB_MIN_MONOID_INT64")
        .allowlist_var("GrB_MAX_MONOID_INT64")
        .allowlist_var("GrB_LOR_LAND_SEMIRING_BOOL")
        .allowlist_var("GrB_LAND_LOR_SEMIRING_BOOL")
        .allowlist_var("GrB_PLUS_TIMES_SEMIRING_FP64")
        .allowlist_var("GrB_PLUS_TIMES_SEMIRING_INT64")
        .allowlist_var("GrB_MIN_PLUS_SEMIRING_INT64")
        .allowlist_var("GxB_ANY_PAIR_BOOL")
        .allowlist_var("GxB_MIN_FIRSTI_INT32")
        .allowlist_var("GxB_MIN_FIRSTI_INT64")
        .allowlist_var("GxB_MIN_FIRSTI1_INT32")
        .allowlist_var("GxB_MIN_FIRSTI1_INT64")
        // T-070/T-071 (analytics on live-induced views, `nodus-algo`): the handful of
        // extra built-ins the native BFS / CC / PageRank / triangle-count / s-component
        // kernels need. `GrB_ALL` is the "every index" marker for `assign`/`extract`.
        .allowlist_var("GrB_ALL")
        .allowlist_var("GrB_MIN_SECOND_SEMIRING_INT64")
        .allowlist_var("GxB_MIN_SECONDI_INT64")
        .allowlist_var("GxB_PLUS_PAIR_INT64")
        .allowlist_var("GrB_MINUS_FP64")
        .allowlist_var("GrB_ABS_FP64")
        .allowlist_var("GrB_TRIL")
        .allowlist_var("GrB_VALUEGE_INT64")
        .default_enum_style(bindgen::EnumVariation::Rust {
            non_exhaustive: false,
        })
        .derive_default(true)
        .derive_debug(true)
        .generate()
        .expect("bindgen failed to generate GraphBLAS bindings");

    bindings
        .write_to_file(out_dir.join("bindings.rs"))
        .expect("failed to write bindings.rs");

    // T-011: also drop a copy next to the source, committed to the repo, so
    // `cargo test -p graphblas-sys --test bindings_up_to_date` can diff
    // against a freshly generated copy. See that test for what "no diff"
    // means in the vendored-vs-system-header split.
    println!("cargo:rerun-if-env-changed=GRAPHBLAS_SYS_UPDATE_BINDINGS");
    let committed = manifest_dir.join("src/bindings_generated.rs");
    if env::var_os("GRAPHBLAS_SYS_UPDATE_BINDINGS").is_some() {
        std::fs::copy(out_dir.join("bindings.rs"), &committed)
            .expect("failed to update committed bindings copy");
    }
}
