#!/bin/bash
# Обязательные проверки SandyLang (этапы 40–45): локально и в GitHub Actions.
# Шаги:
#   1) версии инструментов; 2) cargo fmt --check; 3) cargo build --release;
#   4) cargo test; 5) сверка STATUS.md с фактами сборки (scripts/status.py
#   --check); 6) сборка всех projects/*/*.sl и examples/*.sl в двух
#   режимах (default, --bounds-check) во временный каталог; 7) проверка
#   структуры ELF и ISA Sandy Bridge (scripts/check-elf.py);
#   8) детерминизм .asm и ELF (scripts/check-determinism.sh);
#   9) ограниченный differential-прогон sldiff L1–L6 с сохранением repro в
#   target/ci-repro; 10) быстрый смоук верификации `--llm --verify` на
#   эталоне (схема 1, status=verified, без временных каталогов); 11) смоук
#   отчёта об оптимизациях `--llm --opt-report` (схема 1,
#   kind=optimization_report, без артефактов). Расширенный
#   прогон — отдельно: scripts/diff-fuzz.sh.
set -euo pipefail
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
cd "$(dirname "$0")/.."
ROOT="$PWD"
WORK="$ROOT/target/ci-work"
REPRO="$ROOT/target/ci-repro"
SANDYC="$ROOT/target/release/sandyc"

say() {
  printf '\n=== %s ===\n' "$*"
}

say "Версии инструментов"
rustc --version
cargo --version
nasm -v
ld --version | head -1
python3 --version

rm -rf "$WORK" "$REPRO"
mkdir -p "$WORK/src" "$WORK/default" "$WORK/bounds-check"

say "cargo fmt --check"
cargo fmt --check

say "cargo build --release"
cargo build --release

say "cargo test"
test_log="$WORK/cargo-test.log"
if ! cargo test 2>&1 | tee "$test_log"; then
  echo "ci: cargo test завершился с ошибкой" >&2
  exit 1
fi
awk '
  /^test result/ { p += $4; f += $6; n++ }
  END {
    printf "cargo test: %d passed, %d failed, %d suites\n", p, f, n
    if (f + 0 > 0) exit 1
  }
' "$test_log"

say "Сверка STATUS.md с фактами сборки (scripts/status.py --check)"
SANDYC="$SANDYC" python3 scripts/status.py --check

