#!/usr/bin/env bash
# Copy the standard starter library (material, rule, tool) next to the executable.
# Only missing files are copied: no deletions, no overwrites, safe to rerun.
# Usage: install-starter-library.sh <source-root> <exe-dir>
set -euo pipefail
set -C

if [ "$#" -ne 2 ]; then
  echo "Usage: $0 <source-root> <exe-dir>" >&2
  exit 2
fi

src=$1
exe_dir=$2
[ -d "$src" ] || { echo "source root $src is not a directory" >&2; exit 1; }
[ -d "$exe_dir" ] || { echo "executable directory $exe_dir is not a directory" >&2; exit 1; }

for kind in material rule tool; do
  from="$src/library/$kind"
  if [ ! -d "$from" ]; then
    echo "missing starter library directory: $from" >&2
    exit 1
  fi
  find "$from" -type f -print0 | while IFS= read -r -d '' file; do
    rel=${file#"$from"/}
    to="$exe_dir/library/$kind/$rel"
    if [ -e "$to" ] || [ -L "$to" ]; then
      continue
    fi
    mkdir -p "$(dirname "$to")"
    cat -- "$file" > "$to"
  done
done
