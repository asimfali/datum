#!/usr/bin/env bash
# Tests install-release-files.sh: release assets beside the executable, repeat runs without
# nested directories, and preservation of existing user files in a temporary directory.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
install="$here/install-release-files.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

src="$tmp/src"
exe="$tmp/bin"
mkdir -p "$src/examples" "$src/tests/models"
printf example > "$src/examples/demo.json"
printf model > "$src/tests/models/plate.json"
mkdir -p "$src/library/material" "$src/library/rule" "$src/library/tool" "$src/lessons/part" "$src/fonts" "$exe"
printf 'stock material\n' > "$src/library/material/Сталь 08пс.json"
printf 'stock rule\n' > "$src/library/rule/Лист 2 мм.json"
printf 'stock tool\n' > "$src/library/tool/Ролик R6.json"
printf 'stock lesson\n' > "$src/lessons/01.json"
printf 'nested lesson\n' > "$src/lessons/part/02.json"
printf 'stock font\n' > "$src/fonts/GOST.ttf"
printf 'extra font\n' > "$src/fonts/Extra.ttf"
for file in README.md README.ru.md TESTERS.md LICENSE-MIT LICENSE-APACHE; do
  printf 'stock %s\n' "$file" > "$src/$file"
done

# Existing files beside the executable belong to the user and must survive.
mkdir -p "$exe/library/material" "$exe/lessons" "$exe/fonts"
printf 'my material\n' > "$exe/library/material/Сталь 08пс.json"
printf 'my extra\n' > "$exe/library/material/user.json"
printf 'my lesson\n' > "$exe/lessons/01.json"
printf 'my font\n' > "$exe/fonts/GOST.ttf"
printf 'my readme\n' > "$exe/README.md"
printf 'my notes\n' > "$exe/notes.txt"

bash "$install" "$src" "$exe"

[ "$(cat "$exe/library/material/Сталь 08пс.json")" = "my material" ]
[ "$(cat "$exe/library/material/user.json")" = "my extra" ]
[ "$(cat "$exe/library/rule/Лист 2 мм.json")" = "stock rule" ]
[ "$(cat "$exe/library/tool/Ролик R6.json")" = "stock tool" ]
[ "$(cat "$exe/lessons/01.json")" = "my lesson" ]
[ "$(cat "$exe/lessons/part/02.json")" = "nested lesson" ]
[ "$(cat "$exe/fonts/GOST.ttf")" = "my font" ]
[ "$(cat "$exe/fonts/Extra.ttf")" = "extra font" ]
[ "$(cat "$exe/README.md")" = "my readme" ]
[ "$(cat "$exe/README.ru.md")" = "stock README.ru.md" ]
[ "$(cat "$exe/TESTERS.md")" = "stock TESTERS.md" ]
[ "$(cat "$exe/LICENSE-MIT")" = "stock LICENSE-MIT" ]
[ "$(cat "$exe/LICENSE-APACHE")" = "stock LICENSE-APACHE" ]
[ "$(cat "$exe/notes.txt")" = "my notes" ]
[ ! -e "$exe/lessons/lessons" ]
[ ! -e "$exe/fonts/fonts" ]

# A second run copies newly missing files, keeps user files as they are and does not nest.
printf 'new material\n' > "$src/library/material/new.json"
printf 'new lesson\n' > "$src/lessons/new.json"
printf 'new font\n' > "$src/fonts/New.ttf"
printf 'changed source\n' > "$src/lessons/01.json"
printf 'changed source font\n' > "$src/fonts/GOST.ttf"
printf 'changed source readme\n' > "$src/README.md"
bash "$install" "$src" "$exe"

[ "$(cat "$exe/library/material/Сталь 08пс.json")" = "my material" ]
[ "$(cat "$exe/library/material/user.json")" = "my extra" ]
[ "$(cat "$exe/library/material/new.json")" = "new material" ]
[ "$(cat "$exe/lessons/01.json")" = "my lesson" ]
[ "$(cat "$exe/lessons/new.json")" = "new lesson" ]
[ "$(cat "$exe/fonts/GOST.ttf")" = "my font" ]
[ "$(cat "$exe/fonts/New.ttf")" = "new font" ]
[ "$(cat "$exe/README.md")" = "my readme" ]
[ "$(cat "$exe/notes.txt")" = "my notes" ]
[ ! -e "$exe/lessons/lessons" ]
[ ! -e "$exe/fonts/fonts" ]
[ ! -e "$exe/library/library" ]

cmp "$src/examples/demo.json" "$exe/examples/demo.json"
cmp "$src/tests/models/plate.json" "$exe/models/plate.json"
[ ! -e "$exe/models/models" ]
echo "PASS install-release-files"
