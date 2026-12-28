#!/usr/bin/env python3
"""Одна команда воспроизведения сравнительного стенда vs_c.

Core (по умолчанию): gen_inputs.py -> build.sh (7 × 6) -> run_bench.py
(results.json + REPORT.md) -> check.py (регрессионный гейт по baseline.json,
если perf доступен). Расширенный набор (`--suite extended`): те же шаги для
x1–x9 × 5, отдельные extended_results.json/extended_REPORT.md, дополнительные
события perf (branch-misses, cache-misses, page-faults) собираются по
умолчанию; регрессионный гейт по extended baseline запускается только при
существующем файле (`--baseline PATH`, иначе явный пропуск до замера). Код
возврата 0 только если все шаги, сверка вывода и гейт прошли.

    python3 bench/vs_c/run_all.py
    python3 bench/vs_c/run_all.py --repeat 5 --core 2
    python3 bench/vs_c/run_all.py --no-perf          # без perf stat
    python3 bench/vs_c/run_all.py --suite extended --baseline /tmp/ext.json
    python3 bench/vs_c/run_all.py --suite extended --extra-perf-events branch-misses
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
    p.add_argument(
        "--suite",
        choices=["core", "extended"],
        default="core",
        help="набор: core (b1–b7) или extended (x1–x9); по умолчанию core",
    )
    p.add_argument(
        "--baseline",
        default="",
        help=(
            "путь к extended baseline (только --suite extended; без него "
            "проверяется extended_baseline.json, отсутствие — явный пропуск гейта)"
        ),
    )
    p.add_argument(
        "--extra-perf-events",
        default=None,
        help="необязательные события perf для run_bench (по умолчанию по набору)",
    )
    return p.parse_args(argv)


def run_step(name: str, cmd: list[str]) -> None:
    print(f"\n=== {name}: {' '.join(cmd)} ===", flush=True)
    proc = subprocess.run(cmd, cwd=HERE)
    if proc.returncode != 0:
        code = proc.returncode if proc.returncode > 0 else 1
        sys.stderr.write(
            f"run_all: шаг «{name}» завершился с кодом {proc.returncode}\n"
        )
        sys.exit(code)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    started = time.monotonic()
    extended = args.suite == "extended"
    out_name = "extended_results.json" if extended else "results.json"
    report_name = "extended_REPORT.md" if extended else "REPORT.md"

    gate_baseline: pathlib.Path | None = None
    gate_skip_reason: str | None = None
    if extended:
        if args.baseline:
            gate_baseline = pathlib.Path(args.baseline).expanduser().resolve()
        else:
            gate_baseline = HERE / "extended_baseline.json"
        if not gate_baseline.exists():
            gate_skip_reason = f"baseline не найден: {gate_baseline}"
            print(
                f"run_all: расширенный гейт пропускается до замера ({gate_skip_reason}); "
                "основной замер и отчёт будут выполнены",
                flush=True,
            )

    run_step("входные данные", [PY, "gen_inputs.py", "--suite", args.suite])

    build_cmd = ["./build.sh", "--suite", args.suite]
    if args.sandyc:
        build_cmd += ["--sandyc", args.sandyc]
    run_step("сборка", build_cmd)

    bench_cmd = [
        PY,
        "run_bench.py",
        "--suite",
        args.suite,
        "--repeat",
        str(args.repeat),
        "--compile-repeat",
        str(args.compile_repeat),
        "--core",
        str(args.core),
        "--out",
        out_name,
        "--report",
        report_name,
    ]
    if args.sandyc:
        bench_cmd += ["--sandyc", args.sandyc]
    if args.no_perf:
        bench_cmd.append("--no-perf")
    if args.extra_perf_events is not None:
        bench_cmd += ["--extra-perf-events", args.extra_perf_events]
    run_step("замер", bench_cmd)

    results = json.loads((HERE / out_name).read_text(encoding="utf-8"))
    perf_ok = bool(results.get("meta", {}).get("perf_available"))
    if extended:
        if gate_skip_reason is not None:
            print(
                f"\nrun_all: расширенный регрессионный гейт пропущен ({gate_skip_reason}); "
                "измерения и отчёт готовы, гейт можно запустить с --baseline PATH"
            )
        elif not perf_ok:
            print(
                "\nrun_all: расширенный регрессионный гейт пропущен "
                "(perf недоступен — обязательные instructions/cycles не собраны)"
            )
        else:
            assert gate_baseline is not None
            run_step(
                "регрессионный гейт",
                [
                    PY,
                    "check.py",
                    "--suite",
                    "extended",
                    "--baseline",
                    str(gate_baseline),
                    "--core",
                    str(args.core),
                ],
            )
    elif perf_ok:
        run_step("регрессионный гейт", [PY, "check.py", "--core", str(args.core)])
    else:
        print("\nrun_all: perf недоступен — регрессионный гейт check.py пропущен "
              "(метрики instructions/cycles не собраны)")

    elapsed = time.monotonic() - started
    print(f"\nrun_all: готово за {elapsed:.1f} с; отчёт: {HERE / report_name}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
