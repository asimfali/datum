#!/usr/bin/env bash
# Render only PDFs produced by this test run.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $# != 1 || -z $1 || $1 == -* ]]; then
    echo "Usage: bash scripts/eskd-render.sh <mcadr-model-test-filter>" >&2
    exit 2
fi

tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
TMPDIR="$tmp" cargo test -q -p mcadr-model --lib "$1"

shopt -s nullglob
files=("$tmp"/datum-eskd-*.pdf)
if (( ! ${#files[@]} )); then
    echo "No datum-eskd-*.pdf generated for '$1'. Check the test filter and output name." >&2
    exit 1
fi
mkdir -p render
out=$(mktemp -d render/eskd.XXXXXXXX)
echo "$out"
for pdf in "${files[@]}"; do
    name=${pdf##*/datum-eskd-}
    mv "$pdf" "$out/$name"
    python3 scripts/pdf_png.py "$out/$name" --out "$out/${name%.pdf}-{}.png"
done
