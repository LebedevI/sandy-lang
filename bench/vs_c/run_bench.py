#!/usr/bin/env python3
"""Замер b1–b7 (core) и x1–x9 (extended): SandyLang против C (gcc).

Для каждой пары (бенчмарк, вариант) измеряются раздельно:
  * время компиляции (медиана/min/max из --compile-repeat прогонов),
  * размер ELF,
  * время исполнения и пиковая память (RSS = пиковый VmHWM цели из
    /proc/<pid>/status после exec; запасной вариант — ru_maxrss из wait4) —
    --repeat запусков с привязкой к ядру (`taskset -c <core>`) через fork/exec,
  * инструкции и такты — обязательные `perf stat` по ОДНОМУ событию за запуск
    (на этой машине при запросе нескольких событий сразу счётчики
    мультиплексируются и занижаются в разы); при недоступном perf — поля null
    и явная пометка; ошибка обязательного события остаётся фатальной,
  * дополнительные события (`--extra-perf-events`, для --suite extended по
    умолчанию branch-misses, cache-misses, page-faults; для core пусто) — тоже
    по одному событию за запуск; недоступность, `<not supported>`, ошибка или
    нечисловой вывод дают `null` и причину в `extra_perf_status`/`meta`, не
    роняя замер.
Для каждой метрики сохраняются samples, median, min, max и spread_pct
=(max-min)/median*100. Вывод всех вариантов сверяется с эталонным (`c_O2`,
а если его нет в выбранных — с первым): побайтово, для b6_dot_f64 — с
относительным допуском 1e-12 (--vec-reduce меняет порядок сложения float).

Пишутся results.json (core) или extended_results.json (extended) и
соответствующий REPORT.md (таблицы).

    python3 run_bench.py --bench b1_int --variants sandy,c_O2 --repeat 3
    python3 run_bench.py --no-perf --out results.json --report REPORT.md
    python3 run_bench.py --suite extended --extra-perf-events branch-misses,page-faults
"""
from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
import pathlib
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(HERE))
import spec  # noqa: E402


def parse_args(argv: list[str]) -> argparse.Namespace:
    p = argparse.ArgumentParser(description="Замер бенчмарков bench/vs_c")
    p.add_argument("--bench", default="", help="бенчмарки через запятую (по умолчанию все)")
    p.add_argument("--variants", default="", help="варианты через запятую (по умолчанию все)")
    p.add_argument(
        "--suite",
        choices=sorted(spec.SUITES),
        default="core",
        help="набор бенчмарков: core (b1–b7) или extended (x1–x9); по умолчанию core",
    )
    p.add_argument("--repeat", type=int, default=7, help="повторов исполнения (по умолчанию 7)")
    p.add_argument(
        "--compile-repeat",
        type=int,
        default=5,
        help="повторов компиляции для медианы (по умолчанию 5)",
    )
    p.add_argument("--core", default="2", help="ядро для taskset (по умолчанию 2)")
    p.add_argument("--sandyc", default=spec.DEFAULT_SANDYC, help="путь к sandyc")
    p.add_argument("--no-perf", action="store_true", help="не использовать perf stat")
    p.add_argument(
        "--extra-perf-events",
        default=None,
        help=(
            "необязательные события perf через запятую; по умолчанию для "
            "extended: branch-misses,cache-misses,page-faults, для core: пусто"
        ),
    )
    p.add_argument("--out", default="", help="JSON с результатами (по умолчанию по набору)")
    p.add_argument("--report", default="", help="Markdown-отчёт (по умолчанию по набору)")
    p.add_argument("--timeout", type=float, default=60.0, help="таймаут одного запуска, с")
    return p.parse_args(argv)


def summarize(samples: list[float] | list[int]) -> dict:
    """Медиана/min/max/разброс в процентах от медианы."""
    ordered = sorted(samples)
    median = statistics.median(ordered)
    mn, mx = ordered[0], ordered[-1]
    spread = (mx - mn) / median * 100.0 if median else 0.0
    return {
        "median": median,
        "min": mn,
        "max": mx,
        "spread_pct": round(spread, 3),
        "samples": ordered,
    }


