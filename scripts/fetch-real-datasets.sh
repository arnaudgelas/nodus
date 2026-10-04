#!/bin/sh
# Fetch the public datasets used by docs/lane-notes/real-datasets.md into data/real/ (git-ignored).
# Terms: SNAP datasets are public research data from snap.stanford.edu (no formal licence file;
# cite Leskovec et al.); roadNet-CA is also served by the SuiteSparse Matrix Collection;
# HIF example files come from HIF-org/HIF-standard (repository licence: MIT; the underlying
# datasets keep their original terms, see the lane note).
set -eu
cd "$(dirname "$0")/.."
mkdir -p data/real && cd data/real
for f in ca-GrQc soc-Epinions1 web-Google soc-LiveJournal1; do
  [ -f "$f.txt" ] || { curl -fsSLO "https://snap.stanford.edu/data/$f.txt.gz" && gunzip -k "$f.txt.gz"; }
done
[ -f roadNet-CA/roadNet-CA.mtx ] || { curl -fsSLO https://suitesparse-collection-website.herokuapp.com/MM/SNAP/roadNet-CA.tar.gz && tar xzf roadNet-CA.tar.gz; }
B=https://raw.githubusercontent.com/HIF-org/HIF-standard/main/tutorials/data
for f in contacts_high_school.hif.json email-enron.json publications.hif.json; do
  [ -f "$f" ] || curl -fsSLO "$B/$f"
done
