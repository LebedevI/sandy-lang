#!/bin/bash
# Процедура проверки на физическом Sandy Bridge (этап 40).
# Сначала убеждается, что CPU действительно соответствует целевому профилю
# (x86-64-v2 + AVX 1.0 + SSE4.2 + AES-NI + PCLMULQDQ + POPCNT, без AVX2/FMA/
# BMI/AVX-512), затем запускает обязательные проверки scripts/ci.sh —
# cargo test исполняет настоящие ELF на этом CPU и ловит SIGILL.
#
# Использование:
#   scripts/check-sandybridge.sh            проверка CPU + scripts/ci.sh
#   scripts/check-sandybridge.sh --cpu-only только проверка профиля CPU
# Переменная SANDY_CPUINFO переопределяет путь к cpuinfo (для тестов).
set -euo pipefail
cd "$(dirname "$0")/.."

cpu_file="${SANDY_CPUINFO:-/proc/cpuinfo}"
if [ ! -r "$cpu_file" ]; then
  echo "check-sandybridge: не читается $cpu_file" >&2
  exit 2
fi

model=$(awk -F: '/^model name/ {gsub(/^[ \t]+/, "", $2); print $2; exit}' "$cpu_file")
flags=$(awk -F: '/^flags/ {print $2; exit}' "$cpu_file")

required=(sse4_1 sse4_2 ssse3 avx aes pclmulqdq popcnt)
forbidden=(avx2 fma bmi1 bmi2 avx512f vaes)

missing=()
for f in "${required[@]}"; do
  if ! printf ' %s ' "$flags" | grep -qw "$f"; then
    missing+=("$f")
  fi
done

present=()
for f in "${forbidden[@]}"; do
  if printf ' %s ' "$flags" | grep -qw "$f"; then
    present+=("$f")
  fi
done

if [ "${#missing[@]}" -ne 0 ] || [ "${#present[@]}" -ne 0 ]; then
  echo "check-sandybridge: CPU '${model:-неизвестен}' не соответствует профилю Sandy Bridge" >&2
  if [ "${#missing[@]}" -ne 0 ]; then
    echo "  нет обязательных флагов: ${missing[*]}" >&2
  fi
  if [ "${#present[@]}" -ne 0 ]; then
    echo "  есть флаги не-Sandy-Bridge CPU: ${present[*]}" >&2
  fi
  echo "  проверка на этом CPU не доказывает отсутствие SIGILL на Sandy Bridge" >&2
  exit 1
fi

echo "check-sandybridge: CPU '${model}' — профиль Sandy Bridge подтверждён"
if [ "${1:-}" = "--cpu-only" ]; then
  exit 0
fi

exec "$(dirname "$0")/ci.sh" "$@"