def run_direct(argv: list[str], cwd: pathlib.Path, timeout: float, name_hint: str | None = None):
    """Запуск дочернего процесса с возвратом stdout/stderr/rc/времени/ru_maxrss."""
    if not os.path.exists("/bin/true"):
        raise RuntimeError("нет /bin/true для проверки окружения")
    out_f = tempfile.TemporaryFile()
    err_f = tempfile.TemporaryFile()
    sys.stdout.flush()
    sys.stderr.flush()
    start = time.perf_counter_ns()
    pid = os.fork()
    if pid == 0:  # дочерний процесс: только exec, без возврата в Python
        try:
            os.chdir(cwd)
            os.dup2(out_f.fileno(), 1)
            os.dup2(err_f.fileno(), 2)
            os.execvp(argv[0], argv)
        finally:
            os._exit(127)
    timed_out = False
    deadline = time.monotonic() + timeout
    vmhwm_kb = 0
    while True:
        wpid, status, ru = os.wait4(pid, os.WNOHANG)
        if wpid == pid:
            break
        if time.monotonic() > deadline:
            timed_out = True
            try:
                os.kill(pid, 9)
            except ProcessLookupError:
                pass
            _, status, ru = os.wait4(pid, 0)
            break
        # Пиковая память цели: VmHWM из /proc/<pid>/status считается после
        # exec (у wait4/ru_maxrss baseline наследует RSS Python-родителя,
        # поэтому пробы до exec отбрасываются по имени процесса).
        try:
            with open(f"/proc/{pid}/status", encoding="utf-8", errors="replace") as f:
                proc_name = None
                hwm = None
                for line in f:
                    if line.startswith("Name:"):
                        proc_name = line.split(":", 1)[1].strip()
                    elif line.startswith("VmHWM:"):
                        hwm = int(line.split()[1])
                        break
            # имя процесса в /proc/<pid>/status (comm) обрезается до 15 байт
            expected_name = name_hint[:15] if name_hint is not None else None
            if hwm is not None and (expected_name is None or proc_name == expected_name):
                vmhwm_kb = max(vmhwm_kb, hwm)
        except (FileNotFoundError, ProcessLookupError, ValueError):
            pass
        time.sleep(0.001)
    elapsed_ns = time.perf_counter_ns() - start
    out_f.seek(0)
    err_f.seek(0)
    stdout = out_f.read().decode("utf-8", "replace")
    stderr = err_f.read().decode("utf-8", "replace")
    out_f.close()
    err_f.close()
    if timed_out:
        rc = -9
    else:
        rc = os.waitstatus_to_exitcode(status)
    return {
        "stdout": stdout,
        "stderr": stderr,
        "rc": rc,
        "elapsed_ns": elapsed_ns,
        "maxrss_kb": vmhwm_kb if vmhwm_kb else ru.ru_maxrss,
    }


def pin_prefix(core: str | None) -> list[str]:
    if core is None:
        return []
    return ["taskset", "-c", str(core)]


def perf_count(exe: str, event: str, core: str | None) -> int:
    cmd = ["perf", "stat", "-e", event, *pin_prefix(core), "./" + exe]
    proc = subprocess.run(cmd, cwd=HERE, capture_output=True, text=True)
    if proc.returncode != 0:
        raise RuntimeError(
            f"perf {event} для {exe} завершился с кодом {proc.returncode}:\n{proc.stderr}"
        )
    m = re.search(r"([\d\u202f\u00a0 ]+)\s+" + re.escape(event), proc.stderr)
    if not m:
        raise RuntimeError(f"perf не вернул {event} для {exe}:\n{proc.stderr}")
    return int(
        m.group(1)
        .replace("\u202f", "")
        .replace("\u00a0", "")
        .replace(" ", "")
    )



def parse_perf_count(stderr: str, event: str) -> int | None:
    """Число из строки `perf stat` для события; None при ошибке/нечисловом выводе."""
    pat = re.compile(
        r"^\s*([0-9][0-9\u202f\u00a0 ,]*)\s+"
        + re.escape(event)
        + r"(?::[A-Za-z0-9_]+)?\s*$"
    )
    for line in stderr.splitlines():
        m = pat.match(line)
        if not m:
            continue
        raw = (
            m.group(1)
            .replace("\u202f", "")
            .replace("\u00a0", "")
            .replace(",", "")
            .replace(" ", "")
        )
        if raw.isdigit():
            return int(raw)
        return None
    return None


