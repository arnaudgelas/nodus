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
//!
//! # OpenMP (D-03/D-04, T-017 groundwork)
//!
//! `GRAPHBLAS_OPENMP=on|off|auto` (default `auto`) selects whether the
//! vendored build is compiled with OpenMP:
//!
//! - `auto`: on macOS, `on` if a Homebrew `libomp` is found (under
//!   `$OpenMP_ROOT`, `$HOMEBREW_PREFIX/opt/libomp`, `/opt/homebrew/opt/libomp`
//!   or `/usr/local/opt/libomp`), else `off`. On other platforms `on` (the
//!   system compiler's own OpenMP runtime -- `libgomp` for gcc -- is what
//!   CMake's `FindOpenMP` picks up; if it finds none the build falls back
//!   to serial and says so).
//! - `on`: as `auto` but the build **fails with instructions** if no OpenMP
//!   toolchain is found (`SUITESPARSE_USE_STRICT=ON` makes CMake fail too).
//! - `off`: `GRAPHBLAS_USE_OPENMP=OFF`, the pre-D-03 serial build.
//!
//! When OpenMP is on, `cargo:rustc-cfg=graphblas_openmp` is emitted for this
//! crate (declared with `cargo::rustc-check-cfg`) and `cargo:openmp=on` is
//! published as `DEP_GRAPHBLAS_OPENMP` for dependents' build scripts (the
//! crate `links = "graphblas"`). An rpath to the OpenMP runtime's directory
//! is added so tests find `libomp.dylib` without `DYLD_LIBRARY_PATH`.

//! # Sanitizers (`GRAPHBLAS_SANITIZE`, §32)
//!
//! `GRAPHBLAS_SANITIZE=thread|address|undefined` builds the *vendored C* with the matching
//! `-fsanitize=` flag (and `-fno-omit-frame-pointer`, `-g`), so that a Rust-side
//! `-Zsanitizer=thread`/`address` run actually instruments GraphBLAS's own code
//! rather than treating the dylib as an opaque, uninstrumented blob. Anything
//! else (including unset) leaves the C build exactly as before. The value is
//! also hashed into nothing -- use a separate `CARGO_TARGET_DIR` per sanitizer,
//! because cargo does not know the C build changed shape.

use std::env;
use std::path::{Path, PathBuf};

/// Resolve `GRAPHBLAS_SANITIZE` into the `-fsanitize=` argument for the C build.
fn resolve_sanitizer() -> Option<String> {
    println!("cargo:rerun-if-env-changed=GRAPHBLAS_SANITIZE");
    match env::var("GRAPHBLAS_SANITIZE").unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "" | "off" | "none" => None,
        "thread" | "tsan" => Some("thread".to_string()),
        "address" | "asan" => Some("address".to_string()),
        "undefined" | "ubsan" => Some("undefined".to_string()),
        other => panic!(
            "GRAPHBLAS_SANITIZE={other:?} is not understood; use `thread`, `address`, `undefined`, or leave it unset"
        ),
    }
}

/// Resolved OpenMP decision for the vendored build.
#[derive(Debug)]
struct OpenMp {
    /// `true` => configure GraphBLAS with `GRAPHBLAS_USE_OPENMP=ON`.
    enabled: bool,
    /// Whether the user demanded `on` (=> the build must fail if OpenMP is
    /// not actually usable) as opposed to `auto`.
    required: bool,
    /// A libomp install prefix (`<prefix>/lib/libomp.dylib`,
    /// `<prefix>/include/omp.h`) when one was located explicitly; `None`
    /// means "let CMake's `FindOpenMP` use the compiler's own runtime".
    prefix: Option<PathBuf>,
}

/// Candidate libomp prefixes, in priority order.
fn libomp_candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(root) = env::var_os("OpenMP_ROOT") {
        v.push(PathBuf::from(root));
    }
    if let Some(brew) = env::var_os("HOMEBREW_PREFIX") {
        v.push(PathBuf::from(brew).join("opt/libomp"));
    }
    v.push(PathBuf::from("/opt/homebrew/opt/libomp"));
    v.push(PathBuf::from("/usr/local/opt/libomp"));
    v
}

fn libomp_prefix_ok(p: &Path) -> bool {
    p.join("include/omp.h").exists()
        && (p.join("lib/libomp.dylib").exists()
            || p.join("lib/libomp.so").exists()
            || p.join("lib/libomp.a").exists())
}

