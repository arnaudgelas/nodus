// T-018: JIT-off vs JIT-on micro-benchmark for the semirings/ops nodus actually uses.
//
// D-04 builds the vendored SuiteSparse:GraphBLAS with `GRAPHBLAS_USE_JIT=OFF`
// and `GRAPHBLAS_COMPACT=OFF` (all factory kernels precompiled, no runtime
// compiler). This harness measures whether that costs anything on the exact
// operator set the engine calls, by running the same binary against two
// libraries: the shipped JIT-off build and a `GRAPHBLAS_JIT=on` build.
//
// The operator list is the intersection of
//   - `graphblas-sys/build.rs`'s bindgen `allowlist_var` entries for
//     semirings/monoids/binary ops, and
//   - the `ops::Semiring::*` / `ops::*` call sites in `crates/nodus-core/src`
//     and `crates/nodus-algo/src`.
//
// Build (once), then run against each library:
//   cc -O2 -I <GraphBLAS>/Include scripts/jit-audit.c -L <libdir> -lgraphblas -o jit-audit
//   DYLD_LIBRARY_PATH=<libdir> ./jit-audit
//
// Output is one TSV row per operator: name, shape, nnz, best-of-N seconds.

#include <GraphBLAS.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define OK(x)                                                                  \
  do {                                                                         \
    GrB_Info _i = (x);                                                         \
    if (_i != GrB_SUCCESS && _i != GrB_NO_VALUE) {                             \
      fprintf(stderr, "FAIL %s:%d -> %d\n", __FILE__, __LINE__, (int)_i);      \
      exit(1);                                                                 \
    }                                                                          \
  } while (0)

static double now_s(void) {
  struct timespec ts;
  clock_gettime(CLOCK_MONOTONIC, &ts);
  return (double)ts.tv_sec + 1e-9 * (double)ts.tv_nsec;
}

static uint64_t rng_state = 0x243F6A8885A308D3ull;
static uint64_t rng(void) {
  rng_state ^= rng_state << 13;
  rng_state ^= rng_state >> 7;
  rng_state ^= rng_state << 17;
  return rng_state;
}

// A random n-by-n matrix with about `deg` entries per row, of type `ty`.
static GrB_Matrix random_matrix(GrB_Index n, GrB_Index deg, GrB_Type ty) {
  GrB_Index nnz = n * deg;
  GrB_Index *Ix = malloc(nnz * sizeof(GrB_Index));
  GrB_Index *Jx = malloc(nnz * sizeof(GrB_Index));
  GrB_Matrix A = NULL;
  OK(GrB_Matrix_new(&A, ty, n, n));
  for (GrB_Index k = 0; k < nnz; k++) {
    Ix[k] = (rng() % n);
    Jx[k] = (rng() % n);
  }
  if (ty == GrB_BOOL) {
    bool *X = malloc(nnz * sizeof(bool));
    for (GrB_Index k = 0; k < nnz; k++) X[k] = true;
    OK(GrB_Matrix_build_BOOL(A, Ix, Jx, X, nnz, GrB_LOR));
    free(X);
  } else if (ty == GrB_INT64) {
    int64_t *X = malloc(nnz * sizeof(int64_t));
    for (GrB_Index k = 0; k < nnz; k++) X[k] = (int64_t)(rng() % 100) + 1;
    OK(GrB_Matrix_build_INT64(A, Ix, Jx, X, nnz, GrB_PLUS_INT64));
    free(X);
  } else {
    double *X = malloc(nnz * sizeof(double));
    for (GrB_Index k = 0; k < nnz; k++) X[k] = (double)(rng() % 1000) / 1000.0;
    OK(GrB_Matrix_build_FP64(A, Ix, Jx, X, nnz, GrB_PLUS_FP64));
    free(X);
  }
  free(Ix);
  free(Jx);
  OK(GrB_Matrix_wait(A, GrB_MATERIALIZE));
  return A;
}