def describe_perf_error(stderr: str, rc: int | None = None) -> str:
    text = " ".join(stderr.strip().split())
    low = text.lower()
    if "<not supported>" in low or "not supported" in low:
        return f"<not supported>: {text[:240]}"
    if rc is not None:
        return f"perf rc={rc}: {text[:240]}"
    return f"нечисловой/отсутствующий вывод perf: {text[:240]}"


def perf_optional_probe(event: str, core: str | None) -> tuple[bool, str | None]:
    """Проверка доступности необязательного события на /bin/true."""
    if not shutil.which("perf"):
        return False, "perf не найден"
    cmd = ["perf", "stat", "-e", event, *pin_prefix(core), "/bin/true"]
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=15)
    except (OSError, subprocess.TimeoutExpired) as exc:
        return False, f"perf: {exc}"
    if proc.returncode != 0:
        return False, describe_perf_error(proc.stderr, proc.returncode)
    val = parse_perf_count(proc.stderr, event)
    if val is None:
        return False, describe_perf_error(proc.stderr)
    return True, None


def perf_optional_samples(
    exe: str, event: str, core: str | None, repeat: int
) -> tuple[dict | None, str | None]:
    """Серия необязательного события; ошибка -> (None, причина), не исключение."""
    vals: list[int] = []
    cmd = ["perf", "stat", "-e", event, *pin_prefix(core), "./" + exe]
    for _ in range(repeat):
        try:
            proc = subprocess.run(cmd, cwd=HERE, capture_output=True, text=True)
        except OSError as exc:
            return None, f"perf: {exc}"
        if proc.returncode != 0:
            return None, describe_perf_error(proc.stderr, proc.returncode)
        val = parse_perf_count(proc.stderr, event)
        if val is None:
            return None, describe_perf_error(proc.stderr)
        vals.append(val)
    return summarize(vals), None


def perf_available(core: str | None) -> bool:
    if not shutil.which("perf"):
        return False
    cmd = ["perf", "stat", "-e", "instructions", *pin_prefix(core), "/bin/true"]
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=15)
        proc_ok = proc.returncode == 0
    except (OSError, subprocess.TimeoutExpired):
        return False
    return proc_ok and bool(re.search(r"instructions", proc.stderr))


def cpu_info() -> tuple[str, list[str]]:
    model = "неизвестно"
    flags: list[str] = []
    try:
        text = pathlib.Path("/proc/cpuinfo").read_text(encoding="utf-8", errors="replace")
        for line in text.splitlines():
            if line.startswith("model name") and model == "неизвестно":
                model = line.split(":", 1)[1].strip()
            elif line.startswith("flags") and not flags:
                flags = line.split(":", 1)[1].split()
            if model != "неизвестно" and flags:
                break
    except OSError:
        pass
    relevant = [
        f for f in flags if f in {"avx", "avx2", "fma", "bmi1", "bmi2", "avx512f", "aes", "sse4_2"}
    ]
    return model, sorted(relevant)


def git_info() -> dict:
    def git(*args: str) -> str:
        try:
            return subprocess.run(
                ["git", "-C", str(ROOT), *args],
                capture_output=True,
                text=True,
                timeout=10,
            ).stdout.strip()
        except (OSError, subprocess.TimeoutExpired):
            return ""

    return {
        "rev": git("rev-parse", "--short", "HEAD") or None,
        "dirty": bool(git("status", "--porcelain")),
    }


def first_line(cmd: list[str]) -> str | None:
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=15)
    except (OSError, subprocess.TimeoutExpired):
        return None
    text = (proc.stdout + proc.stderr).strip()
    return text.splitlines()[0] if text else None


def file_sha256(path: str) -> str | None:
    try:
        h = hashlib.sha256()
        with open(path, "rb") as f:
            for chunk in iter(lambda: f.read(1 << 20), b""):
                h.update(chunk)
        return h.hexdigest()[:16]
    except OSError:
        return None