/// Resolve `GRAPHBLAS_OPENMP` (see the module docs).
fn resolve_openmp() -> OpenMp {
    println!("cargo:rerun-if-env-changed=GRAPHBLAS_OPENMP");
    println!("cargo:rerun-if-env-changed=OpenMP_ROOT");
    println!("cargo:rerun-if-env-changed=HOMEBREW_PREFIX");

    let knob = env::var("GRAPHBLAS_OPENMP").unwrap_or_else(|_| "auto".to_string());
    let knob = knob.trim().to_ascii_lowercase();
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let found = libomp_candidates().into_iter().find(|p| libomp_prefix_ok(p));

    match knob.as_str() {
        "off" | "0" | "false" | "no" => OpenMp {
            enabled: false,
            required: false,
            prefix: None,
        },
        "on" | "1" | "true" | "yes" => {
            if target_os == "macos" && found.is_none() {
                panic!(
                    "GRAPHBLAS_OPENMP=on but no OpenMP runtime was found. Apple clang ships \
                     no OpenMP runtime; install one with `brew install libomp` (looked under \
                     $OpenMP_ROOT, $HOMEBREW_PREFIX/opt/libomp, /opt/homebrew/opt/libomp, \
                     /usr/local/opt/libomp for include/omp.h + lib/libomp.dylib), or point \
                     `OpenMP_ROOT` at a prefix containing them, or build with \
                     GRAPHBLAS_OPENMP=off for a serial (single-threaded) GraphBLAS."
                );
            }
            OpenMp {
                enabled: true,
                required: true,
                prefix: found,
            }
        }
        "auto" | "" => {
            if target_os == "macos" {
                OpenMp {
                    enabled: found.is_some(),
                    required: false,
                    prefix: found,
                }
            } else {
                OpenMp {
                    enabled: true,
                    required: false,
                    prefix: found,
                }
            }
        }
        other => panic!("GRAPHBLAS_OPENMP={other:?} is not one of on|off|auto (default auto)"),
    }
}

