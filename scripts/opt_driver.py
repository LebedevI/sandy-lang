#!/usr/bin/env python3
"""Эталонный внешний драйвер итераций цикла оптимизации (этап 63, E63-03).

Надстройка над ``scripts/opt-loop.sh`` (схема 2): источник кандидатов
(явный список, каталог ``--candidate-dir`` или внешний генератор
``--generator``), бюджеты ``--max-iters``/``--time-budget-s``/
``--per-attempt-timeout-s``, sha256-дедупликация, единый набор входов судьи
(``--inputs``/``--seed``/``--cases`` одинаковы для всех попыток, а
``OPT_SEED`` генератору = ``--gen-seed`` + номер итерации - 1), недоверчивая
проверка JSON-отчёта `opt_loop` перед выбором победителя и артефакты прогона:
``attempts/attempt-NNNN/`` (архивная копия ``candidate.sl`` и
``opt-loop-report.json``), ``best.sl`` (только при победителе),
``journal.jsonl`` и ``report.json`` (схема 1, ``kind:
"optimization_driver"``, ``full_equivalence: false``).

LLM API внутри нет: скрипт только оркестрирует внешние команды и файлы.
Коды возврата: 0 — прогон завершён штатно (есть победитель или нет),
2 — ошибка CLI/использования (stderr, без traceback), 130 — KeyboardInterrupt.
Документация — docs/optimization-loop.md, SPEC.md §13.8.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shlex
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

SCHEMA_VERSION = 1
KIND = "optimization_driver"
EVENT_KIND = "optimization_driver_event"
EXIT_OK = 0
EXIT_USAGE = 2
EXIT_INTERRUPT = 130

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_OPT_LOOP = ROOT / "scripts" / "opt-loop.sh"

# Решения записи попытки (поле decision в journal.jsonl и report.json).
DECISIONS = (
    "accepted",
    "rejected",
    "measured_noisy",
    "gate_failed",
    "gate_contract_violation",
    "skipped_duplicate",
    "generator_error",
    "attempt_timeout",
)


def is_number(value) -> bool:
    """Конечное JSON-число (bool не считается числом)."""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return False
    if value != value:  # NaN
        return False
    if value == float("inf") or value == float("-inf"):
        return False
    return True


def is_finite(value: float) -> bool:
    return value == value and value != float("inf") and value != float("-inf")


def usage_error(message: str) -> int:
    print(f"opt-driver: error: {message}", file=sys.stderr)
    return EXIT_USAGE


def kill_group(proc: subprocess.Popen) -> None:
    """Убить всю группу процессов попытки (start_new_session → pgid == pid)."""
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    except OSError:
        pass


def run_group(
    cmd: list[str],
    timeout_s: float,
    env: dict[str, str] | None = None,
    cwd: str | None = None,
):
    """Запустить команду в отдельной группе процессов.

    Возвращает ``(rc, stdout, stderr, timed_out, launch_error)``; на таймауте
    (``TimeoutExpired``) убивает группу ``SIGKILL`` и дособирает процесс, чтобы
    после возврата не оставалось ``sh``/``sleep``/``opt_loop``/``slcmp``/``perf``/ELF.
    """
    try:
        proc = subprocess.Popen(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
            env=env,
            cwd=cwd,
        )
    except OSError as error:
        return None, "", str(error), False, True
    timed_out = False
    try:
        out, err = proc.communicate(timeout=timeout_s)
    except subprocess.TimeoutExpired:
        timed_out = True
        kill_group(proc)
        out, err = proc.communicate()
    except KeyboardInterrupt:
        kill_group(proc)
        try:
            proc.communicate()
        except Exception:
            pass
        raise
    return (
        proc.returncode,
        out.decode("utf-8", "replace"),
        err.decode("utf-8", "replace"),
        timed_out,
        False,
    )


def substitute_generator(
    template: str, out: Path, iter_no: int, run_dir: Path, seed: int
) -> str:
    """Плейсхолдеры ``{out}``/``{iter}``/``{seed}``/``{run_dir}`` в команде генератора.

    Пути подставляются через ``shlex.quote`` (пробелы и спецсимволы безопасны).
    """
    replacements = (
        ("{out}", shlex.quote(str(out))),
        ("{run_dir}", shlex.quote(str(run_dir))),
        ("{iter}", str(iter_no)),
        ("{seed}", str(seed)),
    )
    result = template
    for token, value in replacements:
        result = result.replace(token, value)
    return result


def read_report(path: Path):
    """Прочитать JSON-отчёт opt_loop; вернуть ``(dict|None, error|None)``."""
    if not path.is_file():
        return None, "missing_report"
    try:
        text = path.read_text(encoding="utf-8")
        obj = json.loads(text)
    except (OSError, UnicodeDecodeError, json.JSONDecodeError):
        return None, "invalid_report"
    if not isinstance(obj, dict):
        return None, "invalid_report"
    return obj, None


def classify_opt_loop(
    rc: int | None,
    report: dict | None,
    timed_out: bool,
    report_error: str | None,
):
    """Недоверчивая проверка результата попытки.

    Возвращает ``(decision, opt_reason, violation, improvement, speedup)``.
    ``accepted`` признаётся только при выполнении ВСЕХ условий контракта схемы 2
    (код 0, ``status: "accepted"``, ``exit_code: 0``, ``schema_version: 2``,
    ``kind: "optimization_loop"``, ``full_equivalence: false``,
    ``gates.pair.ok: true``, положительное ``gates.pair.checked_cases``,
    числовое ``measurements.improvement``). Нарушение любого условия при
    коде 0 и ``status: "accepted"`` — ``gate_contract_violation``.
    """
    if timed_out:
        return "attempt_timeout", "per_attempt_timeout", None, None, None
    if report is None:
        if rc == 0:
            return (
                "gate_contract_violation",
                None,
                report_error or "invalid_report",
                None,
                None,
            )
        if rc == 2:
            return "gate_failed", "opt_tool_error", None, None, None
        return "gate_failed", report_error or "invalid_report", None, None, None

    status = report.get("status")
    raw_reason = report.get("reason")
    rep_reason = raw_reason if isinstance(raw_reason, str) else None
    measurements = report.get("measurements")
    improvement = None
    speedup = None
    if isinstance(measurements, dict):
        if is_number(measurements.get("improvement")):
            improvement = float(measurements["improvement"])
        if is_number(measurements.get("speedup")):
            speedup = float(measurements["speedup"])

    if rc == 0:
        if status == "accepted":
            problems: list[str] = []
            rep_exit = report.get("exit_code")
            if not (is_number(rep_exit) and rep_exit == 0):
                problems.append("exit_code")
            if report.get("schema_version") != 2:
                problems.append("schema_version")
            if report.get("kind") != "optimization_loop":
                problems.append("kind")
            if report.get("full_equivalence") is not False:
                problems.append("full_equivalence")
            gates = report.get("gates")
            pair = gates.get("pair") if isinstance(gates, dict) else None
            if not isinstance(pair, dict):
                problems.append("gates.pair")
            else:
                if pair.get("ok") is not True:
                    problems.append("gates.pair.ok")
                checked = pair.get("checked_cases")
                if not is_number(checked) or checked <= 0:
                    problems.append("gates.pair.checked_cases")
            if not isinstance(measurements, dict):
                problems.append("measurements")
            elif not is_number(measurements.get("improvement")):
                problems.append("measurements.improvement")
            if problems:
                return (
                    "gate_contract_violation",
                    rep_reason,
                    ",".join(problems),
                    None,
                    None,
                )
            return "accepted", rep_reason or "accepted", None, improvement, speedup
        if status == "measured":
            return "gate_failed", "unexpected_status", None, improvement, speedup
        return "gate_failed", "unexpected_exit", None, improvement, speedup
    if rc == 1:
        if status in ("rejected", "measured_noisy"):
            return status, rep_reason, None, improvement, speedup
        return "gate_failed", "unexpected_exit", None, improvement, speedup
    if rc == 3:
        if status == "gate_failed":
            return "gate_failed", rep_reason, None, improvement, speedup
        return "gate_failed", "unexpected_exit", None, improvement, speedup
    if rc == 2:
        return "gate_failed", "opt_tool_error", None, improvement, speedup
    return "gate_failed", "unexpected_exit", None, improvement, speedup


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="opt-driver",
        description=(
            "Эталонный внешний драйвер итераций цикла оптимизации поверх "
            "scripts/opt-loop.sh: источники кандидатов, бюджеты, sha256-дедуп, "
            "единый набор входов судьи, отчёт report.json и журнал journal.jsonl."
        ),
        add_help=True,
    )
    parser.add_argument(
        "paths",
        nargs="*",
        metavar="candidate.sl",
        help="явный список файлов кандидатов (позиционно)",
    )
    parser.add_argument(
        "--baseline",
        required=True,
        help="обязательный baseline (.sl) для всех попыток",
    )
    parser.add_argument(
        "--candidates",
        nargs="+",
        action="extend",
        default=[],
        metavar="FILE",
        help="явный список файлов кандидатов (объединяется с позиционными)",
    )
    parser.add_argument(
        "--candidate-dir",
        default=None,
        help="каталог с *.sl (только верхний уровень, лексикографический порядок)",
    )
    parser.add_argument(
        "--generator",
        default=None,
        help=(
            "команда генератора кандидата для /bin/sh -c (env: OPT_ITER, OPT_OUT, "
            "OPT_RUN_DIR, OPT_SEED; плейсхолдеры {out}, {iter}, {seed}, {run_dir})"
        ),
    )
    parser.add_argument(
        "--run-dir",
        default=None,
        help="каталог прогона (по умолчанию opt-driver-runs/run-<pid> в cwd)",
    )
    parser.add_argument(
        "--max-iters",
        type=int,
        default=10,
        help="максимум обработанных элементов очереди/вызовов генератора (>= 1, 10)",
    )
    parser.add_argument(
        "--time-budget-s",
        type=float,
        default=300.0,
        help="бюджет времени прогона, с (>= 0, по умолчанию 300)",
    )
    parser.add_argument(
        "--per-attempt-timeout-s",
        type=float,
        default=120.0,
        help="таймаут одной попытки opt-loop, с (> 0, по умолчанию 120)",
    )
    parser.add_argument(
        "--gen-timeout-s",
        type=float,
        default=60.0,
        help="таймаут запуска генератора, с (> 0, по умолчанию 60)",
    )
    parser.add_argument(
        "--gen-seed",
        type=int,
        default=None,
        help="базовый seed генератора (по умолчанию равен --seed)",
    )
    parser.add_argument(
        "--opt-loop",
        default=str(DEFAULT_OPT_LOOP),
        help="путь к скрипту opt-loop (по умолчанию scripts/opt-loop.sh)",
    )
    parser.add_argument("--sandyc", default=None, help="проброс --sandyc в opt-loop")
    parser.add_argument("--slcmp", default=None, help="проброс --slcmp в opt-loop")
    parser.add_argument(
        "--runs",
        type=int,
        default=7,
        help="проброс --runs в opt-loop (>= 1, по умолчанию 7)",
    )
    parser.add_argument("--cpu", default=None, help="проброс --cpu в opt-loop")
    parser.add_argument(
        "--threshold",
        type=float,
        default=0.02,
        help="проброс --threshold в opt-loop (0..1, по умолчанию 0.02)",
    )
    parser.add_argument(
        "--inputs",
        type=int,
        default=24,
        help="единое число входов slcmp для всех попыток (0..10000, по умолчанию 24)",
    )
    parser.add_argument(
        "--seed",
        type=int,
        default=1,
        help="единый seed входов slcmp для всех попыток (по умолчанию 1)",
    )
    parser.add_argument(
        "--cases",
        default=None,
        help="единый файл кейсов --cases для всех попыток",
    )
    parser.add_argument(
        "--compiler-sldiff",
        action="store_true",
        help="проброс --compiler-sldiff в opt-loop",
    )
    parser.add_argument(
        "--bounds-check",
        action="store_true",
        help="проброс --bounds-check в opt-loop",
    )
    parser.add_argument(
        "--metric",
        choices=["auto", "instructions", "wall"],
        default="auto",
        help="проброс --metric в opt-loop (по умолчанию auto)",
    )
    parser.add_argument(
        "--min-wall-ms",
        type=float,
        default=30.0,
        help="проброс --min-wall-ms (>= 0, по умолчанию 30.0)",
    )
    parser.add_argument(
        "--max-spread",
        type=float,
        default=0.10,
        help="проброс --max-spread (>= 0, по умолчанию 0.10)",
    )
    parser.add_argument(
        "--noise-factor",
        type=float,
        default=2.0,
        help="проброс --noise-factor (>= 0, по умолчанию 2.0)",
    )
    parser.add_argument(
        "--timeout-ms",
        type=int,
        default=5000,
        help="проброс --timeout-ms (1..600000, по умолчанию 5000)",
    )
    parser.add_argument(
        "--run-cwd",
        default=None,
        help="проброс --run-cwd (рабочий каталог запуска ELF при замере)",
    )
    return parser


def main(argv: list[str]) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)

    # --- Валидация CLI целиком до создания run_dir (ошибки — код 2, без следов) ---
    explicit = [str(item) for item in list(args.paths) + list(args.candidates)]
    source_kind = None
    source_count = 0
    if explicit:
        source_count += 1
        source_kind = "list"
    if args.candidate_dir is not None:
        source_count += 1
        source_kind = "candidate_dir"
    if args.generator is not None:
        source_count += 1
        source_kind = "generator"
    if source_count == 0:
        return usage_error(
            "нужен источник кандидатов: явный список, --candidate-dir или --generator"
        )
    if source_count > 1:
        return usage_error(
            "источники кандидатов взаимоисключающи: укажите ровно один из "
            "списка файлов, --candidate-dir, --generator"
        )

    baseline_path = Path(args.baseline)
    if not baseline_path.is_file():
        return usage_error(f"нет файла --baseline: {args.baseline}")
    baseline_abs = str(baseline_path.resolve())
    try:
        baseline_bytes = baseline_path.read_bytes()
    except OSError as error:
        return usage_error(f"--baseline не читается: {error}")
    baseline_sha = hashlib.sha256(baseline_bytes).hexdigest()

    queue: list[str] | None = None
    candidate_dir_abs = None
    if source_kind == "list":
        queue = []
        for item in explicit:
            path = Path(item)
            if not path.is_file():
                return usage_error(f"нет файла кандидата: {item}")
            queue.append(str(path.resolve()))
    elif source_kind == "candidate_dir":
        cand_dir = Path(args.candidate_dir)
        if not cand_dir.is_dir():
            return usage_error(f"нет каталога --candidate-dir: {args.candidate_dir}")
        names = sorted(
            name
            for name in os.listdir(cand_dir)
            if name.endswith(".sl") and (cand_dir / name).is_file()
        )
        if not names:
            return usage_error(f"в --candidate-dir нет *.sl: {args.candidate_dir}")
        candidate_dir_abs = str(cand_dir.resolve())
        queue = [str((cand_dir / name).resolve()) for name in names]
    else:  # generator
        if not args.generator.strip():
            return usage_error("пустая команда --generator")

    cases_abs = None
    if args.cases is not None:
        cases_path = Path(args.cases)
        if not cases_path.is_file():
            return usage_error(f"нет файла --cases: {args.cases}")
        cases_abs = str(cases_path.resolve())

    if args.max_iters < 1:
        return usage_error("--max-iters должно быть >= 1")
    if not is_finite(args.time_budget_s) or args.time_budget_s < 0.0:
        return usage_error("--time-budget-s должно быть конечным числом >= 0")
    if not is_finite(args.per_attempt_timeout_s) or args.per_attempt_timeout_s <= 0.0:
        return usage_error("--per-attempt-timeout-s должно быть конечным числом > 0")
    if not is_finite(args.gen_timeout_s) or args.gen_timeout_s <= 0.0:
        return usage_error("--gen-timeout-s должно быть конечным числом > 0")
    if args.runs < 1:
        return usage_error("--runs должно быть >= 1")
    if not is_finite(args.threshold) or not (0.0 <= args.threshold <= 1.0):
        return usage_error("--threshold должно быть в 0..1")
    if not (0 <= args.inputs <= 10000):
        return usage_error("--inputs должно быть в 0..10000")
    if not (1 <= args.timeout_ms <= 600000):
        return usage_error("--timeout-ms должно быть в 1..600000")
    if not is_finite(args.min_wall_ms) or args.min_wall_ms < 0.0:
        return usage_error("--min-wall-ms должно быть >= 0")
    if not is_finite(args.max_spread) or args.max_spread < 0.0:
        return usage_error("--max-spread должно быть >= 0")
    if not is_finite(args.noise_factor) or args.noise_factor < 0.0:
        return usage_error("--noise-factor должно быть >= 0")

    opt_loop_path = Path(args.opt_loop).resolve()
    if not opt_loop_path.is_file():
        return usage_error(f"нет скрипта --opt-loop: {args.opt_loop}")

    if args.run_cwd is not None and not Path(args.run_cwd).is_dir():
        return usage_error(f"нет каталога --run-cwd: {args.run_cwd}")

    run_dir_arg = (
        args.run_dir if args.run_dir is not None else f"opt-driver-runs/run-{os.getpid()}"
    )
    run_dir = Path(os.path.abspath(run_dir_arg))
    if run_dir.exists() and not run_dir.is_dir():
        return usage_error(f"--run-dir существует и не каталог: {run_dir_arg}")

    gen_seed = args.gen_seed if args.gen_seed is not None else args.seed

    options = {
        "baseline": baseline_abs,
        "baseline_sha256": baseline_sha,
        "candidates": queue if source_kind != "generator" else None,
        "candidate_dir": candidate_dir_abs,
        "generator": args.generator,
        "source_kind": source_kind,
        "max_iters": args.max_iters,
        "time_budget_s": args.time_budget_s,
        "per_attempt_timeout_s": args.per_attempt_timeout_s,
        "gen_timeout_s": args.gen_timeout_s,
        "gen_seed": gen_seed,
        "seed": args.seed,
        "inputs": args.inputs,
        "cases": cases_abs,
        "runs": args.runs,
        "cpu": args.cpu,
        "threshold": args.threshold,
        "metric": args.metric,
        "min_wall_ms": args.min_wall_ms,
        "max_spread": args.max_spread,
        "noise_factor": args.noise_factor,
        "timeout_ms": args.timeout_ms,
        "compiler_sldiff": bool(args.compiler_sldiff),
        "bounds_check": bool(args.bounds_check),
        "sandyc": args.sandyc,
        "slcmp": args.slcmp,
        "opt_loop": str(opt_loop_path),
        "run_cwd": args.run_cwd,
        "run_dir": str(run_dir),
    }

    # --- Создание run_dir и журнала (только после успешной валидации CLI) ---
    run_dir.mkdir(parents=True, exist_ok=True)
    attempts_root = run_dir / "attempts"
    attempts_root.mkdir(parents=True, exist_ok=True)
    best_sl_path = run_dir / "best.sl"
    if best_sl_path.exists():
        try:
            best_sl_path.unlink()
        except OSError:
            pass
    journal_path = run_dir / "journal.jsonl"
    journal_file = open(journal_path, "a", encoding="utf-8")

    def journal_write(obj: dict) -> None:
        journal_file.write(json.dumps(obj, ensure_ascii=False) + "\n")
        journal_file.flush()

    start_record = {
        "event": "start",
        "kind": EVENT_KIND,
        "schema_version": SCHEMA_VERSION,
        "baseline": baseline_abs,
        "baseline_sha256": baseline_sha,
        "source_kind": source_kind,
        "planned_max_iters": args.max_iters,
        "options": options,
    }
    journal_write(start_record)

    attempts: list[dict] = []
    counts: dict[str, int] = {}
    seen: dict[str, int] = {}
    evaluated = 0
    stop_reason = "candidates_exhausted"
    started = time.monotonic()

    queue_total = len(queue) if queue is not None else None

    try:
        while True:
            if queue is not None and queue_total is not None:
                if len(attempts) >= queue_total:
                    stop_reason = "candidates_exhausted"
                    break
                if len(attempts) >= args.max_iters:
                    stop_reason = "max_iters"
                    break
            else:
                if len(attempts) >= args.max_iters:
                    stop_reason = "max_iters"
                    break
            if time.monotonic() - started >= args.time_budget_s:
                stop_reason = "time_budget"
                break

            attempt_no = len(attempts) + 1
            attempt_started = time.monotonic()
            attempt_dir = attempts_root / f"attempt-{attempt_no:04d}"
            attempt_dir.mkdir(parents=True, exist_ok=True)
            archive_sl = attempt_dir / "candidate.sl"
            archive_rel = f"attempts/attempt-{attempt_no:04d}/candidate.sl"
            report_path = attempt_dir / "opt-loop-report.json"
            repro_dir = attempt_dir / "repro"

            decision = None
            opt_reason = None
            violation = None
            duplicate_of = None
            improvement = None
            speedup = None
            opt_exit_code = None
            source_sha = None
            report_path_field = None
            archive_field = None
            opt_out = archive_sl

            data: bytes | None = None
            source_path: Path | None = None

            if source_kind == "generator":
                source_path = opt_out
                gen_seed_iter = gen_seed + attempt_no - 1
                command = substitute_generator(
                    args.generator,
                    out=opt_out,
                    iter_no=attempt_no,
                    run_dir=run_dir,
                    seed=gen_seed_iter,
                )
                env = dict(os.environ)
                env["OPT_ITER"] = str(attempt_no)
                env["OPT_OUT"] = str(opt_out)
                env["OPT_RUN_DIR"] = str(run_dir)
                env["OPT_SEED"] = str(gen_seed_iter)
                gen_rc, _gen_out, _gen_err, gen_timed_out, gen_launch_err = run_group(
                    ["/bin/sh", "-c", command], args.gen_timeout_s, env=env
                )
                if gen_launch_err:
                    decision = "generator_error"
                    opt_reason = "generator_launch_failed"
                elif gen_timed_out:
                    decision = "generator_error"
                    opt_reason = "generator_timeout"
                elif gen_rc != 0:
                    decision = "generator_error"
                    opt_reason = "generator_exit_nonzero"
                elif not opt_out.is_file():
                    decision = "generator_error"
                    opt_reason = "generator_missing_output"
                else:
                    try:
                        data = opt_out.read_bytes()
                    except OSError:
                        decision = "generator_error"
                        opt_reason = "generator_output_unreadable"
                    else:
                        if len(data) == 0:
                            decision = "generator_error"
                            opt_reason = "generator_empty_output"
                        else:
                            archive_field = archive_rel
            else:
                source_path = Path(queue[len(attempts)])
                try:
                    data = source_path.read_bytes()
                except OSError:
                    decision = "gate_failed"
                    opt_reason = "source_read_error"
                else:
                    try:
                        shutil.copyfile(source_path, archive_sl)
                    except OSError:
                        pass
                    else:
                        archive_field = archive_rel

            if source_path is not None and data is not None and decision is None:
                source_sha = hashlib.sha256(data).hexdigest()
                if source_sha == baseline_sha:
                    duplicate_of = "baseline"
                elif source_sha in seen:
                    duplicate_of = f"attempt-{seen[source_sha]:04d}"
                if duplicate_of is not None:
                    decision = "skipped_duplicate"
                else:
                    seen[source_sha] = attempt_no
                    cmd = [
                        str(opt_loop_path),
                        str(source_path),
                        baseline_abs,
                        "--out",
                        str(report_path),
                        "--repro-dir",
                        str(repro_dir),
                        "--runs",
                        str(args.runs),
                        "--threshold",
                        str(args.threshold),
                        "--inputs",
                        str(args.inputs),
                        "--seed",
                        str(args.seed),
                        "--metric",
                        args.metric,
                        "--min-wall-ms",
                        str(args.min_wall_ms),
                        "--max-spread",
                        str(args.max_spread),
                        "--noise-factor",
                        str(args.noise_factor),
                        "--timeout-ms",
                        str(args.timeout_ms),
                    ]
                    if cases_abs is not None:
                        cmd += ["--cases", cases_abs]
                    if args.compiler_sldiff:
                        cmd.append("--compiler-sldiff")
                    if args.bounds_check:
                        cmd.append("--bounds-check")
                    if args.sandyc is not None:
                        cmd += ["--sandyc", args.sandyc]
                    if args.slcmp is not None:
                        cmd += ["--slcmp", args.slcmp]
                    if args.cpu is not None:
                        cmd += ["--cpu", args.cpu]
                    if args.run_cwd is not None:
                        cmd += ["--run-cwd", args.run_cwd]
                    evaluated += 1
                    (
                        rc,
                        _out_text,
                        _err_text,
                        timed_out,
                        launch_err,
                    ) = run_group(cmd, args.per_attempt_timeout_s)
                    if launch_err:
                        decision = "gate_failed"
                        opt_reason = "opt_loop_launch_failed"
                    else:
                        if timed_out:
                            report_obj, report_err = None, None
                        else:
                            report_obj, report_err = read_report(report_path)
                        (
                            decision,
                            opt_reason,
                            violation,
                            improvement,
                            speedup,
                        ) = classify_opt_loop(rc, report_obj, timed_out, report_err)
                        if timed_out:
                            opt_exit_code = None
                        else:
                            opt_exit_code = rc
                    if report_path.is_file():
                        report_path_field = str(report_path)

            elapsed_ms = int(round((time.monotonic() - attempt_started) * 1000))
            record = {
                "event": "attempt",
                "attempt": attempt_no,
                "source_kind": source_kind,
                "source_path": str(source_path) if source_path is not None else None,
                "source_sha256": source_sha,
                "decision": decision,
                "opt_exit_code": opt_exit_code,
                "opt_reason": opt_reason,
                "duplicate_of": duplicate_of,
                "violation": violation,
                "improvement": improvement,
                "speedup": speedup,
                "elapsed_ms": elapsed_ms,
                "report_path": report_path_field,
                "archive_path": archive_field,
            }
            counts[decision] = counts.get(decision, 0) + 1
            attempts.append(record)
            journal_write(record)
    finally:
        journal_file.flush()

    best = None
    accepted = [rec for rec in attempts if rec["decision"] == "accepted"]
    if accepted:
        best_rec = accepted[0]
        for rec in accepted[1:]:
            if rec["improvement"] is not None and (
                best_rec["improvement"] is None or rec["improvement"] > best_rec["improvement"]
            ):
                best_rec = rec
        archive_source = (
            run_dir / best_rec["archive_path"]
            if best_rec.get("archive_path")
            else Path(best_rec["source_path"])
        )
        try:
            shutil.copyfile(archive_source, best_sl_path)
        except OSError as error:
            journal_file.close()
            print(
                f"opt-driver: error: не удалось записать best.sl: {error}",
                file=sys.stderr,
            )
            return EXIT_USAGE
        best = {
            "attempt": best_rec["attempt"],
            "source_sha256": best_rec["source_sha256"],
            "improvement": best_rec["improvement"],
            "speedup": best_rec["speedup"],
            "candidate_path": best_rec["source_path"],
            "best_sl_path": str(best_sl_path),
        }

    sorted_counts = dict(sorted(counts.items()))
    selection = {
        "rule": "max_improvement_then_earliest",
        "best_attempt": best["attempt"] if best is not None else None,
        "best_improvement": best["improvement"] if best is not None else None,
        "best_source_sha256": best["source_sha256"] if best is not None else None,
    }
    found_winner = best is not None
    report = {
        "schema_version": SCHEMA_VERSION,
        "kind": KIND,
        "status": "ok",
        "stop_reason": stop_reason,
        "full_equivalence": False,
        "equivalence_basis": "tested_inputs",
        "baseline": baseline_abs,
        "baseline_sha256": baseline_sha,
        "source_kind": source_kind,
        "options": options,
        "planned_max_iters": args.max_iters,
        "items_processed": len(attempts),
        "evaluated": evaluated,
        "counts": sorted_counts,
        "found_winner": found_winner,
        "best": best,
        "selection": selection,
        "attempts": attempts,
        "journal": str(journal_path),
    }
    finish_record = {
        "event": "finish",
        "status": "ok",
        "stop_reason": stop_reason,
        "items_processed": len(attempts),
        "evaluated": evaluated,
        "counts": sorted_counts,
        "found_winner": found_winner,
        "best": best,
    }
    journal_write(finish_record)
    journal_file.close()

    report_path_top = run_dir / "report.json"
    report_path_top.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(
        f"opt-driver: status=ok stop_reason={stop_reason} "
        f"items={len(attempts)} found_winner={'true' if found_winner else 'false'} "
        f"report={report_path_top}"
    )
    return EXIT_OK


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except KeyboardInterrupt:
        sys.exit(EXIT_INTERRUPT)