// A dense-ish random vector with about `nvals` entries.
static GrB_Vector random_vector(GrB_Index n, GrB_Index nvals, GrB_Type ty) {
  GrB_Vector v = NULL;
  OK(GrB_Vector_new(&v, ty, n));
  for (GrB_Index k = 0; k < nvals; k++) {
    GrB_Index i = rng() % n;
    if (ty == GrB_BOOL) {
      OK(GrB_Vector_setElement_BOOL(v, true, i));
    } else if (ty == GrB_INT64) {
      OK(GrB_Vector_setElement_INT64(v, (int64_t)(rng() % 100), i));
    } else {
      OK(GrB_Vector_setElement_FP64(v, 0.5, i));
    }
  }
  OK(GrB_Vector_wait(v, GrB_MATERIALIZE));
  return v;
}

static int REPS = 5;

#define TIME_BLOCK(label, shape, body)                                         \
  do {                                                                         \
    double best = 1e30;                                                        \
    GrB_Index _nv = 0;                                                         \
    for (int r = 0; r < REPS; r++) {                                           \
      double t0 = now_s();                                                     \
      body;                                                                    \
      double dt = now_s() - t0;                                                \
      if (dt < best) best = dt;                                                \
    }                                                                          \
    printf("%s\t%s\t%llu\t%.6f\n", label, shape, (unsigned long long)_nv,      \
           best);                                                              \
    fflush(stdout);                                                            \
  } while (0)