def tool_versions(sandyc: str) -> dict:
    return {
        "sandyc": first_line([sandyc, "-h"]),
        "sandyc_sha256_16": file_sha256(sandyc),
        "gcc": first_line(["gcc", "--version"]),
        "nasm": first_line(["nasm", "-v"]),
        "perf": first_line(["perf", "--version"]),
        "python": sys.version.split()[0],
    }


def compile_samples(
    bench: str,
    variant: str,
    sandyc: str,
    compile_repeat: int,
) -> dict:
    cmd = spec.compile_cmd(bench, variant, sandyc)
    samples_ms: list[float] = []
    last_err = ""
    for _ in range(compile_repeat):
        start = time.perf_counter_ns()
        proc = subprocess.run(cmd, cwd=HERE, capture_output=True, text=True)
        elapsed_ms = (time.perf_counter_ns() - start) / 1e6
        if proc.returncode != 0:
            last_err = proc.stdout + proc.stderr
            raise RuntimeError(
                f"компиляция {bench}/{variant} не удалась: {' '.join(spec.display_cmd(cmd, sandyc))}\n{last_err}"
            )
        samples_ms.append(round(elapsed_ms, 3))
    stats = summarize(samples_ms)
    stats["median"] = round(stats["median"], 3)
    stats["min"] = round(stats["min"], 3)
    stats["max"] = round(stats["max"], 3)
    return {
        "cmd": spec.display_cmd(cmd, sandyc),
        "repeat": compile_repeat,
        "ms": stats,
    }


def outputs_match(bench: str, got: str, ref: str) -> tuple[bool, str]:
    if got == ref:
        return True, "exact"
    if bench == "b6_dot_f64":
        try:
            g, r = float(got), float(ref)
        except ValueError:
            return False, "mismatch"
        if abs(g - r) <= 1e-12 * max(1.0, abs(r)):
            return True, "tolerance_1e-12"
    return False, "mismatch"


def measure_variant(
    bench: str,
    variant: str,
    args: argparse.Namespace,
    core: str | None,
    use_perf: bool,
    extra_events: list[str],
    extra_probe: dict,
) -> dict:
    exe = spec.exe_name(bench, variant)
    exe_path = HERE / exe
    if not exe_path.exists():
        raise RuntimeError(f"нет {exe_path}: сначала ./build.sh (или python3 build.py)")

    compile_info = compile_samples(bench, variant, args.sandyc, args.compile_repeat)

    wall_ms: list[float] = []
    rss_kb: list[float] = []
    instr: list[int] = []
    cycles: list[int] = []
    outputs: set[str] = set()
    run_cmd = [*pin_prefix(core), "./" + exe]
    rc = 0

    for _ in range(args.repeat):
        res = run_direct(run_cmd, HERE, args.timeout, name_hint=exe)
        rc = res["rc"]
        if rc != 0:
            raise RuntimeError(
                f"{exe}: код {rc}, stderr:\n{res['stderr']}"
            )
        wall_ms.append(round(res["elapsed_ns"] / 1e6, 3))
        rss_kb.append(res["maxrss_kb"])
        outputs.add(res["stdout"])

    if len(outputs) != 1:
        raise RuntimeError(f"{exe}: stdout различается между повторами: {sorted(outputs)!r}")
    output = outputs.pop()

    if use_perf:
        for _ in range(args.repeat):
            instr.append(perf_count(exe, "instructions", core))
            cycles.append(perf_count(exe, "cycles", core))

    extra_perf: dict = {}
    extra_perf_status: dict = {}
    for event in extra_events:
        if not use_perf:
            extra_perf[event] = None
            extra_perf_status[event] = {
                "ok": False,
                "reason": "perf недоступен или отключён (--no-perf)",
            }
        elif not extra_probe.get(event, {}).get("available", False):
            extra_perf[event] = None
            extra_perf_status[event] = {
                "ok": False,
                "reason": extra_probe.get(event, {}).get("reason") or "недоступно",
            }
        else:
            stats, reason = perf_optional_samples(exe, event, core, args.repeat)
            extra_perf[event] = stats
            extra_perf_status[event] = {"ok": stats is not None, "reason": reason}

    wall_stats = summarize(wall_ms)
    rss_stats = summarize(rss_kb)
    instr_stats = summarize(instr) if instr else None
    cycles_stats = summarize(cycles) if cycles else None
    ipc = None
    if instr_stats and cycles_stats and cycles_stats["median"]:
        ipc = round(instr_stats["median"] / cycles_stats["median"], 3)

    return {
        "exe": exe,
        "elf_bytes": exe_path.stat().st_size,
        "compile": compile_info,
        "run_cmd": run_cmd,
        "repeat": args.repeat,
        "rc": rc,
        "output": output,
        "wall_ms": wall_stats,
        "rss_kb": rss_stats,
        "instr": instr_stats,
        "cycles": cycles_stats,
        "extra_perf": extra_perf,
        "extra_perf_status": extra_perf_status,
        "ipc": ipc,
        "output_ok": True,
        "output_mode": "exact",
    }


