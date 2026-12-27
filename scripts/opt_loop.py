#!/usr/bin/env python3
"""Измерительный контур LLM-цикла оптимизации (этап 57; схема 2 — этап 63).

Скрипт ничего не генерирует и не вызывает LLM: он проверяет кандидата
гейтами и измеряет его, чтобы внешний агент мог принимать только
подтверждённые улучшения.

Порядок (см. docs/optimization-loop.md, SPEC.md §13.8):
  1. компиляция ELF кандидата (и baseline, если задан) через `sandyc -o`
     (с `--bounds-check`, если задан); ошибка — `gate_failed`;
  2. парный семантический гейт `slcmp` (только при заданном baseline):
     baseline и candidate сравниваются на наборе входов (`--inputs`/`--seed`
     плюс пользовательский `--cases` и `prog_args` как кейс `cli-args`);
     эквивалентность — только `equivalent_on_tested_inputs`
     (`full_equivalence: false`); любой иной статус — `gate_failed`;
  3. опциональный `--compiler-sldiff`: старый дифференциальный гейт
     компилятора `sldiff` по `--levels`/`--sldiff-count`/`--sldiff-seed`
     (по умолчанию ВЫКЛЮЧЕН и не запускается);
  4. замер — `taskset -c <cpu>` (по умолчанию ядро 2), N повторов (`--runs`,
     по умолчанию 7). Метрика: `instructions` (`perf stat -e instructions`)
     при доступном `perf`, иначе/по `--metric wall` — wall-clock наносекунды.
     В режиме `instructions` счётчик берётся через `perf stat`, а наблюдаемые
     `stdout`/`stderr`/`returncode` и `median_wall_ns` — из отдельного
     прямого запуска того же ELF без обёртки `perf` (код выхода обёртки
     `perf` не гарантирует код ребёнка). Стороны чередуются: на каждом шаге
     сначала baseline, затем candidate. Вывод и код возврата каждой стороны
     должны быть одинаковы во всех повторах (и совпадать между сторонами),
     иначе `gate_failed`;
  5. решение по порогу и шуму: `improvement = (baseline - candidate) /
     baseline`; `rel_spread = (max - min) / median`. Шумный или слишком
     короткий wall-замер (`--min-wall-ms`, `--max-spread`) и улучшение,
     не превышающее `--noise-factor * max_spread`, дают `measured_noisy`
     (код 1), а не `accepted`. Без baseline — `measured` (код 0).

Коды выхода: 0 — accepted/measured; 1 — rejected/measured_noisy;
2 — ошибка использования/IO; 3 — gate_failed.
Результат — JSON схемы 2 по --out (по умолчанию opt-loop-report.json).
"""

from __future__ import annotations

import argparse
import json
import math
import os
import re
import shutil
import signal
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

SCHEMA_VERSION = 2
KIND = "optimization_loop"

# Бесконечный rel_spread (median <= 0) в JSON заменяется большим конечным
# числом: JSON не должен содержать Infinity (нестандартный токен).
NOISE_INF_JSON = 1_000_000_000.0

PERF_RE = re.compile(r"([\d\u202f\u00a0 ]+)\s+instructions")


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


def load_user_cases(path: str) -> list[dict]:
    """Прочитать и проверить структуру пользовательского файла --cases."""
    try:
        text = Path(path).read_text(encoding="utf-8")
    except OSError as error:
        raise ValueError(f"не прочитан файл кейсов {path}: {error}") from error
    try:
        data = json.loads(text)
    except json.JSONDecodeError as error:
        raise ValueError(f"битый JSON кейсов {path}: {error}") from error
    if isinstance(data, dict) and isinstance(data.get("cases"), list):
        cases = data["cases"]
    elif isinstance(data, list):
        cases = data
    else:
        raise ValueError(
            f"файл кейсов {path}: ожидается массив или объект {{\"cases\": [...]}}"
        )
    for index, item in enumerate(cases):
        if not isinstance(item, dict):
            raise ValueError(f"файл кейсов {path}: кейс #{index} не является объектом")
    return cases


def run_sldiff(
    sldiff: str,
    sandyc: str,
    level: int,
    count: int,
    seed: int,
    repro_dir: str,
) -> dict:
    """Опциональный гейт компилятора: один уровень `sldiff`; ok = код 0 и fail == 0."""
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


