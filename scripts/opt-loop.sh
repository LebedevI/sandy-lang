#!/bin/bash
# Измерительный контур LLM-цикла оптимизации (этап 57).
# Обёртка над scripts/opt_loop.py: гейты --verify и sldiff, замер медиан
# под taskset, порог улучшения и JSON-результат (схема 1,
# kind "optimization_loop"). Документация — docs/optimization-loop.md.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
exec python3 "$ROOT/scripts/opt_loop.py" "$@"