say "Сборка projects/*/*.sl и examples/*.sl (default + --bounds-check)"
bins=()
count=0
for src in projects/*/*.sl examples/*.sl; do
  proj=$(basename "$(dirname "$src")")
  stem=$(basename "$src" .sl)
  local_src="$WORK/src/${proj}_${stem}.sl"
  cp "$src" "$local_src"
  for mode in default bounds-check; do
    flags=()
    if [ "$mode" = "bounds-check" ]; then
      flags+=(--bounds-check)
    fi
    out="$WORK/$mode/${proj}_${stem}"
    if ! "$SANDYC" "${flags[@]}" "$local_src" -o "$out" >/dev/null; then
      echo "ci: не собрался $src ($mode)" >&2
      exit 1
    fi
    bins+=("$out")
    count=$((count + 1))
  done
done
echo "собрано бинарников: $count"

say "Проверка ELF и ISA Sandy Bridge"
python3 scripts/check-elf.py "${bins[@]}"

say "Детерминизм генерации (.asm и ELF)"
SANDYC="$SANDYC" SANDY_CI_WORK="$WORK" scripts/check-determinism.sh

say "Ограниченный differential-прогон (sldiff, L1–L6)"
for level in 1 2 3 4 5 6; do
  if ! timeout 120 "$ROOT/target/release/sldiff" \
    --sandyc "$SANDYC" \
    --level "$level" --count 4 --seed "${SANDY_CI_SEED:-9000}" \
    --repro-dir "$REPRO"; then
    rc=$?
    echo "ci: sldiff L$level провалился (код $rc); repro: $REPRO" >&2
    exit "$rc"
  fi
done

say "Верификация эталона (--llm --verify)"
VERIFY_TMP="$WORK/verify-tmp"
rm -rf "$VERIFY_TMP"
mkdir -p "$VERIFY_TMP"
verify_out="$WORK/verify.json"
if ! TMPDIR="$VERIFY_TMP" "$SANDYC" examples/exit42.sl --llm --verify --allow-exec \
  >"$verify_out" 2>"$WORK/verify.err"; then
  echo "ci: --llm --verify завершился с ошибкой" >&2
  cat "$WORK/verify.err" >&2 || true
  exit 1
fi
if [ -s "$WORK/verify.err" ]; then
  echo "ci: --llm --verify написал в stderr" >&2
  exit 1
fi
if [ "$(wc -l < "$verify_out")" -ne 1 ]; then
  echo "ci: --llm --verify должен печатать ровно один JSON-объект одной строкой" >&2
  exit 1
fi
python3 - "$verify_out" <<'PY'
import json
import sys

with open(sys.argv[1], "rb") as fh:
    raw = fh.read()
assert raw.endswith(b"\n") and raw.count(b"\n") == 1, "ожидался один перевод строки"
obj = json.loads(raw)
assert obj["schema_version"] == 1, obj.get("schema_version")
assert obj["kind"] == "verification", obj.get("kind")
assert obj["status"] == "verified", obj.get("status")
assert obj["reason"] is None, obj.get("reason")
assert obj["comparison"]["full_equivalence"] is False
PY
if [ -n "$(ls -A "$VERIFY_TMP")" ]; then
  echo "ci: после --llm --verify остались временные каталоги: $(ls -A "$VERIFY_TMP")" >&2
  exit 1
fi
echo "верификация эталона: verified, схема 1"

say "Отчёт об оптимизациях (--llm --opt-report)"
OPT_SRC="$WORK/opt-src"
rm -rf "$OPT_SRC"
mkdir -p "$OPT_SRC"
cp examples/03_vec8f.sl "$OPT_SRC/03_vec8f.sl"
opt_out="$WORK/opt-report.json"
if ! "$SANDYC" "$OPT_SRC/03_vec8f.sl" --llm --opt-report >"$opt_out" 2>"$WORK/opt-report.err"; then
  echo "ci: --llm --opt-report завершился с ошибкой" >&2
  cat "$WORK/opt-report.err" >&2 || true
  exit 1
fi
if [ -s "$WORK/opt-report.err" ]; then
  echo "ci: --llm --opt-report написал в stderr" >&2
  exit 1
fi
python3 - "$opt_out" <<'PY'
import json
import sys

raw = open(sys.argv[1], "rb").read()
assert raw.endswith(b"\n") and raw.count(b"\n") == 1, "ожидался один JSON-объект"
obj = json.loads(raw)
assert obj["schema_version"] == 1, obj.get("schema_version")
assert obj["kind"] == "optimization_report", obj.get("kind")
assert obj["status"] == "ok", obj.get("status")
assert obj["options"] == {"inline": True, "vectorize": True, "vec_reduce": False}
assert obj["summary"]["total"] == len(obj["optimizations"])
for note in obj["optimizations"]:
    assert note["optimization"] == "auto_vectorization"
    assert note["estimated_speedup"] is None
    assert note["target"] == "sandybridge"
PY
if [ "$(ls -A "$OPT_SRC")" != "03_vec8f.sl" ]; then
  echo "ci: --llm --opt-report создал артефакты: $(ls -A "$OPT_SRC")" >&2
  exit 1
fi
echo "отчёт об оптимизациях: схема 1, kind=optimization_report, без артефактов"

say "Объяснение оптимизаций (--llm --explain)"
EXPLAIN_SRC="$WORK/explain-src"
rm -rf "$EXPLAIN_SRC"
mkdir -p "$EXPLAIN_SRC"
cp examples/03_vec8f.sl "$EXPLAIN_SRC/03_vec8f.sl"
explain_out="$WORK/explain.json"
if ! "$SANDYC" "$EXPLAIN_SRC/03_vec8f.sl" --llm --explain >"$explain_out" 2>"$WORK/explain.err"; then
  echo "ci: --llm --explain завершился с ошибкой" >&2
  cat "$WORK/explain.err" >&2 || true
  exit 1
fi
if [ -s "$WORK/explain.err" ]; then
  echo "ci: --llm --explain написал в stderr" >&2
  exit 1
fi
python3 - "$explain_out" <<'PY'
import json
import sys

raw = open(sys.argv[1], "rb").read()
assert raw.endswith(b"\n") and raw.count(b"\n") == 1, "ожидался один JSON-объект"
obj = json.loads(raw)
assert obj["schema_version"] == 1, obj.get("schema_version")
assert obj["kind"] == "explain", obj.get("kind")
assert obj["status"] == "ok", obj.get("status")
assert obj["scope"] == "file", obj.get("scope")
assert obj["options"] == {"inline": True, "vectorize": True, "vec_reduce": False}
summary = obj["summary"]
candidates = obj["candidates"]
passes = obj["passes"]
assert summary["candidates"] == len(candidates)
assert summary["applied"] + summary["rejected"] == len(candidates)
assert [p["id"] for p in passes] == [
    "inline",
    "commutative_canonicalization",
    "mul_add_fusion",
    "left_spine_coalescing",
    "select_diamond",
    "loop_invariant_hoisting",
    "latch_increment_deferral",
]
for p in passes:
    assert p["applied"] == len(p["sites"])
assert summary["passes_applied"] == sum(p["applied"] for p in passes)
for c in candidates:
    assert c["optimization"] == "auto_vectorization"
    assert c["estimated_speedup"] is None
    assert (c["status"] == "applied") == bool(c["target_forms"])
assert obj["diagnostics"] == []
PY
if [ "$(ls -A "$EXPLAIN_SRC")" != "03_vec8f.sl" ]; then
  echo "ci: --llm --explain создал артефакты: $(ls -A "$EXPLAIN_SRC")" >&2
  exit 1
fi
echo "объяснение оптимизаций: схема 1, kind=explain, scope=file, без артефактов"

say "CI OK"