fn main() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());

    // `graphblas_openmp` is set when the vendored build was compiled with
    // OpenMP (never for `system`, whose OpenMP status is unknown here).
    println!("cargo::rustc-check-cfg=cfg(graphblas_openmp)");

    let header_dir = if cfg!(feature = "system") {
        println!("cargo:openmp=unknown");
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
fn link_vendored(manifest_dir: &Path, _out_dir: &Path) -> PathBuf {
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

    let openmp = resolve_openmp();
    println!(
        "cargo:warning=graphblas-sys: vendored GraphBLAS OpenMP {} (libomp prefix: {})",
        if openmp.enabled { "ON" } else { "OFF" },
        openmp
            .prefix
            .as_deref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "none".to_string())
    );

    // D-04 keeps the JIT **off** in every shipped build (no runtime compiler,
    // no cache directory, no `$HOME/.SuiteSparse` writes). `GRAPHBLAS_JIT=on`
    // exists only so T-018 can build a JIT-enabled library side by side and
    // measure the gap; it is not a supported configuration.
    println!("cargo:rerun-if-env-changed=GRAPHBLAS_JIT");
    let jit = matches!(
        env::var("GRAPHBLAS_JIT")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "on" | "1" | "true" | "yes"
    );
    if jit {
        println!(
            "cargo:warning=graphblas-sys: GRAPHBLAS_JIT=on -- building the vendored GraphBLAS \
             with the runtime JIT ENABLED. This is a T-018 measurement build, not a shipping \
             configuration (D-04 ships JIT OFF)."
        );
    }

    let mut cfg = cmake::Config::new(&src_dir);
    cfg.define("GRAPHBLAS_USE_JIT", if jit { "ON" } else { "OFF" })
        .define("GRAPHBLAS_COMPACT", "OFF")
        .define("BUILD_SHARED_LIBS", "ON")
        .define("GRAPHBLAS_DEMOS", "OFF")
        // nodus never wants the CUDA or Fortran halves of the SuiteSparse
        // policy layer, and they are not merely unused: `SuiteSparsePolicy`
        // defaults `SUITESPARSE_USE_CUDA` to ON and, under
        // `SUITESPARSE_USE_STRICT=ON` (which the `GRAPHBLAS_OPENMP=on` arm
        // below sets so a missing OpenMP is fatal), a *missing* CUDA toolkit
        // becomes a `FATAL_ERROR` too -- "CUDA required for SuiteSparse but not
        // found". That made `GRAPHBLAS_OPENMP=on` unbuildable on every machine
        // without CUDA, i.e. every macOS machine. Turning both off explicitly
        // keeps `strict` meaning only "OpenMP must be real".
        .define("SUITESPARSE_USE_CUDA", "OFF")
        .define("SUITESPARSE_USE_FORTRAN", "OFF")
        .profile("Release")
        .very_verbose(false)
        .build_target("GraphBLAS");

    if openmp.enabled {
        cfg.define("GRAPHBLAS_USE_OPENMP", "ON");
        if openmp.required {
            // Makes CMake itself FATAL_ERROR if FindOpenMP comes up empty.
            cfg.define("SUITESPARSE_USE_STRICT", "ON");
            // ...but STRICT also turns *every* SUITESPARSE_USE_* into a hard
            // requirement, and SuiteSparsePolicy defaults CUDA to ON, so a plain
            // `GRAPHBLAS_OPENMP=on` failed configure here with "CUDA required for
            // SuiteSparse but not found" (§32). We never want CUDA in v0; say so
            // explicitly so STRICT only strengthens the OpenMP requirement.
            cfg.define("SUITESPARSE_USE_CUDA", "OFF");
        }
        if let Some(prefix) = &openmp.prefix {
            // Apple clang + Homebrew libomp: FindOpenMP honours OpenMP_ROOT
            // (CMP0074) for both `omp.h` and `libomp.dylib`.
            cfg.define("OpenMP_ROOT", prefix);
            cfg.define("CMAKE_PREFIX_PATH", prefix);
        }
    } else {
        cfg.define("GRAPHBLAS_USE_OPENMP", "OFF");
    }

    // Sanitizers: instrument the vendored C itself, or a Rust-side -Zsanitizer
    // run only sees uninstrumented calls into libgraphblas.
    if let Some(san) = resolve_sanitizer() {
        // `-fno-sanitize-link-runtime`: the dylib must NOT bring its own copy of the
        // sanitizer runtime. The Rust test executable already links rustc's
        // `librustc-*_rt.{tsan,asan}.dylib`, and with two runtimes in one process the
        // second one to initialise aborts with "Interceptors are not working ...
        // ThreadSanitizer is loaded too late". So the C is *instrumented* here and gets
        // its `__tsan_*`/`__asan_*` symbols resolved at load time from the executable,
        // which on macOS needs `-undefined dynamic_lookup` at the dylib link.
        // ...for TSan. For ASan the dylib's module initialiser calls `__asan_init`
        // *during dyld load*, before any executable-provided runtime is usable, so the
        // C keeps Apple's own ASan runtime and the Rust side is left uninstrumented
        // instead (see `ci/sanitizers.sh`).
        let linux_asan =
            san == "address" && env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux");
        // ELF ASan shared libraries need the runtime in the final Rust executable,
        // just like TSan. Darwin ASan retains its Apple-runtime C-only strategy.
        let uses_rust_runtime = san == "thread" || linux_asan;
        let (cflags, ldflags) = if uses_rust_runtime {
            let c = format!("-fsanitize={san} -fno-omit-frame-pointer -g");
            // Mach-O needs explicit dynamic lookup; ELF permits unresolved shared
            // library symbols, supplied by rustc's sanitizer runtime in the executable.
            let l = if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
                format!("{c} -fno-sanitize-link-runtime -Wl,-undefined,dynamic_lookup")
            } else {
                format!("{c} -fno-sanitize-link-runtime")
            };
            (c, l)
        } else {
            // Darwin `address` and `undefined`: C uses its compiler runtime (UBSan has no
            // rustc runtime to share, and the Rust side is left uninstrumented).
            let c = format!("-fsanitize={san} -fno-omit-frame-pointer -g");
            (c.clone(), c)
        };
        let runtime = if uses_rust_runtime { "Rust executable" } else { "C compiler" };
        println!(
            "cargo:warning=graphblas-sys: vendored GraphBLAS built with -fsanitize={san} \
             (runtime supplied by the {runtime})"
        );
        // SuiteSparse probes for a Fortran compiler, and CMake's Fortran compiler test
        // inherits these linker flags -- gfortran rejects `-fno-sanitize-link-runtime`
        // and the whole configure fails. GraphBLAS itself needs no Fortran.
        cfg.define("SUITESPARSE_USE_FORTRAN", "OFF");
        // CMake compiler/OpenMP probes are executables and need their own runtime.
        // Only the shared GraphBLAS library leaves TSan/Linux ASan symbols for rustc.
        cfg.define("CMAKE_C_FLAGS", &cflags)
            .define("CMAKE_CXX_FLAGS", &cflags)
            .define("CMAKE_EXE_LINKER_FLAGS", &cflags)
            .define("CMAKE_SHARED_LINKER_FLAGS", &ldflags)
            .define("CMAKE_MODULE_LINKER_FLAGS", &ldflags);
    }

    let dst = cfg.build();
    let build_dir = dst.join("build");

    // Trust the CMake cache, not our own guess, for what actually got built.
    // `GRAPHBLAS_HAS_OPENMP`/`OpenMP_C_FOUND` are plain (non-cache) CMake
    // variables, so the durable evidence is FindOpenMP's own record of a
    // successful C-component search plus the non-empty C flags it settled on.
    let cache = std::fs::read_to_string(build_dir.join("CMakeCache.txt")).unwrap_or_default();
    let find_openmp_c_ok = cache.lines().any(|l| {
        l.starts_with("FIND_PACKAGE_MESSAGE_DETAILS_OpenMP_C:INTERNAL=[") && !l.contains("=[]")
    });
    let openmp_c_flags_set = cache.lines().any(|l| {
        l.starts_with("OpenMP_C_FLAGS:STRING=") && l.trim_end().len() > "OpenMP_C_FLAGS:STRING=".len()
    });
    let has_openmp = openmp.enabled && find_openmp_c_ok && openmp_c_flags_set;
    if openmp.enabled && !has_openmp {
        if openmp.required {
            panic!(
                "GRAPHBLAS_OPENMP=on but CMake configured GraphBLAS without OpenMP \
                 (see {}/CMakeCache.txt). Install an OpenMP runtime for your compiler \
                 (`brew install libomp` on macOS with Apple clang) or set OpenMP_ROOT.",
                build_dir.display()
            );
        }
        println!(
            "cargo:warning=graphblas-sys: GRAPHBLAS_OPENMP=auto requested OpenMP but CMake \
             found no OpenMP toolchain; built serial (single-threaded) GraphBLAS."
        );
    }
    if has_openmp {
        println!("cargo:rustc-cfg=graphblas_openmp");
        println!("cargo:openmp=on");
        if let Some(prefix) = &openmp.prefix {
            let lib = prefix.join("lib");
            println!("cargo:rustc-link-search=native={}", lib.display());
            println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib.display());
            println!("cargo:openmp_lib_dir={}", lib.display());
        }
    } else {
        println!("cargo:openmp=off");
    }

    // `cmake::Config::build()` runs `cmake --build`+ optionally install; we
    // did not ask it to install, so the shared lib sits under the build
    // tree it reports back.
    println!("cargo:rustc-link-search=native={}", build_dir.display());
    println!("cargo:rustc-link-lib=dylib=graphblas");
    // So the built dylib is found at test/run time without a manual
    // DYLD_LIBRARY_PATH / LD_LIBRARY_PATH export.
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", build_dir.display());

    src_dir.join("Include")
}