int main(int argc, char **argv) {
  if (argc > 1) REPS = atoi(argv[1]);
  OK(GrB_init(GrB_NONBLOCKING));

  int32_t omp = 0, nthreads = 0;
  GrB_Global_get_INT32(GrB_GLOBAL, &omp, GxB_LIBRARY_OPENMP);
  GrB_Global_get_INT32(GrB_GLOBAL, &nthreads, GxB_NTHREADS);
  int32_t jit = 0;
  GrB_Global_get_INT32(GrB_GLOBAL, &jit, GxB_JIT_C_CONTROL);
  fprintf(stderr, "# library: OPENMP=%d NTHREADS=%d JIT_C_CONTROL=%d\n", omp,
          nthreads, jit);
  printf("# op\tshape\tnvals\tbest_seconds\n");

  // ---- Shapes -------------------------------------------------------------
  // mxm is O(n * deg^2); n = 20k, deg 16 keeps a single product near 0.1 s.
  const GrB_Index NM = 20000, DM = 16;
  // mxv / vxm are the hot engine path (neighbours_out / neighbours_in); a
  // bigger matrix is representative there.
  const GrB_Index NV = 500000, DV = 16;

  GrB_Matrix Ab = random_matrix(NM, DM, GrB_BOOL);
  GrB_Matrix Ai = random_matrix(NM, DM, GrB_INT64);
  GrB_Matrix Af = random_matrix(NM, DM, GrB_FP64);
  GrB_Matrix Vb = random_matrix(NV, DV, GrB_BOOL);
  GrB_Matrix Vi = random_matrix(NV, DV, GrB_INT64);
  GrB_Vector ub = random_vector(NV, NV / 100, GrB_BOOL);
  GrB_Vector ui = random_vector(NV, NV / 100, GrB_INT64);
  GrB_Vector uf = random_vector(NV, NV / 100, GrB_FP64);

  char shape_m[64], shape_v[64];
  snprintf(shape_m, sizeof shape_m, "%llux%llu deg%llu",
           (unsigned long long)NM, (unsigned long long)NM,
           (unsigned long long)DM);
  snprintf(shape_v, sizeof shape_v, "%llux%llu deg%llu",
           (unsigned long long)NV, (unsigned long long)NV,
           (unsigned long long)DV);

  GrB_Matrix C = NULL;
  GrB_Vector w = NULL;

  // ---- mxm: the semirings nodus names ------------------------------------
  // lor_land_bool: two_hop_via_mxm (traversal.rs), comembership.rs, relation.rs
  TIME_BLOCK("mxm GrB_LOR_LAND_SEMIRING_BOOL", shape_m, {
    OK(GrB_Matrix_new(&C, GrB_BOOL, NM, NM));
    OK(GrB_mxm(C, NULL, NULL, GrB_LOR_LAND_SEMIRING_BOOL, Ab, Ab, NULL));
    OK(GrB_Matrix_wait(C, GrB_MATERIALIZE));
    OK(GrB_Matrix_nvals(&_nv, C));
    GrB_Matrix_free(&C);
  });

  // land_lor_bool: allow-listed, no live call site (kept for symmetry).
  TIME_BLOCK("mxm GrB_LAND_LOR_SEMIRING_BOOL", shape_m, {
    OK(GrB_Matrix_new(&C, GrB_BOOL, NM, NM));
    OK(GrB_mxm(C, NULL, NULL, GrB_LAND_LOR_SEMIRING_BOOL, Ab, Ab, NULL));
    OK(GrB_Matrix_wait(C, GrB_MATERIALIZE));
    OK(GrB_Matrix_nvals(&_nv, C));
    GrB_Matrix_free(&C);
  });

  // any_pair_bool: structural composition.
  TIME_BLOCK("mxm GxB_ANY_PAIR_BOOL", shape_m, {
    OK(GrB_Matrix_new(&C, GrB_BOOL, NM, NM));
    OK(GrB_mxm(C, NULL, NULL, GxB_ANY_PAIR_BOOL, Ab, Ab, NULL));
    OK(GrB_Matrix_wait(C, GrB_MATERIALIZE));
    OK(GrB_Matrix_nvals(&_nv, C));
    GrB_Matrix_free(&C);
  });

  // plus_pair_int64: hyperdegree / co-membership counts, triangle count
  // (hyper_analytics.rs, analytics.rs).
  TIME_BLOCK("mxm GxB_PLUS_PAIR_INT64", shape_m, {
    OK(GrB_Matrix_new(&C, GrB_INT64, NM, NM));
    OK(GrB_mxm(C, NULL, NULL, GxB_PLUS_PAIR_INT64, Ai, Ai, NULL));
    OK(GrB_Matrix_wait(C, GrB_MATERIALIZE));
    OK(GrB_Matrix_nvals(&_nv, C));
    GrB_Matrix_free(&C);
  });

  // plus_times_fp64: PageRank (analytics.rs).
  TIME_BLOCK("mxm GrB_PLUS_TIMES_SEMIRING_FP64", shape_m, {
    OK(GrB_Matrix_new(&C, GrB_FP64, NM, NM));
    OK(GrB_mxm(C, NULL, NULL, GrB_PLUS_TIMES_SEMIRING_FP64, Af, Af, NULL));
    OK(GrB_Matrix_wait(C, GrB_MATERIALIZE));
    OK(GrB_Matrix_nvals(&_nv, C));
    GrB_Matrix_free(&C);
  });

  // plus_times_int64 / min_plus_int64: allow-listed.
  TIME_BLOCK("mxm GrB_PLUS_TIMES_SEMIRING_INT64", shape_m, {
    OK(GrB_Matrix_new(&C, GrB_INT64, NM, NM));
    OK(GrB_mxm(C, NULL, NULL, GrB_PLUS_TIMES_SEMIRING_INT64, Ai, Ai, NULL));
    OK(GrB_Matrix_wait(C, GrB_MATERIALIZE));
    OK(GrB_Matrix_nvals(&_nv, C));
    GrB_Matrix_free(&C);
  });

  TIME_BLOCK("mxm GrB_MIN_PLUS_SEMIRING_INT64", shape_m, {
    OK(GrB_Matrix_new(&C, GrB_INT64, NM, NM));
    OK(GrB_mxm(C, NULL, NULL, GrB_MIN_PLUS_SEMIRING_INT64, Ai, Ai, NULL));
    OK(GrB_Matrix_wait(C, GrB_MATERIALIZE));
    OK(GrB_Matrix_nvals(&_nv, C));
    GrB_Matrix_free(&C);
  });

  // ---- mxv / vxm: the hot engine path ------------------------------------
  TIME_BLOCK("mxv GrB_LOR_LAND_SEMIRING_BOOL", shape_v, {
    OK(GrB_Vector_new(&w, GrB_BOOL, NV));
    OK(GrB_mxv(w, NULL, NULL, GrB_LOR_LAND_SEMIRING_BOOL, Vb, ub, NULL));
    OK(GrB_Vector_wait(w, GrB_MATERIALIZE));
    OK(GrB_Vector_nvals(&_nv, w));
    GrB_Vector_free(&w);
  });

  TIME_BLOCK("vxm GrB_LOR_LAND_SEMIRING_BOOL", shape_v, {
    OK(GrB_Vector_new(&w, GrB_BOOL, NV));
    OK(GrB_vxm(w, NULL, NULL, GrB_LOR_LAND_SEMIRING_BOOL, ub, Vb, NULL));
    OK(GrB_Vector_wait(w, GrB_MATERIALIZE));
    OK(GrB_Vector_nvals(&_nv, w));
    GrB_Vector_free(&w);
  });

  // min_firsti / min_secondi: positional semirings, BFS parent vectors
  // (analytics.rs).
  TIME_BLOCK("mxv GxB_MIN_FIRSTI_INT64", shape_v, {
    OK(GrB_Vector_new(&w, GrB_INT64, NV));
    OK(GrB_mxv(w, NULL, NULL, GxB_MIN_FIRSTI_INT64, Vi, ui, NULL));
    OK(GrB_Vector_wait(w, GrB_MATERIALIZE));
    OK(GrB_Vector_nvals(&_nv, w));
    GrB_Vector_free(&w);
  });

  TIME_BLOCK("vxm GxB_MIN_SECONDI_INT64", shape_v, {
    OK(GrB_Vector_new(&w, GrB_INT64, NV));
    OK(GrB_vxm(w, NULL, NULL, GxB_MIN_SECONDI_INT64, ui, Vi, NULL));
    OK(GrB_Vector_wait(w, GrB_MATERIALIZE));
    OK(GrB_Vector_nvals(&_nv, w));
    GrB_Vector_free(&w);
  });

  TIME_BLOCK("vxm GrB_MIN_SECOND_SEMIRING_INT64", shape_v, {
    OK(GrB_Vector_new(&w, GrB_INT64, NV));
    OK(GrB_vxm(w, NULL, NULL, GrB_MIN_SECOND_SEMIRING_INT64, ui, Vi, NULL));
    OK(GrB_Vector_wait(w, GrB_MATERIALIZE));
    OK(GrB_Vector_nvals(&_nv, w));
    GrB_Vector_free(&w);
  });

  TIME_BLOCK("vxm GxB_PLUS_PAIR_INT64", shape_v, {
    OK(GrB_Vector_new(&w, GrB_INT64, NV));
    OK(GrB_vxm(w, NULL, NULL, GxB_PLUS_PAIR_INT64, ui, Vi, NULL));
    OK(GrB_Vector_wait(w, GrB_MATERIALIZE));
    OK(GrB_Vector_nvals(&_nv, w));
    GrB_Vector_free(&w);
  });

  // ---- reduce / ewise / apply / select ------------------------------------
  TIME_BLOCK("reduce_to_vector GrB_PLUS_MONOID_INT64", shape_v, {
    OK(GrB_Vector_new(&w, GrB_INT64, NV));
    OK(GrB_Matrix_reduce_Monoid(w, NULL, NULL, GrB_PLUS_MONOID_INT64, Vi,
                                NULL));
    OK(GrB_Vector_wait(w, GrB_MATERIALIZE));
    OK(GrB_Vector_nvals(&_nv, w));
    GrB_Vector_free(&w);
  });

  TIME_BLOCK("reduce_to_vector GrB_LOR_MONOID_BOOL", shape_v, {
    OK(GrB_Vector_new(&w, GrB_BOOL, NV));
    OK(GrB_Matrix_reduce_Monoid(w, NULL, NULL, GrB_LOR_MONOID_BOOL, Vb, NULL));
    OK(GrB_Vector_wait(w, GrB_MATERIALIZE));
    OK(GrB_Vector_nvals(&_nv, w));
    GrB_Vector_free(&w);
  });

  {
    GrB_Vector a = random_vector(NV, NV / 2, GrB_FP64);
    GrB_Vector b = random_vector(NV, NV / 2, GrB_FP64);
    TIME_BLOCK("vector_ewise_add GrB_PLUS_FP64", shape_v, {
      OK(GrB_Vector_new(&w, GrB_FP64, NV));
      OK(GrB_Vector_eWiseAdd_BinaryOp(w, NULL, NULL, GrB_PLUS_FP64, a, b,
                                      NULL));
      OK(GrB_Vector_wait(w, GrB_MATERIALIZE));
      OK(GrB_Vector_nvals(&_nv, w));
      GrB_Vector_free(&w);
    });
    TIME_BLOCK("vector_ewise_mult GrB_TIMES_FP64", shape_v, {
      OK(GrB_Vector_new(&w, GrB_FP64, NV));
      OK(GrB_Vector_eWiseMult_BinaryOp(w, NULL, NULL, GrB_TIMES_FP64, a, b,
                                       NULL));
      OK(GrB_Vector_wait(w, GrB_MATERIALIZE));
      OK(GrB_Vector_nvals(&_nv, w));
      GrB_Vector_free(&w);
    });
    TIME_BLOCK("vector_ewise_add GrB_MINUS_FP64", shape_v, {
      OK(GrB_Vector_new(&w, GrB_FP64, NV));
      OK(GrB_Vector_eWiseAdd_BinaryOp(w, NULL, NULL, GrB_MINUS_FP64, a, b,
                                      NULL));
      OK(GrB_Vector_wait(w, GrB_MATERIALIZE));
      OK(GrB_Vector_nvals(&_nv, w));
      GrB_Vector_free(&w);
    });
    TIME_BLOCK("vector_apply GrB_ABS_FP64", shape_v, {
      OK(GrB_Vector_new(&w, GrB_FP64, NV));
      OK(GrB_Vector_apply(w, NULL, NULL, GrB_ABS_FP64, a, NULL));
      OK(GrB_Vector_wait(w, GrB_MATERIALIZE));
      OK(GrB_Vector_nvals(&_nv, w));
      GrB_Vector_free(&w);
    });
    {
      GrB_Scalar s = NULL;
      OK(GrB_Scalar_new(&s, GrB_FP64));
      OK(GrB_Scalar_setElement_FP64(s, 0.5));
      TIME_BLOCK("vector_select GrB_VALUEGT_FP64", shape_v, {
        OK(GrB_Vector_new(&w, GrB_FP64, NV));
        OK(GrB_Vector_select_Scalar(w, NULL, NULL, GrB_VALUEGT_FP64, a, s,
                                    NULL));
        OK(GrB_Vector_wait(w, GrB_MATERIALIZE));
        OK(GrB_Vector_nvals(&_nv, w));
        GrB_Vector_free(&w);
      });
      GrB_Scalar_free(&s);
    }
    {
      GrB_Scalar s = NULL;
      OK(GrB_Scalar_new(&s, GrB_FP64));
      TIME_BLOCK("reduce_to_scalar GrB_PLUS_MONOID_FP64", shape_v, {
        OK(GrB_Vector_reduce_Monoid_Scalar(s, NULL, GrB_PLUS_MONOID_FP64, a,
                                           NULL));
        _nv = 1;
      });
      GrB_Scalar_free(&s);
    }
    GrB_Vector_free(&a);
    GrB_Vector_free(&b);
  }

  // ---- matrix select / apply used by the level + transpose paths ----------
  TIME_BLOCK("transpose BOOL", shape_v, {
    OK(GrB_Matrix_new(&C, GrB_BOOL, NV, NV));
    OK(GrB_transpose(C, NULL, NULL, Vb, NULL));
    OK(GrB_Matrix_wait(C, GrB_MATERIALIZE));
    OK(GrB_Matrix_nvals(&_nv, C));
    GrB_Matrix_free(&C);
  });

  {
    GrB_Scalar s = NULL;
    OK(GrB_Scalar_new(&s, GrB_INT64));
    OK(GrB_Scalar_setElement_INT64(s, 50));
    TIME_BLOCK("matrix_select GrB_VALUEGT_INT64", shape_v, {
      OK(GrB_Matrix_new(&C, GrB_INT64, NV, NV));
      OK(GrB_Matrix_select_Scalar(C, NULL, NULL, GrB_VALUEGT_INT64, Vi, s,
                                  NULL));
      OK(GrB_Matrix_wait(C, GrB_MATERIALIZE));
      OK(GrB_Matrix_nvals(&_nv, C));
      GrB_Matrix_free(&C);
    });
    GrB_Scalar_free(&s);
  }

  GrB_Matrix_free(&Ab);
  GrB_Matrix_free(&Ai);
  GrB_Matrix_free(&Af);
  GrB_Matrix_free(&Vb);
  GrB_Matrix_free(&Vi);
  GrB_Vector_free(&ub);
  GrB_Vector_free(&ui);
  GrB_Vector_free(&uf);
  GrB_finalize();
  return 0;
}
