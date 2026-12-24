#!/usr/bin/env python3
"""Измерительный контур LLM-цикла оптимизации (этап 57).

Скрипт ничего не генерирует и не вызывает LLM: он проверяет кандидата
гейтами и измеряет его, чтобы внешний агент мог принимать только
подтверждённые улучшения.

Порядок (см. docs/optimization-loop.md):
  1. verify   — `sandyc <candidate.sl> --llm --verify --allow-exec`:
                принимается только status == "verified" (код 0);
  2. sldiff   — `sldiff --sandyc <sandyc> --level L --count N --seed S`
                по уровням (по умолчанию L1–L6, count 4, seed 9000);
                любой fail>0 или код != 0 — провал гейта;
  3. компиляция ELF кандидата (и baseline, если задан);
  4. замер    — `taskset -c <cpu>` (по умолчанию 2), N повторов (7),
                медиана наносекунд; вывод и код возврата кандидата и
                baseline должны совпадать (гейт outputs);
  5. порог    — improvement = (baseline_median - candidate_median) /
                baseline_median >= threshold (по умолчанию 0.02) → accepted,
                иначе rejected; без baseline — status "measured".

Коды выхода: 0 — accepted/measured; 1 — rejected (below_threshold);
2 — ошибка использования/IO; 3 — gate_failed.
Результат — JSON по --out (по умолчанию opt-loop-report.json).
"""

from __future__ import annotations

import argparse
import json
import re
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

EXIT_OK = 0
EXIT_REJECTED = 1
EXIT_USAGE = 2
EXIT_GATE = 3

SCHEMA_VERSION = 1
KIND = "optimization_loop"


def parse_levels(text: str) -> list[int]:
    levels: list[int] = []
    for part in text.split(","):
        part = part.strip()
        if not part:
            continue
        if "-" in part:
            lo, hi = part.split("-", 1)
            lo_i, hi_i = int(lo), int(hi)
            if not (1 <= lo_i <= hi_i <= 6):
                raise ValueError(f"уровни вне 1..6: {part}")
            levels.extend(range(lo_i, hi_i + 1))
        else:
            value = int(part)
            if not 1 <= value <= 6:
                raise ValueError(f"уровень вне 1..6: {part}")
            levels.append(value)
    if not levels:
        raise ValueError("пустой список уровней")
    return sorted(set(levels))


def run_verify(sandyc: str, candidate: str, cwd: str) -> tuple[bool, str, int]:
    """Первый гейт: `--llm --verify --allow-exec` должен дать verified."""
    proc = subprocess.run(
        [sandyc, candidate, "--llm", "--verify", "--allow-exec"],
        cwd=cwd,
        capture_output=True,
        text=True,
        timeout=300,
    )
    status = "unparseable"
    try:
        payload = json.loads(proc.stdout)
        if isinstance(payload, dict) and isinstance(payload.get("status"), str):
            status = payload["status"]
    except json.JSONDecodeError:
        pass
    ok = proc.returncode == 0 and status == "verified"
    return ok, status, proc.returncode


def run_sldiff(
    sldiff: str,
    sandyc: str,
    level: int,
    count: int,
    seed: int,
    repro_dir: str,
) -> dict:
    """Второй гейт: один уровень `sldiff`; ok = код 0 и fail == 0."""
    proc = subprocess.run(
        [
            sldiff,
            "--sandyc",
            sandyc,
            "--level",
            str(level),
            "--count",
            str(count),
            "--seed",
            str(seed),
            "--repro-dir",
            repro_dir,
        ],
        capture_output=True,
        text=True,
        timeout=600,
    )
    match = re.search(r"ok=(\d+)\s+fail=(\d+)", proc.stdout + proc.stderr)
    ok_count = int(match.group(1)) if match else 0
    fail_count = int(match.group(2)) if match else max(count, 1)
    ok = proc.returncode == 0 and match is not None and fail_count == 0
    return {
        "level": level,
        "ok": ok_count,
        "fail": fail_count,
        "exit_code": proc.returncode,
        "ok_gate": ok,
    }


def compile_binary(sandyc: str, source: str, out_path: str, cwd: str) -> tuple[bool, str]:
    proc = subprocess.run(
        [sandyc, source, "-o", out_path],
        cwd=cwd,
        capture_output=True,
        text=True,
        timeout=300,
    )
    detail = (proc.stdout + proc.stderr).strip()[:500]
    return proc.returncode == 0, detail


