#!/usr/bin/env python3
"""Одна команда воспроизведения сравнительного стенда vs_c (этап 41).

Шаги: gen_inputs.py -> build.sh (все 7 × 6) -> run_bench.py (results.json +
REPORT.md) -> check.py (регрессионный гейт по baseline.json, если perf
доступен). Код возврата 0 только если все шаги и проверка вывода прошли.

    python3 bench/vs_c/run_all.py
    python3 bench/vs_c/run_all.py --repeat 5 --core 2
    python3 bench/vs_c/run_all.py --no-perf          # без perf stat
"""
from __future__ import annotations

import argparse
import json
import pathlib
import subprocess
import sys
import time

HERE = pathlib.Path(__file__).resolve().parent
PY = sys.executable or "python3"


def parse_args(argv: list[str]) -> argparse.Namespace:
    p = argparse.ArgumentParser(description="Полный прогон стенда bench/vs_c")
    p.add_argument("--repeat", type=int, default=7, help="повторов исполнения (по умолчанию 7)")
    p.add_argument(
        "--compile-repeat",
        type=int,
        default=5,
        help="повторов компиляции (по умолчанию 5)",
    )
    p.add_argument("--core", default="2", help="ядро taskset (по умолчанию 2)")
    p.add_argument("--sandyc", default="", help="путь к sandyc (по умолчанию target/release)")
    p.add_argument("--no-perf", action="store_true", help="отключить perf stat")
    return p.parse_args(argv)


def run_step(name: str, cmd: list[str]) -> None:
    print(f"\n=== {name}: {' '.join(cmd)} ===", flush=True)
    proc = subprocess.run(cmd, cwd=HERE)
    if proc.returncode != 0:
        sys.exit(f"run_all: шаг «{name}» завершился с кодом {proc.returncode}")


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    started = time.monotonic()

    run_step("входные данные", [PY, "gen_inputs.py"])

    build_cmd = ["./build.sh"] if not args.sandyc else ["./build.sh", "--sandyc", args.sandyc]
    run_step("сборка", build_cmd)

    bench_cmd = [
        PY,
        "run_bench.py",
        "--repeat",
        str(args.repeat),
        "--compile-repeat",
        str(args.compile_repeat),
        "--core",
        str(args.core),
        "--out",
        "results.json",
        "--report",
        "REPORT.md",
    ]
    if args.sandyc:
        bench_cmd += ["--sandyc", args.sandyc]
    if args.no_perf:
        bench_cmd.append("--no-perf")
    run_step("замер", bench_cmd)

    results = json.loads((HERE / "results.json").read_text(encoding="utf-8"))
    perf_ok = bool(results.get("meta", {}).get("perf_available"))
    if perf_ok:
        run_step("регрессионный гейт", [PY, "check.py", "--core", str(args.core)])
    else:
        print("\nrun_all: perf недоступен — регрессионный гейт check.py пропущен "
              "(метрики instructions/cycles не собраны)")

    elapsed = time.monotonic() - started
    print(f"\nrun_all: готово за {elapsed:.1f} с; отчёт: {HERE / 'REPORT.md'}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
