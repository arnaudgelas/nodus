# EP-04 Phase P refresh

**Run date:** 2026-11-10

**Engine revision:** `5f34ed3dc191485f04bbd88273c3bc0f85be4b77`

**Prototype revision:** `54fe2c9b48e53c2f25ec45a944625d41f7d873d4`

This is a reproducible technical replay, not the final EP-04 workload result.
The final weighted workload depends on external evidence from EP-03.

## Method and provenance

The historical `prototype/experiments/value_split.py` was exported from the
`phase-p-prototype` branch into an isolated temporary directory. The run used
CPython 3.12.13, `python-graphblas` 2025.2.0, and
`suitesparse-graphblas` 9.4.5.0 with `PYTHONHASHSEED=0`.

The generator built 20,400 vertices and 156,616 edges. Each of 18 golden query
shapes ran for five measured repetitions after warm-up. The script instruments
`BaseExpression.new` and classifies literal `mxm`, `vxm`/`mxv`, and other
GraphBLAS expression time. It does not measure Rust, Rust FFI overhead, masked
operations as a separate bucket, or LAGraph. Those are limitations, not zeroes.

Reproduction:

```sh
TEMP_DIR=$(mktemp -d /tmp/nodus-phase-p.XXXXXX)
git archive phase-p-prototype prototype | tar -x -C "$TEMP_DIR"
uv venv --python 3.12 "$TEMP_DIR/.venv"
uv pip install --python "$TEMP_DIR/.venv/bin/python" \
  python-graphblas==2025.2.0 pandas pytest
cd "$TEMP_DIR/prototype"
PYTHONHASHSEED=0 ../.venv/bin/python experiments/value_split.py
```

Exact primary measurements are preserved in
`docs/evidence/phase-p-value-split-2026-11-10.yaml`. Its source CSV SHA-256 is
recorded in that file.

## Result

- Literal `mxm + vxm/mxv` attributed time: 33.62%. This clears the
  historical 30% threshold.
- Total query wall time: 6.42%. This does not establish that 30% of end-to-end
  time needs `mxm`.

The fresh primary fraction is below the historical 43.6% and the later 41.68%
audit replay. It remains above 30%, but only under the narrow attributed-time
denominator. Two guarded co-membership queries account for all measured `mxm`.
The equal-weighted synthetic query mix is therefore sensitive to both timing
noise and workload weights. Instrumentation overhead measured -14.8%, which is
noise rather than a credible speed-up and further limits fine-grained claims.

The experiment does not satisfy EP-04's requested full attribution. The Python
prototype has no Rust or Rust FFI layer and exposes no LAGraph timings. A final
run must add those buckets or record why the chosen real workload has none.

## WALK correction

The prototype's unbounded reach uses a visited-mask closure immediately. That
does not preserve exact minimum-length WALK semantics for `min_len > 1` on
cycles. Current Rust code first executes exactly `min` unmasked WALK steps, then
uses visited-mask closure while retaining endpoints. Current oracle tests cover
cycles, self-loops, and longer alternative walks. The prototype replay remains
useful for timing its historical workload, but not as semantic evidence for the
current reach implementation.

## Five-criterion assessment

1. Three of five users report unmet value: **not met**. The EP-03 register is
   zero of five.
2. S-02, S-03, and S-05 decided; T-015-P clean: **partially met**. Numeric
   records exist; S-02 policy remains unresolved. The TSan harness was clean in
   its historical matrix.
4. At least 30% in `mxm`/masked/LAGraph work: **narrowly met only for the
   attributed denominator**. The replay gives 33.62% of `mxm + vxm/mxv`, but
   6.42% of total wall time.
5. Mutation patterns known from users: **not met**. EP-03 must supply rates,
   batches, deletes, and concurrency.

## Go/no-go assessment

The five original criteria are not all met, so this refresh cannot issue the
original go decision. The engineering owner override remains historical fact,
not evidence that the product gates passed.

No architecture change is adopted from this replay. The maintainer should make
the GraphBLAS decision only after EP-03 supplies a weighted workload and EP-04
can compare end-to-end Rust, FFI, vector, matrix, masked, and analytics time.
Until then, retain GraphBLAS for the developer preview and keep a pure-Rust
kernel as a conditional alternative rather than a scheduled rewrite.