def measure(
    binary: str, runs: int, cpu: str, prog_args: list[str]
) -> dict:
    """N повторов под `taskset -c <cpu>`; медиана наносекунд и наблюдения."""
    samples_ns: list[int] = []
    outputs: list[tuple[int, bytes, bytes]] = []
    for _ in range(runs):
        cmd = ["taskset", "-c", cpu, binary, *prog_args]
        started = time.monotonic_ns()
        proc = subprocess.run(cmd, capture_output=True, timeout=600)
        elapsed = time.monotonic_ns() - started
        samples_ns.append(elapsed)
        outputs.append((proc.returncode, proc.stdout, proc.stderr))
    median_ns = int(statistics.median(samples_ns))
    exit_code = outputs[0][0]
    benign = all(item == outputs[0] for item in outputs)
    return {
        "runs_ns": samples_ns,
        "median_ns": median_ns,
        "exit_code": exit_code,
        "stable_output": benign,
        "output": outputs[0],
    }


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        prog="opt-loop.sh",
        description="Измерительный контур LLM-цикла оптимизации (гейты + замер медиан).",
        add_help=True,
    )
    parser.add_argument("candidate", help="исходник кандидата (.sl)")
    parser.add_argument("baseline", nargs="?", default=None, help="исходник baseline (.sl)")
    parser.add_argument("--out", default="opt-loop-report.json", help="куда записать JSON-отчёт")
    parser.add_argument("--runs", type=int, default=7, help="число повторов замера (нечётное, >= 1)")
    parser.add_argument("--cpu", default="2", help="ядро/список ядер для taskset -c (по умолчанию 2)")
    parser.add_argument("--threshold", type=float, default=0.02, help="порог улучшения (доля, по умолчанию 0.02)")
    parser.add_argument("--levels", default="1-6", help="уровни sldiff: 1-6, 1,3,5 или 1 (по умолчанию 1-6)")
    parser.add_argument("--sldiff-count", type=int, default=4, help="seed-ов на уровень sldiff (по умолчанию 4)")
    parser.add_argument("--sldiff-seed", type=int, default=9000, help="первый seed sldiff (по умолчанию 9000)")
    parser.add_argument("--sandyc", default=None, help="путь к sandyc (по умолчанию $SANDYC или target/release/sandyc)")
    parser.add_argument("--sldiff", default=None, help="путь к sldiff (по умолчанию target/release/sldiff)")
    parser.add_argument("prog_args", nargs=argparse.REMAINDER, help="аргументы программы после --")
    args = parser.parse_args(argv)

    prog_args = list(args.prog_args)
    if prog_args and prog_args[0] == "--":
        prog_args = prog_args[1:]

    if args.runs < 1:
        print("opt-loop: --runs должно быть >= 1", file=sys.stderr)
        return EXIT_USAGE
    if not 0.0 <= args.threshold <= 1.0:
        print("opt-loop: --threshold должно быть в 0..1", file=sys.stderr)
        return EXIT_USAGE
    try:
        levels = parse_levels(args.levels)
    except ValueError as error:
        print(f"opt-loop: --levels: {error}", file=sys.stderr)
        return EXIT_USAGE

    candidate = args.candidate
    baseline = args.baseline
    if not Path(candidate).is_file():
        print(f"opt-loop: нет файла кандидата: {candidate}", file=sys.stderr)
        return EXIT_USAGE
    if baseline is not None and not Path(baseline).is_file():
        print(f"opt-loop: нет файла baseline: {baseline}", file=sys.stderr)
        return EXIT_USAGE

    sandyc = args.sandyc or str(ROOT / "target" / "release" / "sandyc")
    sldiff = args.sldiff or str(ROOT / "target" / "release" / "sldiff")
    cache_dir = str(ROOT)

    report: dict = {
        "schema_version": SCHEMA_VERSION,
        "kind": KIND,
        "status": "gate_failed",
        "reason": "",
        "exit_code": EXIT_GATE,
        "candidate": candidate,
        "baseline": baseline,
        "threshold": args.threshold,
        "gates": {
            "verify": {"ok": False, "status": "not_run", "exit_code": None},
            "sldiff": {"ok": False, "count": args.sldiff_count, "seed": args.sldiff_seed, "levels": []},
            "outputs": {"ok": None},
        },
        "measurements": None,
    }

    def finish(status: str, reason: str, code: int) -> int:
        report["status"] = status
        report["reason"] = reason
        report["exit_code"] = code
        out_path = Path(args.out)
        out_path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
        print(f"opt-loop: status={status} reason={reason} report={out_path}")
        return code

    # Гейт 1: верификация кандидата.
    verify_ok, verify_status, verify_code = run_verify(sandyc, candidate, cache_dir)
    report["gates"]["verify"] = {
        "ok": verify_ok,
        "status": verify_status,
        "exit_code": verify_code,
    }
    if not verify_ok:
        return finish("gate_failed", "verify_failed", EXIT_GATE)

    # Гейт 2: дифференциальный стенд компилятора на выбранных уровнях.
    with tempfile.TemporaryDirectory(prefix="opt-loop-") as work:
        level_rows = []
        sldiff_ok = True
        for level in levels:
            row = run_sldiff(
                sldiff,
                sandyc,
                level,
                args.sldiff_count,
                args.sldiff_seed,
                str(Path(work) / "repro"),
            )
            sldiff_ok = sldiff_ok and row["ok_gate"]
            row.pop("ok_gate")
            level_rows.append(row)
        report["gates"]["sldiff"]["levels"] = level_rows
        report["gates"]["sldiff"]["ok"] = sldiff_ok
        if not sldiff_ok:
            return finish("gate_failed", "sldiff_failed", EXIT_GATE)

        # Гейт 3: компиляция ELF кандидата и baseline.
        candidate_bin = str(Path(work) / "candidate.bin")
        compiled, detail = compile_binary(sandyc, candidate, candidate_bin, cache_dir)
        if not compiled:
            report["gates"]["compile"] = {"candidate": False, "detail": detail}
            return finish("gate_failed", "compile_failed", EXIT_GATE)
        baseline_bin = None
        if baseline is not None:
            baseline_bin = str(Path(work) / "baseline.bin")
            compiled_base, detail_base = compile_binary(
                sandyc, baseline, baseline_bin, cache_dir
            )
            if not compiled_base:
                report["gates"]["compile"] = {
                    "candidate": True,
                    "baseline": False,
                    "detail": detail_base,
                }
                return finish("gate_failed", "baseline_compile_failed", EXIT_GATE)

        # Замер: taskset -c <cpu>, N повторов, медиана наносекунд.
        candidate_run = measure(candidate_bin, args.runs, args.cpu, prog_args)
        measurements: dict = {
            "runs": args.runs,
            "cpu": args.cpu,
            "candidate": {
                "median_ns": candidate_run["median_ns"],
                "runs_ns": candidate_run["runs_ns"],
                "exit_code": candidate_run["exit_code"],
            },
            "baseline": None,
            "speedup": None,
            "improvement": None,
        }
        report["measurements"] = measurements

        if not candidate_run["stable_output"]:
            report["gates"]["outputs"] = {"ok": False, "detail": "candidate_non_deterministic"}
            return finish("gate_failed", "output_mismatch", EXIT_GATE)

        if baseline is None:
            report["gates"]["outputs"] = {"ok": None}
            return finish("measured", "measured", EXIT_OK)

        assert baseline_bin is not None
        baseline_run = measure(baseline_bin, args.runs, args.cpu, prog_args)
        measurements["baseline"] = {
            "median_ns": baseline_run["median_ns"],
            "runs_ns": baseline_run["runs_ns"],
            "exit_code": baseline_run["exit_code"],
        }
        same_output = (
            baseline_run["stable_output"]
            and baseline_run["output"] == candidate_run["output"]
        )
        report["gates"]["outputs"] = {"ok": same_output}
        if not same_output:
            return finish("gate_failed", "output_mismatch", EXIT_GATE)

        base_median = baseline_run["median_ns"]
        cand_median = candidate_run["median_ns"]
        if base_median <= 0:
            return finish("gate_failed", "invalid_measurement", EXIT_GATE)
        improvement = (base_median - cand_median) / base_median
        measurements["speedup"] = round(base_median / cand_median, 4)
        measurements["improvement"] = round(improvement, 6)
        if improvement >= args.threshold:
            return finish("accepted", "accepted", EXIT_OK)
        return finish("rejected", "below_threshold", EXIT_REJECTED)


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except KeyboardInterrupt:
        sys.exit(130)