fn generate_bindings(header_dir: &Path, manifest_dir: &Path, out_dir: &Path) {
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
        // §36: `GxB_Container::orientation`, set explicitly at publication so the
        // materialised `nvec_nonempty` goes into the field the load actually reads
        // (`nrows_nonempty` for row-major).
        .allowlist_type("GrB_Orientation")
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
        // §36: the `GxB_JIT_C_CONTROL` values (`GxB_JIT_OFF` .. `GxB_JIT_ON`).
        .allowlist_type("GxB_JIT_Control")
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
        // D-03: `GrB_Global_get_INT32(GrB_GLOBAL, &v, GxB_LIBRARY_OPENMP)` reports
        // whether the linked library was compiled with OpenMP; used by the
        // `openmp_probe` test and by anyone deciding a thread budget (D-18).
        .allowlist_function("GrB_Global_get_INT32")
        // §36 / D-04: `GrB_Global_set_INT32(GrB_GLOBAL, GxB_JIT_OFF, GxB_JIT_C_CONTROL)`
        // is how `graphblas::ensure_init` turns the runtime JIT off in whatever
        // libgraphblas the process actually resolved -- which is not necessarily the
        // vendored, `NJIT`-compiled one (see §36.4).
        .allowlist_function("GrB_Global_set_INT32")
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
        .allowlist_var("GrB_MIN_PLUS_SEMIRING_FP64")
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
