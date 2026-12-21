#!/bin/bash
# Сборка бенчмарков vs_c (7 программ × 6 вариантов gcc/SandyLang).
# Точка входа сохранена с этапа 30; логика — в build.py/spec.py (этап 41).
set -euo pipefail
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
exec python3 "$(dirname "$0")/build.py" "$@"
