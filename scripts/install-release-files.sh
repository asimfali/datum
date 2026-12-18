#!/usr/bin/env bash
# Install the files that sit beside the executable: the starter library, lessons, fonts,
# READMEs, tester notes and licenses. Existing files are preserved and missing ones copied,
# so repeated installs neither overwrite user files nor nest directories.
# Usage: install-release-files.sh <source-root> <exe-dir>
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

here=$(cd "$(dirname "$0")" && pwd)
bash "$here/install-starter-library.sh" "$src" "$exe_dir"

copy_file() {
  local from=$1
  local to=$2
  if [ -e "$to" ] || [ -L "$to" ]; then
    return 0
  fi
  mkdir -p "$(dirname "$to")"
  cat -- "$from" > "$to"
}

copy_tree() {
  local kind=$1
  local from="$src/$kind" dest=${2:-$1}
  [ -d "$from" ] || { echo "missing $kind directory: $from" >&2; exit 1; }
  find "$from" -type f -print0 | while IFS= read -r -d '' file; do
    rel=${file#"$from"/}
    copy_file "$file" "$exe_dir/$dest/$rel"
  done
}

copy_tree examples
copy_tree tests/models models
copy_tree lessons
copy_tree fonts
for file in README.md README.ru.md TESTERS.md LICENSE-MIT LICENSE-APACHE; do
  [ -f "$src/$file" ] || { echo "missing release file: $src/$file" >&2; exit 1; }
  copy_file "$src/$file" "$exe_dir/$file"
done
