#!/usr/bin/env bash
# Tests install-starter-library.sh: all three starter categories, repeat runs and preservation
# of the user's existing files in a temporary directory.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
install="$here/install-starter-library.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

src="$tmp/src"
exe="$tmp/bin"
mkdir -p "$src/library/material" "$src/library/rule" "$src/library/tool" "$src/library/drawing/ESKD" "$exe/library/material"
printf 'stock material\n' > "$src/library/material/Сталь 08пс.json"
printf 'stock rule\n' > "$src/library/rule/Лист 2 мм.json"
printf 'stock tool\n' > "$src/library/tool/Ролик R6.json"
printf 'stock drawing\n' > "$src/library/drawing/ESKD/standard.json"

# User data already beside the executable must survive and not be overwritten.
printf 'my material\n' > "$exe/library/material/Сталь 08пс.json"
printf 'my extra\n' > "$exe/library/material/user.json"

bash "$install" "$src" "$exe"

[ "$(cat "$exe/library/material/Сталь 08пс.json")" = "my material" ]
[ "$(cat "$exe/library/material/user.json")" = "my extra" ]
[ "$(cat "$exe/library/rule/Лист 2 мм.json")" = "stock rule" ]
[ "$(cat "$exe/library/tool/Ролик R6.json")" = "stock tool" ]
[ ! -e "$exe/library/drawing" ]

# A second run copies newly missing files and keeps the user's files as they are.
printf 'new material\n' > "$src/library/material/new.json"
printf 'changed source\n' > "$src/library/rule/Лист 2 мм.json"
bash "$install" "$src" "$exe"

[ "$(cat "$exe/library/material/Сталь 08пс.json")" = "my material" ]
[ "$(cat "$exe/library/material/user.json")" = "my extra" ]
[ "$(cat "$exe/library/material/new.json")" = "new material" ]
[ "$(cat "$exe/library/rule/Лист 2 мм.json")" = "stock rule" ]
[ "$(cat "$exe/library/tool/Ролик R6.json")" = "stock tool" ]

# Removing a file from the source does not remove anything beside the executable.
rm "$src/library/tool/Ролик R6.json"
bash "$install" "$src" "$exe"
[ "$(cat "$exe/library/tool/Ролик R6.json")" = "stock tool" ]

echo "PASS install-starter-library"