def fmt_stat(stats: dict | None, unit: str = "", digits: int = 1) -> str:
    if stats is None:
        return "— (perf недоступен)"
    med = stats["median"]
    mn = stats["min"]
    mx = stats["max"]
    spread = stats["spread_pct"]

    def num(x: float) -> str:
        if digits == 0:
            return f"{x:.0f}"
        return f"{x:.{digits}f}"

    suffix = f" {unit}" if unit else ""
    return f"{num(med)} [{num(mn)}..{num(mx)}]{suffix} ±{spread:.1f}%"


def render_report(results: dict) -> str:
    meta = results["meta"]
    suite = meta.get("suite", "core")
    lines: list[str] = []
    if suite == "extended":
        lines.append("# SandyLang против C — расширенный отчёт стенда `bench/vs_c` (этап 64)")
        lines.append("")
        lines.append(
            "Сгенерировано `bench/vs_c/run_bench.py --suite extended`; "
            "полные данные — в `extended_results.json`."
        )
    else:
        lines.append("# SandyLang против C — отчёт стенда `bench/vs_c`")
        lines.append("")
        lines.append("Сгенерировано `bench/vs_c/run_bench.py` (этап 41); полные данные — в `results.json`.")
    lines.append("")
    lines.append("## Условия запуска")
    lines.append("")
    lines.append(f"* дата (UTC): {meta['date_utc']}; git: `{meta['git']['rev']}`"
                 f"{' (грязное дерево)' if meta['git']['dirty'] else ''}")
    lines.append(f"* CPU: {meta['cpu']['model']}; флаги: {', '.join(meta['cpu']['flags'])}")
    lines.append(f"* ядро: {meta['kernel']}; привязка: "
                 f"{'taskset -c ' + str(meta['core']) if meta['taskset'] else 'нет taskset'}")
    lines.append(f"* повторов исполнения: {meta['repeat']}; повторов компиляции: "
                 f"{meta['compile_repeat']}; таймаут запуска: {meta['timeout_s']} с")
    extra_events = meta.get("extra_perf_events", [])
    if extra_events:
        availability = meta.get("extra_perf_availability", {})
        parts = []
        for ev in extra_events:
            info = availability.get(ev, {})
            if info.get("available"):
                parts.append(f"{ev}: ok")
            else:
                parts.append(f"{ev}: null ({info.get('reason') or 'недоступно'})")
        lines.append("* доп. события perf (необязательные, null при ошибке): " + "; ".join(parts))
    tools = meta["tools"]
    lines.append(
        "* инструменты: "
        f"sandyc: {tools['sandyc']} (sha256 {tools['sandyc_sha256_16']}); "
        f"gcc: {tools['gcc']}; nasm: {tools['nasm']}; "
        f"perf: {tools['perf']} ({'доступен' if meta['perf_available'] else 'недоступен'})"
    )
    checks = results["checks"]
    if suite == "extended":
        lines.append(
            f"* проверка вывода: все варианты сверены с `{checks['reference_variant']}` "
            f"(побайтово, без float-допусков) — "
            f"**{'OK' if checks['output_ok'] else 'ЕСТЬ РАСХОЖДЕНИЯ'}**"
        )
        lines.append(
            "* одна команда воспроизведения: `python3 bench/vs_c/run_all.py --suite extended`"
        )
    else:
        lines.append(
            f"* проверка вывода: все варианты сверены с `{checks['reference_variant']}` "
            f"(побайтово; для `b6_dot_f64` допуск 1e-12) — "
            f"**{'OK' if checks['output_ok'] else 'ЕСТЬ РАСХОЖДЕНИЯ'}**"
        )
        lines.append("* одна команда воспроизведения: `python3 bench/vs_c/run_all.py`")
    lines.append("")
    for bench, variants in results["benchmarks"].items():
        lines.append(f"## {bench} — {spec.DESCRIPTIONS.get(bench, '')}")
        lines.append("")
        first = next(iter(variants.values()))
        lines.append(f"Запуск: `{' '.join(first['run_cmd'])}`; вывод: `{first['output'].strip()}`")
        lines.append("")
        extra_events = meta.get("extra_perf_events", [])
        header = (
            "| вариант | команда компиляции | ELF, Б | компиляция, мс | время, мс | "
            "инструкции | такты | IPC | RSS, КБ | вывод |"
        )
        sep = "|---|---|---:|---|---|---|---|---|---:|---|"
        if extra_events:
            header = header[:-2] + "".join(f" | {ev}" for ev in extra_events) + " |"
            sep = sep[:-1] + "".join("---|" for _ in extra_events)
        lines.append(header)
        lines.append(sep)
        for variant, res in variants.items():
            cmd = " ".join(res["compile"]["cmd"])
            ipc = f"{res['ipc']:.2f}" if res["ipc"] is not None else "—"
            out_cell = res["output_mode"]
            row = (
                f"| `{variant}` | `{cmd}` | {res['elf_bytes']} | "
                f"{fmt_stat(res['compile']['ms'], digits=2)} | "
                f"{fmt_stat(res['wall_ms'], digits=3)} | "
                f"{fmt_stat(res['instr'], digits=0)} | "
                f"{fmt_stat(res['cycles'], digits=0)} | {ipc} | "
                f"{fmt_stat(res['rss_kb'], digits=0)} | {out_cell} |"
            )
            if extra_events:
                extra_cells = []
                for ev in extra_events:
                    stats = (res.get("extra_perf") or {}).get(ev)
                    extra_cells.append(fmt_stat(stats, digits=0) if stats is not None else "—")
                row = row[:-1] + " " + " | ".join(extra_cells) + " |"
            lines.append(row)
        lines.append("")
    lines.append("Формат метрик: медиана [min..max] ± разброс `(max-min)/median·100%`.")
    lines.append("Инструкции и такты — обязательные `perf stat` по одному событию за запуск; при "
                 "недоступном perf они не измеряются. Необязательные события perf также "
                 "снимаются по одному за запуск; null и причина — в JSON (`extra_perf_status`, "
                 "`meta.extra_perf_availability`). Время — настенные часы вокруг запуска; RSS — "
                 "пиковый `VmHWM` цели из `/proc/<pid>/status` (после exec), запасной "
                 "вариант — `ru_maxrss` из `wait4`.")
    lines.append("")
    return "\n".join(lines)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    if args.repeat < 1 or args.compile_repeat < 1:
        sys.exit("run_bench: --repeat и --compile-repeat должны быть >= 1")
    suite_benches = spec.suite_benches(args.suite)
    suite_variants = spec.suite_variants(args.suite)
    benches = [b.strip() for b in args.bench.split(",") if b.strip()] or list(suite_benches)
    variants = (
        [v.strip() for v in args.variants.split(",") if v.strip()] or list(suite_variants)
    )
    for b in benches:
        if b not in suite_benches:
            sys.exit(
                f"run_bench: неизвестный бенчмарк {b} для suite={args.suite}; "
                f"есть: {', '.join(suite_benches)}"
            )
    for v in variants:
        if v not in suite_variants:
            sys.exit(
                f"run_bench: неизвестный вариант {v} для suite={args.suite}; "
                f"есть: {', '.join(suite_variants)}"
            )
    if not args.out:
        args.out = str(HERE / ("extended_results.json" if args.suite == "extended" else "results.json"))
    if not args.report:
        args.report = str(HERE / ("extended_REPORT.md" if args.suite == "extended" else "REPORT.md"))

    sandyc = args.sandyc
    if not os.path.exists(sandyc):
        sys.exit(f"run_bench: нет sandyc {sandyc} (сначала ./build.sh)")

    core: str | None = args.core
    if core is not None and not shutil.which("taskset"):
        print("run_bench: taskset не найден — запуск без привязки к ядру", file=sys.stderr)
        core = None

    use_perf = False
    if args.no_perf:
        print("run_bench: perf отключён (--no-perf)")
    elif perf_available(core):
        use_perf = True
    else:
        print("run_bench: perf недоступен — инструкции/такты не измеряются", file=sys.stderr)

    if args.extra_perf_events is None:
        extra_events = spec.extra_perf_events(args.suite)
    else:
        raw_events = [e.strip() for e in args.extra_perf_events.split(",") if e.strip()]
        seen_events: set[str] = set()
        extra_events = []
        for ev in raw_events:
            if ev not in seen_events:
                seen_events.add(ev)
                extra_events.append(ev)

    extra_probe: dict = {}
    for ev in extra_events:
        if not use_perf:
            extra_probe[ev] = {
                "available": False,
                "reason": "perf недоступен или отключён (--no-perf)",
            }
        else:
            ok, reason = perf_optional_probe(ev, core)
            extra_probe[ev] = {"available": ok, "reason": reason}
            if not ok:
                print(f"run_bench: событие {ev} недоступно: {reason}", file=sys.stderr)

    cpu_model, cpu_flags = cpu_info()
    meta = {
        "date_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
        "git": git_info(),
        "hostname": os.uname().nodename,
        "kernel": f"{os.uname().sysname} {os.uname().release}",
        "cpu": {"model": cpu_model, "flags": cpu_flags},
        "core": core,
        "taskset": core is not None,
        "repeat": args.repeat,
        "compile_repeat": args.compile_repeat,
        "timeout_s": args.timeout,
        "perf_available": use_perf,
        "suite": args.suite,
        "extra_perf_events": extra_events,
        "extra_perf_availability": extra_probe,
        "tools": tool_versions(sandyc),
        "cmdline": {
            "bench": benches,
            "variants": variants,
            "no_perf": args.no_perf,
            "extra_perf_events": extra_events,
        },
    }

    results: dict = {"meta": meta, "benchmarks": {}, "checks": {}}
    check_details: dict = {}
    all_ok = True
    for bench in benches:
        results["benchmarks"][bench] = {}
        for variant in variants:
            print(f"[{bench}/{variant}] ...", flush=True)
            res = measure_variant(bench, variant, args, core, use_perf, extra_events, extra_probe)
            results["benchmarks"][bench][variant] = res

        picked = results["benchmarks"][bench]
        ref_variant = "c_O2" if "c_O2" in picked else next(iter(picked))
        ref_out = picked[ref_variant]["output"]
        details: dict = {}
        for variant, res in picked.items():
            ok, mode = outputs_match(bench, res["output"], ref_out)
            res["output_ok"] = ok
            res["output_mode"] = mode
            details[variant] = {"ok": ok, "mode": mode}
            if not ok:
                all_ok = False
                print(
                    f"run_bench: РАСХОЖДЕНИЕ {bench}/{variant}: "
                    f"{res['output']!r} против {ref_out!r} ({ref_variant})",
                    file=sys.stderr,
                )
        check_details[bench] = {"reference_variant": ref_variant, "variants": details}

    results["checks"] = {
        "reference_variant": "c_O2" if all("c_O2" in results["benchmarks"][b] for b in benches) else "первый выбранный вариант",
        "output_ok": all_ok,
        "details": check_details,
    }

    out_path = pathlib.Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(results, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    report_path = pathlib.Path(args.report)
    report_path.write_text(render_report(results), encoding="utf-8")
    print(f"run_bench: записано {out_path} и {report_path}; вывод: "
          f"{'OK' if all_ok else 'РАСХОЖДЕНИЯ'}")
    return 0 if all_ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