def compile_binary(
    sandyc: str, source: str, out_path: str, cwd: str, bounds_check: bool
) -> tuple[bool, str]:
    cmd = [sandyc, source, "-o", out_path]
    if bounds_check:
        cmd.append("--bounds-check")
    try:
        proc = subprocess.run(
            cmd,
            cwd=cwd,
            capture_output=True,
            text=True,
            timeout=300,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        return False, str(error)[:500]
    detail = (proc.stdout + proc.stderr).strip()[:500]
    return proc.returncode == 0, detail


def run_group(cmd: list[str], timeout_s: float, cwd: str | None = None) -> dict:
    """Запустить процесс в своей группе; на таймауте убить всю группу.

    Возвращает словарь с ключами returncode/stdout/stderr/wall_ns/timed_out.
    `start_new_session=True` + `os.killpg` гарантируют, что при таймауте не
    останутся живы ни `taskset`/`perf`, ни запущенный ими дочерний ELF.
    """
    started = time.monotonic_ns()
    proc = subprocess.Popen(
        cmd,
        cwd=cwd,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        start_new_session=True,
    )
    timed_out = False
    try:
        out, err = proc.communicate(timeout=timeout_s)
    except subprocess.TimeoutExpired:
        timed_out = True
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        try:
            out, err = proc.communicate(timeout=5.0)
        except subprocess.TimeoutExpired:
            try:
                proc.kill()
            except ProcessLookupError:
                pass
            out, err = b"", b""
    wall_ns = time.monotonic_ns() - started
    return {
        "returncode": proc.returncode,
        "stdout": out or b"",
        "stderr": err or b"",
        "wall_ns": wall_ns,
        "timed_out": timed_out,
    }


def parse_perf_count(text: str) -> int | None:
    match = PERF_RE.search(text)
    if match is None:
        return None
    digits = (
        match.group(1)
        .replace("\u202f", "")
        .replace("\u00a0", "")
        .replace(" ", "")
    )
    if not digits or not digits.isdigit():
        return None
    return int(digits)


def probe_perf(taskset_bin: str | None, perf_bin: str | None, cpu: str, work: Path) -> bool:
    """Однократная проба `taskset -c <cpu> perf stat -e instructions /bin/true`."""
    if not taskset_bin or not perf_bin:
        return False
    counter = work / "perf-probe.txt"
    try:
        res = run_group(
            [
                taskset_bin,
                "-c",
                cpu,
                perf_bin,
                "stat",
                "-o",
                str(counter),
                "-e",
                "instructions",
                "--",
                "/bin/true",
            ],
            15.0,
            None,
        )
    except OSError:
        return False
    if res["timed_out"] or res["returncode"] != 0:
        return False
    try:
        text = counter.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return False
    return parse_perf_count(text) is not None


def run_single(
    binary: str,
    metric: str,
    taskset_bin: str | None,
    perf_bin: str | None,
    cpu: str,
    prog_args: list[str],
    timeout_s: float,
    run_cwd: str,
    counter_path: Path,
) -> dict:
    """Один замер одной стороны.

    Сначала всегда выполняется прямой запуск ELF под `taskset -c <cpu>` (если
    `taskset` доступен): его `returncode`/`stdout`/`stderr` и `wall_ns` —
    единственное наблюдение стороны (в том числе `median_wall_ns`). В режиме
    `instructions` затем выполняется второй запуск — `perf stat -e
    instructions -- <ELF>`, из файла счётчика берётся только число
    инструкций; `returncode` обёртки `perf` не используется ни для наблюдения,
    ни как критерий успеха (он нестабилен и не гарантирует код ребёнка).
    """
    abs_bin = os.path.abspath(binary)
    direct: list[str] = []
    if taskset_bin:
        direct.extend([taskset_bin, "-c", cpu])
    direct.extend([abs_bin, *prog_args])
    res = run_group(direct, timeout_s, run_cwd)
    instructions: int | None = None
    if metric == "instructions" and not res["timed_out"]:
        assert perf_bin is not None
        perf_cmd: list[str] = []
        if taskset_bin:
            perf_cmd.extend([taskset_bin, "-c", cpu])
        perf_cmd.extend(
            [
                perf_bin,
                "stat",
                "-o",
                str(counter_path),
                "-e",
                "instructions",
                "--",
                abs_bin,
                *prog_args,
            ]
        )
        perf_res = run_group(perf_cmd, timeout_s, run_cwd)
        if perf_res["timed_out"]:
            return {
                "timed_out": True,
                "instructions": None,
                "wall_ns": res["wall_ns"],
                "returncode": res["returncode"],
                "stdout": res["stdout"],
                "stderr": res["stderr"],
            }
        try:
            text = counter_path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            text = ""
        if "<not" not in text:
            instructions = parse_perf_count(text)
    return {
        "timed_out": res["timed_out"],
        "instructions": instructions,
        "wall_ns": res["wall_ns"],
        "returncode": res["returncode"],
        "stdout": res["stdout"],
        "stderr": res["stderr"],
    }


def measure_pair(
    candidate_bin: str,
    baseline_bin: str | None,
    args: argparse.Namespace,
    metric: str,
    taskset_bin: str | None,
    perf_bin: str | None,
    run_cwd: str,
    work: Path,
) -> dict:
    """N повторов с чередованием сторон (на каждом шаге baseline, затем candidate).

    В режиме `instructions` для каждой стороны шага выполняются два запуска в
    фиксированном порядке: сначала прямой запуск ELF (наблюдение
    `(returncode, stdout, stderr)` и `wall_ns` для `median_wall_ns`), затем
    `perf stat` за счётчиком инструкций. Гейт `obs` сравнивает только прямые
    запуски обеих сторон.
    """
    values: dict[str, list[int]] = {"candidate": [], "baseline": []}
    walls: dict[str, list[int]] = {"candidate": [], "baseline": []}
    obs: dict[str, list[tuple[int | None, bytes, bytes]]] = {
        "candidate": [],
        "baseline": [],
    }
    order: list[tuple[str, str]] = []
    if baseline_bin is not None:
        order.append(("baseline", baseline_bin))
    order.append(("candidate", candidate_bin))
    timeout_s = args.timeout_ms / 1000.0
    for index in range(args.runs):
        for side, binary in order:
            counter = work / f"perf-{side}-{index}.txt"
            result = run_single(
                binary,
                metric,
                taskset_bin,
                perf_bin,
                args.cpu,
                args.prog_args,
                timeout_s,
                run_cwd,
                counter,
            )
            if result["timed_out"]:
                return {
                    "error": "measurement_timeout",
                    "values": values,
                    "walls": walls,
                    "obs": obs,
                }
            if metric == "instructions":
                if result["instructions"] is None:
                    return {
                        "error": "measurement_tool_error",
                        "values": values,
                        "walls": walls,
                        "obs": obs,
                    }
                value = int(result["instructions"])
            else:
                value = int(result["wall_ns"])
            values[side].append(value)
            walls[side].append(int(result["wall_ns"]))
            obs[side].append((result["returncode"], result["stdout"], result["stderr"]))
    return {"error": None, "values": values, "walls": walls, "obs": obs}


def side_summary(
    values: list[int], walls: list[int], observations: list, metric: str
) -> dict | None:
    if not values:
        return None
    median = int(statistics.median(values))
    summary: dict = {
        "median": median,
        "min": int(min(values)),
        "max": int(max(values)),
        "values": [int(value) for value in values],
        "exit_code": observations[0][0] if observations else None,
        "median_wall_ns": int(statistics.median(walls)) if walls else 0,
    }
    if metric == "wall_ns":
        summary["median_ns"] = median
        summary["runs_ns"] = [int(value) for value in values]
    return summary


def rel_spread(values: list[int]) -> float | None:
    if not values:
        return None
    median = statistics.median(values)
    if median <= 0:
        return float("inf")
    return (max(values) - min(values)) / median


def noise_json(value: float | None) -> float | None:
    if value is None:
        return None
    if math.isinf(value):
        return NOISE_INF_JSON
    return round(value, 6)


def build_measurements(
    args: argparse.Namespace,
    metric: str,
    perf_available: bool,
    taskset_used: bool,
    data: dict,
    baseline_present: bool,
) -> dict:
    cand_values = data["values"]["candidate"]
    base_values = data["values"]["baseline"]
    cand_summary = side_summary(
        cand_values, data["walls"]["candidate"], data["obs"]["candidate"], metric
    )
    base_summary = (
        side_summary(
            base_values, data["walls"]["baseline"], data["obs"]["baseline"], metric
        )
        if baseline_present
        else None
    )
    b_spread = rel_spread(base_values) if baseline_present else None
    c_spread = rel_spread(cand_values)
    max_spread = (
        max(value for value in (b_spread, c_spread) if value is not None)
        if baseline_present and (b_spread is not None or c_spread is not None)
        else None
    )
    noise_margin = (
        args.noise_factor * max_spread
        if baseline_present and max_spread is not None
        else None
    )
    required = (
        max(args.threshold, noise_margin)
        if noise_margin is not None and not math.isinf(noise_margin)
        else (NOISE_INF_JSON if noise_margin is not None else None)
    )
    speedup = None
    improvement = None
    if baseline_present and base_summary and cand_summary:
        base_med = statistics.median(base_values)
        cand_med = statistics.median(cand_values)
        if cand_med > 0:
            speedup = round(base_med / cand_med, 4)
        if base_med > 0:
            improvement = round((base_med - cand_med) / base_med, 6)
    return {
        "metric": metric,
        "runs": args.runs,
        "cpu": args.cpu,
        "taskset": taskset_used,
        "perf_available": perf_available,
        "candidate": cand_summary,
        "baseline": base_summary,
        "noise": {
            "baseline_rel_spread": noise_json(b_spread),
            "candidate_rel_spread": noise_json(c_spread),
            "max_rel_spread": noise_json(max_spread),
            "max_spread": args.max_spread,
            "noise_factor": args.noise_factor,
            "noise_margin": noise_json(noise_margin),
            "required_improvement": noise_json(required),
        },
        "speedup": speedup,
        "improvement": improvement,
    }


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        prog="opt-loop.sh",
        description=(
            "Измерительный контур LLM-цикла оптимизации (схема 2): компиляция, "
            "парный гейт slcmp, опциональный sldiff, честный замер с контролем шума."
        ),
        add_help=True,
    )
    parser.add_argument("candidate", help="исходник кандидата (.sl)")
    parser.add_argument("baseline", nargs="?", default=None, help="исходник baseline (.sl)")
    parser.add_argument("--out", default="opt-loop-report.json", help="куда записать JSON-отчёт")
    parser.add_argument("--runs", type=int, default=7, help="число повторов замера (>= 1, по умолчанию 7)")
    parser.add_argument("--cpu", default="2", help="ядро/список ядер для taskset -c (по умолчанию 2)")
    parser.add_argument("--threshold", type=float, default=0.02, help="порог улучшения (доля, по умолчанию 0.02)")
    parser.add_argument("--levels", default="1-6", help="уровни sldiff при --compiler-sldiff: 1-6, 1,3 или 1")
    parser.add_argument("--sldiff-count", type=int, default=4, help="seed-ов на уровень sldiff (по умолчанию 4)")
    parser.add_argument("--sldiff-seed", type=int, default=9000, help="первый seed sldiff (по умолчанию 9000)")
    parser.add_argument("--sandyc", default=None, help="путь к sandyc (по умолчанию $SANDYC или target/release/sandyc)")
    parser.add_argument("--sldiff", default=None, help="путь к sldiff (по умолчанию target/release/sldiff)")
    parser.add_argument("--slcmp", default=None, help="путь к slcmp (по умолчанию $SLCMP или target/release/slcmp)")
    parser.add_argument("--inputs", type=int, default=24, help="число сгенерированных входов slcmp (по умолчанию 24)")
    parser.add_argument("--seed", type=int, default=1, help="seed генератора входов slcmp (по умолчанию 1)")
    parser.add_argument("--cases", default=None, help="файл явных кейсов slcmp (JSON: массив или {\"cases\": [...]})")
    parser.add_argument("--compiler-sldiff", action="store_true", help="включить опциональный гейт sldiff компилятора (по умолчанию выключен)")
    parser.add_argument("--model-check", action="store_true", help="передать --model в slcmp (сверка baseline со slref)")
    parser.add_argument("--stderr-policy", choices=["strict", "ignore"], default="strict", help="политика stderr для slcmp (по умолчанию strict)")
    parser.add_argument("--metric", choices=["auto", "instructions", "wall"], default="auto", help="метрика замера: auto/instructions/wall (по умолчанию auto)")
    parser.add_argument("--min-wall-ms", type=float, default=30.0, help="мин. медиана wall baseline для автоприёмки, мс (по умолчанию 30)")
    parser.add_argument("--max-spread", type=float, default=0.10, help="макс. относительный разброс (max-min)/median (по умолчанию 0.10)")
    parser.add_argument("--noise-factor", type=float, default=2.0, help="множитель шумового запаса (по умолчанию 2.0)")
    parser.add_argument("--bounds-check", action="store_true", help="собирать обе стороны и запускать slcmp с --bounds-check")
    parser.add_argument("--timeout-ms", type=int, default=5000, help="таймаут ELF-прогона, мс (1..=600000, по умолчанию 5000)")
    parser.add_argument("--repro-dir", default=None, help="каталог repro slcmp при сбое (по умолчанию <out>.parent/<stem>-repro)")
    parser.add_argument("--run-cwd", default=None, help="рабочий каталог запуска ELF при замере (по умолчанию текущий каталог)")
    # Все флаги opt-loop пишутся до `--`; первый `--` отделяет prog_args
    # программы (REMAINDER в argparse перехватывал бы и флаги после позиционных).
    if "--" in argv:
        split = argv.index("--")
        before = list(argv[:split])
        prog_args = list(argv[split + 1 :])
    else:
        before = list(argv)
        prog_args = []
    args = parser.parse_args(before)
    args.prog_args = prog_args

    # Валидация CLI (ошибки — stderr и код 2).
    if args.runs < 1:
        print("opt-loop: --runs должно быть >= 1", file=sys.stderr)
        return EXIT_USAGE
    if not (0.0 <= args.threshold <= 1.0):
        print("opt-loop: --threshold должно быть в 0..1", file=sys.stderr)
        return EXIT_USAGE
    if not (args.min_wall_ms >= 0.0):
        print("opt-loop: --min-wall-ms должно быть >= 0", file=sys.stderr)
        return EXIT_USAGE
    if not (args.max_spread >= 0.0):
        print("opt-loop: --max-spread должно быть >= 0", file=sys.stderr)
        return EXIT_USAGE
    if not (args.noise_factor >= 0.0):
        print("opt-loop: --noise-factor должно быть >= 0", file=sys.stderr)
        return EXIT_USAGE
    if not (0 <= args.inputs <= 10000):
        print("opt-loop: --inputs должно быть в 0..10000", file=sys.stderr)
        return EXIT_USAGE
    if not (1 <= args.timeout_ms <= 600000):
        print("opt-loop: --timeout-ms должно быть в 1..600000", file=sys.stderr)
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

    user_cases: list[dict] | None = None
    if args.cases is not None:
        if not Path(args.cases).is_file():
            print(f"opt-loop: --cases: нет файла {args.cases}", file=sys.stderr)
            return EXIT_USAGE
        try:
            user_cases = load_user_cases(args.cases)
        except ValueError as error:
            print(f"opt-loop: --cases: {error}", file=sys.stderr)
            return EXIT_USAGE

    planned_extra = len(user_cases) if user_cases is not None else 0
    if prog_args:
        planned_extra += 1
    if baseline is not None and planned_extra + args.inputs == 0:
        print(
            "opt-loop: пустой набор кейсов (--inputs 0 без --cases и без аргументов программы)",
            file=sys.stderr,
        )
        return EXIT_USAGE

    sandyc = args.sandyc or os.environ.get("SANDYC") or str(ROOT / "target" / "release" / "sandyc")
    sldiff = args.sldiff or str(ROOT / "target" / "release" / "sldiff")
    slcmp = (
        args.slcmp
        or os.environ.get("SLCMP")
        or str(ROOT / "target" / "release" / "slcmp")
    )
    if not Path(sandyc).is_file():
        print(f"opt-loop: нет sandyc: {sandyc}", file=sys.stderr)
        return EXIT_USAGE
    if args.compiler_sldiff and not Path(sldiff).is_file():
        print(f"opt-loop: --compiler-sldiff: нет sldiff: {sldiff}", file=sys.stderr)
        return EXIT_USAGE

    cache_dir = str(ROOT)
    run_cwd = args.run_cwd or os.getcwd()
    out_path = Path(args.out)
    repro_dir = args.repro_dir or str(out_path.parent / f"{out_path.stem}-repro")

    perf_bin = shutil.which("perf")
    taskset_bin = shutil.which("taskset")

    report: dict = {
        "schema_version": SCHEMA_VERSION,
        "kind": KIND,
        "status": "gate_failed",
        "reason": "",
        "exit_code": EXIT_GATE,
        "candidate": candidate,
        "baseline": baseline,
        "threshold": args.threshold,
        "full_equivalence": False,
        "equivalence_basis": "tested_inputs" if baseline is not None else "not_checked",
        "perf_available": False,
        "gates": {
            "compile": {
                "ok": False,
                "candidate": False,
                "baseline": None,
                "detail": "not_run",
            },
            "pair": (
                {"enabled": False, "ok": None, "status": "skipped_no_baseline"}
                if baseline is None
                else {"enabled": True, "ok": None, "status": "not_run"}
            ),
            "compiler_sldiff": {
                "enabled": False,
                "ok": None,
                "levels": [],
            },
            "outputs": {"ok": None, "basis": "not_checked"},
        },
        "pair": None,
        "measurements": None,
    }

    def finish(status: str, reason: str, code: int) -> int:
        report["status"] = status
        report["reason"] = reason
        report["exit_code"] = code
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(
            json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
        )
        print(f"opt-loop: status={status} reason={reason} report={out_path}")
        return code

    with tempfile.TemporaryDirectory(prefix="opt-loop-") as work_str:
        work = Path(work_str)
        perf_available = probe_perf(taskset_bin, perf_bin, args.cpu, work)
        report["perf_available"] = perf_available

        # Гейт компиляции: ELF для замера собираются до парного гейта.
        candidate_bin = str(work / "candidate.bin")
        compiled, detail = compile_binary(
            sandyc, candidate, candidate_bin, cache_dir, args.bounds_check
        )
        if not compiled:
            report["gates"]["compile"] = {
                "ok": False,
                "candidate": False,
                "baseline": None,
                "detail": detail,
            }
            return finish("gate_failed", "compile_failed", EXIT_GATE)
        baseline_bin = None
        if baseline is not None:
            baseline_bin = str(work / "baseline.bin")
            compiled_base, detail_base = compile_binary(
                sandyc, baseline, baseline_bin, cache_dir, args.bounds_check
            )
            if not compiled_base:
                report["gates"]["compile"] = {
                    "ok": False,
                    "candidate": True,
                    "baseline": False,
                    "detail": detail_base,
                }
                return finish("gate_failed", "baseline_compile_failed", EXIT_GATE)
        report["gates"]["compile"] = {
            "ok": True,
            "candidate": True,
            "baseline": True if baseline is not None else None,
            "detail": "ok",
        }

        # Парный семантический гейт slcmp (только при заданном baseline).
        if baseline is not None:
            merged_cases: list[dict] = []
            if prog_args:
                merged_cases.append({"name": "cli-args", "argv": prog_args})
            if user_cases is not None:
                merged_cases.extend(user_cases)
            cases_args: list[str] = []
            if merged_cases:
                cases_path = work / "cases.json"
                cases_path.write_text(
                    json.dumps({"cases": merged_cases}, ensure_ascii=False) + "\n",
                    encoding="utf-8",
                )
                cases_args = ["--cases", str(cases_path)]
            slcmp_cmd = [
                slcmp,
                "--baseline",
                baseline,
                "--candidate",
                candidate,
                "--sandyc",
                sandyc,
                "--inputs",
                str(args.inputs),
                "--seed",
                str(args.seed),
                "--timeout-ms",
                str(args.timeout_ms),
                "--stderr-policy",
                args.stderr_policy,
                "--repro-dir",
                repro_dir,
            ]
            if args.bounds_check:
                slcmp_cmd.append("--bounds-check")
            if args.model_check:
                slcmp_cmd.append("--model")
            slcmp_cmd.extend(cases_args)
            planned_cases = planned_extra + args.inputs
            slcmp_timeout_s = min(
                1800.0,
                max(120.0, planned_cases * (args.timeout_ms / 1000.0) * 3 + 60.0),
            )
            try:
                slcmp_res = run_group(slcmp_cmd, slcmp_timeout_s, None)
            except OSError as error:
                report["gates"]["pair"] = {
                    "enabled": True,
                    "ok": False,
                    "status": "tool_error",
                    "reason": "pair_tool_error",
                    "exit_code": None,
                    "checked_cases": 0,
                    "passed_cases": 0,
                    "mismatches": [],
                    "stderr_preview": str(error)[:500],
                }
                report["gates"]["outputs"] = {
                    "ok": False,
                    "basis": "slcmp_tested_inputs",
                    "checked_cases": 0,
                }
                return finish("gate_failed", "pair_tool_error", EXIT_GATE)

            stderr_preview = slcmp_res["stderr"].decode("utf-8", "replace")[:500]
            if slcmp_res["timed_out"]:
                report["gates"]["pair"] = {
                    "enabled": True,
                    "ok": False,
                    "status": "tool_error",
                    "reason": "pair_tool_error",
                    "exit_code": slcmp_res["returncode"],
                    "checked_cases": 0,
                    "passed_cases": 0,
                    "mismatches": [],
                    "stderr_preview": "timeout",
                }
                report["gates"]["outputs"] = {
                    "ok": False,
                    "basis": "slcmp_tested_inputs",
                    "checked_cases": 0,
                }
                return finish("gate_failed", "pair_tool_error", EXIT_GATE)

            rc = slcmp_res["returncode"]
            payload = None
            if rc in (0, 1):
                try:
                    parsed = json.loads(slcmp_res["stdout"].decode("utf-8", "replace"))
                except (json.JSONDecodeError, UnicodeDecodeError):
                    parsed = None
                if isinstance(parsed, dict):
                    payload = parsed
            if rc not in (0, 1) or payload is None:
                report["gates"]["pair"] = {
                    "enabled": True,
                    "ok": False,
                    "status": "tool_error",
                    "reason": "pair_tool_error",
                    "exit_code": rc,
                    "checked_cases": 0,
                    "passed_cases": 0,
                    "mismatches": [],
                    "stderr_preview": stderr_preview,
                }
                report["gates"]["outputs"] = {
                    "ok": False,
                    "basis": "slcmp_tested_inputs",
                    "checked_cases": 0,
                }
                return finish("gate_failed", "pair_tool_error", EXIT_GATE)

            report["pair"] = payload
            pair_status = payload.get("status")
            checked = int(payload.get("checked_cases", 0) or 0)
            passed = int(payload.get("passed_cases", 0) or 0)
            mismatches = payload.get("mismatches", [])
            pair_ok = rc == 0 and pair_status == "equivalent_on_tested_inputs"
            report["gates"]["pair"] = {
                "enabled": True,
                "ok": pair_ok,
                "status": pair_status if isinstance(pair_status, str) else "unknown",
                "reason": payload.get("reason"),
                "exit_code": rc,
                "checked_cases": checked,
                "passed_cases": passed,
                "mismatches": mismatches,
            }
            report["gates"]["outputs"] = {
                "ok": pair_ok,
                "basis": "slcmp_tested_inputs",
                "checked_cases": checked,
            }
            if not pair_ok:
                reason: str
                if pair_status == "mismatch":
                    reason = "pair_mismatch"
                elif pair_status == "nondeterministic":
                    reason = "pair_nondeterministic"
                elif pair_status == "model_unsupported":
                    reason = "pair_model_unsupported"
                elif pair_status == "unsupported":
                    reason = "pair_unsupported"
                elif pair_status == "compile_error":
                    slcmp_reason = payload.get("reason")
                    if isinstance(slcmp_reason, str) and slcmp_reason:
                        reason = slcmp_reason
                    else:
                        reason = "pair_compile_failed"
                    detail_text = payload.get("compile_error")
                    report["gates"]["compile"]["ok"] = False
                    report["gates"]["compile"]["detail"] = (
                        detail_text[:500]
                        if isinstance(detail_text, str)
                        else "slcmp compile_error"
                    )
                else:
                    reason = "pair_gate_failed"
                return finish("gate_failed", reason, EXIT_GATE)

        # Опциональный гейт компилятора: sldiff (по умолчанию выключен).
        if args.compiler_sldiff:
            level_rows = []
            sldiff_ok = True
            sldiff_repro = str(work / "sldiff-repro")
            for level in levels:
                row = run_sldiff(
                    sldiff,
                    sandyc,
                    level,
                    args.sldiff_count,
                    args.sldiff_seed,
                    sldiff_repro,
                )
                sldiff_ok = sldiff_ok and row["ok_gate"]
                row.pop("ok_gate")
                level_rows.append(row)
            report["gates"]["compiler_sldiff"] = {
                "enabled": True,
                "ok": sldiff_ok,
                "count": args.sldiff_count,
                "seed": args.sldiff_seed,
                "levels": level_rows,
            }
            if not sldiff_ok:
                return finish("gate_failed", "compiler_sldiff_failed", EXIT_GATE)

        # Выбор метрики замера.
        can_perf = bool(perf_available and perf_bin and taskset_bin)
        if args.metric == "wall":
            metric = "wall_ns"
        elif args.metric == "instructions":
            metric = "instructions" if can_perf else "wall_ns"
        else:
            metric = "instructions" if can_perf else "wall_ns"
        taskset_used = bool(taskset_bin)

        measured = measure_pair(
            candidate_bin,
            baseline_bin,
            args,
            metric,
            taskset_bin,
            perf_bin,
            run_cwd,
            work,
        )
        data = {
            "values": measured["values"],
            "walls": measured["walls"],
            "obs": measured["obs"],
        }
        if measured["error"] is not None:
            report["measurements"] = build_measurements(
                args,
                metric,
                perf_available,
                taskset_used,
                data,
                baseline is not None,
            )
            return finish("gate_failed", measured["error"], EXIT_GATE)

        measurements = build_measurements(
            args,
            metric,
            perf_available,
            taskset_used,
            data,
            baseline is not None,
        )
        report["measurements"] = measurements

        # Стабильность вывода каждой стороны и совпадение сторон.
        obs = measured["obs"]
        stable = True
        for side in ("candidate", "baseline"):
            rows = obs[side]
            if rows and any(row != rows[0] for row in rows):
                stable = False
        if baseline is not None:
            if not obs["candidate"] or not obs["baseline"]:
                stable = False
            elif obs["candidate"][0] != obs["baseline"][0]:
                stable = False
        if not stable:
            report["gates"]["outputs"]["ok"] = False
            report["gates"]["outputs"]["detail"] = "output_mismatch"
            return finish("gate_failed", "output_mismatch", EXIT_GATE)

        if baseline is None:
            return finish("measured", "measured", EXIT_OK)

        base_values = measured["values"]["baseline"]
        cand_values = measured["values"]["candidate"]
        base_med = statistics.median(base_values)
        cand_med = statistics.median(cand_values)
        b_spread = rel_spread(base_values)
        c_spread = rel_spread(cand_values)
        if b_spread is None or c_spread is None:
            b_spread = 0.0 if b_spread is None else b_spread
            c_spread = 0.0 if c_spread is None else c_spread
        max_spread_value = max(b_spread, c_spread)

        if metric == "wall_ns" and (base_med / 1e6) < args.min_wall_ms:
            return finish("measured_noisy", "short_wall_runtime", EXIT_REJECTED)
        if math.isinf(max_spread_value) or max_spread_value > args.max_spread:
            return finish("measured_noisy", "noisy_measurement", EXIT_REJECTED)
        if base_med <= 0:
            return finish("measured_noisy", "noisy_measurement", EXIT_REJECTED)
        improvement = (base_med - cand_med) / base_med
        if improvement < args.threshold:
            return finish("rejected", "below_threshold", EXIT_REJECTED)
        if improvement <= max(1e-12, args.noise_factor * max_spread_value):
            return finish("measured_noisy", "improvement_within_noise", EXIT_REJECTED)
        return finish("accepted", "accepted", EXIT_OK)


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except KeyboardInterrupt:
        sys.exit(130)
