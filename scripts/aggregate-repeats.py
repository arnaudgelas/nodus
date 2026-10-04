#!/usr/bin/env python3
"""Aggregate repeated nodus-bench JSONL runs: median / min / max / spread per measurement.

usage: aggregate-repeats.py run1.jsonl run2.jsonl run3.jsonl ...  > summary.tsv

Records are keyed by (record, label|class, frontier, columns). Every numeric timing field
present is summarised across the files. Non-JSON lines (the `# machine=` header, tables) are
ignored. spread = (max - min) / median.
"""
import json, statistics, sys
from collections import OrderedDict

FIELDS = ["before_ns", "after_ns", "speedup", "total_ns", "topology_ns", "gather_ns",
          "gather_fraction", "rust_ns", "graphblas_ns", "matrix_ns", "result_size",
          "rows_per_sec_before", "rows_per_sec_after"]

def key(r):
    return (r.get("record", "?"), r.get("label") or r.get("class") or "", r.get("frontier", ""), r.get("columns", ""))

def main(paths):
    groups = OrderedDict()
    for p in paths:
        for line in open(p):
            line = line.strip()
            if not line.startswith("{"):
                continue
            try:
                r = json.loads(line)
            except ValueError:
                continue
            g = groups.setdefault(key(r), {})
            for f in FIELDS:
                if isinstance(r.get(f), (int, float)):
                    g.setdefault(f, []).append(float(r[f]))
    print("record\tname\tframe\tcols\tfield\tn\tmedian\tmin\tmax\tspread")
    for k, g in groups.items():
        for f, xs in g.items():
            med = statistics.median(xs)
            spread = (max(xs) - min(xs)) / med if med else 0.0
            print("\t".join(str(x) for x in (*k, f, len(xs), f"{med:.4g}", f"{min(xs):.4g}", f"{max(xs):.4g}", f"{spread:.2f}")))

if __name__ == "__main__":
    main(sys.argv[1:])
