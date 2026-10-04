#!/usr/bin/env python3
"""Fail if a fenced code block in docs/api-guide.md is not a verbatim, contiguous excerpt of the
example file it claims to come from.

  ```rust    blocks must be excerpts of crates/nodus/examples/api_guide.rs
  ```python  blocks must be excerpts of crates/nodus-py/examples/api_guide.py

Comparison ignores indentation and blank lines (the guide dedents excerpts that live inside a
function). The example files are what CI actually compiles/runs, so a guide sample that matches
them is a sample that was checked.

  scripts/check-api-guide.py
"""
import pathlib
import re
import sys

root = pathlib.Path(__file__).resolve().parent.parent
guide = (root / "docs" / "api-guide.md").read_text()
sources = {
    "rust": root / "crates" / "nodus" / "examples" / "api_guide.rs",
    "python": root / "crates" / "nodus-py" / "examples" / "api_guide.py",
}


def norm(text):
    return [ln.strip() for ln in text.splitlines() if ln.strip()]


src_lines = {lang: norm(p.read_text()) for lang, p in sources.items()}
bad = 0
count = {"rust": 0, "python": 0}
for m in re.finditer(r"^```(rust|python)\n(.*?)^```$", guide, re.S | re.M):
    lang, body = m.group(1), norm(m.group(2))
    count[lang] += 1
    hay = src_lines[lang]
    found = any(hay[i : i + len(body)] == body for i in range(len(hay) - len(body) + 1)) if body else False
    if not found:
        bad += 1
        line = guide[: m.start()].count("\n") + 1
        print(f"docs/api-guide.md:{line}: {lang} block is not an excerpt of {sources[lang].name}", file=sys.stderr)
if bad:
    sys.exit(1)
print(f"api-guide: {count['rust']} rust and {count['python']} python blocks match their example files")
