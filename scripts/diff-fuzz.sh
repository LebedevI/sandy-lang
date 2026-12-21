#!/bin/bash
# Расширенный differential-прогон этапа 39 (вне `cargo test`):
# slgen по seed-ам → sandyc × варианты → ELF vs эталонная модель.
#
# Использование:
#   scripts/diff-fuzz.sh [level] [count] [seed0]
#     level  1..6 (по умолчанию 2; L6 — векторизуемые циклы)
#     count  число seed-ов подряд (по умолчанию 100)
#     seed0  первый seed (по умолчанию 1)
# Дополнительные аргументы после трёх позиционных передаются sldiff как есть
# (например, --variants default,bounds-check).
set -euo pipefail
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
cd "$(dirname "$0")/.."
cargo build --release -q
level="${1:-2}"
count="${2:-100}"
seed0="${3:-1}"
shift $(( $# < 3 ? $# : 3 ))
exec ./target/release/sldiff \
  --sandyc ./target/release/sandyc \
  --level "$level" --count "$count" --seed "$seed0" \
  "$@"
