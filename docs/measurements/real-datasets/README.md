# Raw real-dataset measurement records (lane `real-datasets`)

Same record format as `docs/measurements/t085/README.md`: newline-delimited JSON from
`nodus-bench`, each carrying its own `env`. `readpath-*.jsonl` is the harness's text output
(its table printer, plus JSON lines for `expand_rows`/`small_frontier_vxm` sweeps).
Machine: Apple Silicon, 14 cores, 24 GiB, macOS arm64, `--release`, vendored GraphBLAS
10.5.1 OpenMP ON, engine commit `f20a980` plus the `--path`/HIF harness patch of this lane.

Names: `grqc` ca-GrQc, `epinions` soc-Epinions1, `google` web-Google, `road` roadNet-CA
(SuiteSparse MatrixMarket), `lj` soc-LiveJournal1, `hif-*` HIF hypergraphs. A `-er` suffix is
the Erdos-Renyi control at the *same vertex and edge count* as the dataset. Reproduce with
`scripts/fetch-real-datasets.sh`, `scripts/run-real-datasets.sh`, `scripts/run-livejournal.sh`.
`split-epinions-1level-rerun.jsonl` is a second run of the one record that was an outlier
in the first sweep (see the lane note); both are kept.
