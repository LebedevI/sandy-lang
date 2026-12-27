#!/bin/bash
# Эталонный внешний драйвер итераций цикла оптимизации (этап 63, E63-03).
# Обёртка над scripts/opt_driver.py: источники кандидатов (список,
# --candidate-dir, --generator), бюджеты, sha256-дедупликация, единый набор
# входов судьи, недоверчивая проверка отчёта opt-loop, report.json и
# journal.jsonl. Документация — docs/optimization-loop.md, SPEC.md §13.8.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
exec python3 "$ROOT/scripts/opt_driver.py" "$@"
