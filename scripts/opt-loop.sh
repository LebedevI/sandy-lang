#!/bin/bash
# Измерительный контур LLM-цикла оптимизации (схема 2, этап 63).
# Обёртка над scripts/opt_loop.py: компиляция ELF, парный гейт slcmp
# (при заданном baseline), опциональный --compiler-sldiff, честный замер
# instructions/wall с шумовым контролем, порог и JSON-результат (схема 2,
# kind "optimization_loop"). Документация — docs/optimization-loop.md,
# SPEC.md §13.8.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
exec python3 "$ROOT/scripts/opt_loop.py" "$@"
