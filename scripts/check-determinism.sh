#!/bin/bash
# Проверка детерминизма генерации (этап 40): один исходник, два прогона
# sandyc с разными -o, в обычном режиме и с --bounds-check; сравниваются
# .asm и ELF побайтово.
#
# Использование:
#   scripts/check-determinism.sh [файл.sl ...]
# Без аргументов проверяются крупные программы projects/fastgrep и
# projects/mlp_engine (компилятор кладёт .asm рядом с исходником, поэтому
# исходники копируются во временный каталог target/ci-work).
set -euo pipefail
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
cd "$(dirname "$0")/.."

SANDYC="${SANDYC:-./target/release/sandyc}"
if [ ! -x "$SANDYC" ]; then
  cargo build --release -q
fi

if [ "$#" -gt 0 ]; then
  sources=("$@")
else
  sources=(projects/fastgrep/fastgrep.sl projects/mlp_engine/mlp_engine.sl)
fi

work="${SANDY_CI_WORK:-target/ci-work}/determinism"
rm -rf "$work"
mkdir -p "$work"

for src in "${sources[@]}"; do
  [ -f "$src" ] || { echo "check-determinism: нет файла $src" >&2; exit 2; }
  stem=$(basename "$src" .sl)
  dir="$work/$stem"
  mkdir -p "$dir"
  cp "$src" "$dir/prog.sl"
  for mode in default bounds-check; do
    flags=()
    if [ "$mode" = "bounds-check" ]; then
      flags+=(--bounds-check)
    fi
    "$SANDYC" "${flags[@]}" "$dir/prog.sl" -o "$dir/d1" >/dev/null
    cp "$dir/prog.asm" "$dir/d1.asm"
    "$SANDYC" "${flags[@]}" "$dir/prog.sl" -o "$dir/d2" >/dev/null
    if ! cmp -s "$dir/d1.asm" "$dir/prog.asm"; then
      echo "check-determinism: $src ($mode): .asm различается между прогонами" >&2
      exit 1
    fi
    if ! cmp -s "$dir/d1" "$dir/d2"; then
      echo "check-determinism: $src ($mode): ELF различается между прогонами" >&2
      exit 1
    fi
  done
  echo "check-determinism: $src — .asm и ELF совпали (default, --bounds-check)"
done
