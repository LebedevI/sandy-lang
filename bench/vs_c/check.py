#!/usr/bin/env python3
"""Регрессионный гейт стенда vs_c (core и extended).

Core (`--suite core`, по умолчанию) — прежнее поведение этапа 41:
сравнивает инструкции и такты всех 7 бенчмарков с плоским baseline.json
(min из 5 запусков `perf stat`, отдельное событие за запуск):
  * инструкции выросли больше чем на 3 %  -> провал;
  * такты выросли больше чем на 5 %       -> провал;
формат baseline.json и CLI core не меняются.

Extended (`--suite extended`) — этап 64, E64-02:
  * baseline имеет явную схему (`schema_version: 1`, `suite: "extended"`,
    условия/число samples, медианы и spread instructions/cycles по x1–x9;
    для x9_syscall дополнительно wall_ms median/spread и эталонный stdout);
  * `--baseline PATH` обязателен (неявное создание repo-файла
    extended_baseline.json запрещено), `--write-baseline` пишет только по
    явному PATH;
  * instructions — первичный критерий (порог 1.03x по медиане), cycles —
    вторичный (1.05x). Начальная серия — 5 samples; если spread cycles выше
    10 %, делается ОДИН повторный замер 15 samples и только затем verdict.
    Шумная серия никогда не подтверждает регрессию: если ratio в допуске —
    `ok_noisy`/warning; если ratio выше порога при spread > 10 % после retry —
    `inconclusive`, общий `VERDICT: INCONCLUSIVE` и код 2 (подтверждённая
    регрессия в любой метрике имеет приоритет: FAIL/1);
  * для x9_syscall дополнительный noise-aware wall-гейт (порог 1.15x по
    медиане wall_ms, тот же один retry при spread > 10 %): wall учитывает
    время ядра (syscall), которое не видно в user instructions/cycles;
    при каждом wall-замере проверяются rc=0 и точное совпадение stdout с
    baseline, шумный wall с превышением порога тоже даёт INCONCLUSIVE/2;
  * baseline с недостоверным spread (cycles > 10 % или x9 wall_ms > 10 %,
    в том числе после retry) запрещён: `--write-baseline` возвращает 2 и не
    создаёт файл, `load_extended_baseline` отклоняет такой JSON кодом 2;
  * коды: 0 — pass, 1 — подтверждённая регрессия, 2 — отсутствие baseline,
    недостоверный baseline, INCONCLUSIVE, обязательных метрик или ошибка
    использования/замера.

Каждое событие снимается ОТДЕЛЬНЫМ запуском perf: на этой машине при запросе
нескольких событий сразу счётчики мультиплексируются (406 млн вместо 1.2 млрд
инструкций на том же бинарнике).

    python3 check.py                   # core: проверить против baseline.json
    python3 check.py --write-baseline  # core: зафиксировать текущие цифры
    python3 check.py --suite extended --baseline /tmp/ext.json --write-baseline
    python3 check.py --suite extended --baseline /tmp/ext.json
"""
from __future__ import annotations

import argparse
import datetime
import json
import os
import pathlib
import re
import shutil
import statistics
import subprocess
import sys
import time

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import spec  # noqa: E402

REPEAT = 5
MAX_INSTR_GROWTH = 1.03
MAX_CYCLES_GROWTH = 1.05

# Параметры extended-гейта (этап 64, E64-02).
EXT_REPEAT = 5
EXT_RETRY_REPEAT = 15
CYCLES_SPREAD_RETRY_PCT = 10.0
WALL_SPREAD_RETRY_PCT = 10.0
X9_WALL_BENCH = "x9_syscall"
X9_WALL_GROWTH = 1.15
BASELINE_SCHEMA_VERSION = 1


class GateError(Exception):
    """Ошибка замера/валидации extended-гейта (код возврата 2)."""


def perf(exe: str, event: str, core: str) -> int:
    """Core: строгий min из REPEAT запусков (прежнее поведение этапа 41)."""
    cmd = ["perf", "stat", "-e", event, "taskset", "-c", core, "./" + exe]
    vals = []
    for _ in range(REPEAT):
        p = subprocess.run(cmd, capture_output=True, text=True, cwd=HERE)
        if p.returncode != 0:
            sys.exit(f"check: perf {event} для {exe} завершился с кодом {p.returncode}:\n{p.stderr}")
        m = re.search(r"([\d\u202f\u00a0 ]+)\s+" + re.escape(event), p.stderr)
        if not m:
            sys.exit(f"check: perf не вернул {event} для {exe}:\n{p.stderr}")
        vals.append(
            int(m.group(1).replace("\u202f", "").replace("\u00a0", "").replace(" ", ""))
        )
    return min(vals)


def perf_works(core: str) -> bool:
    try:
        p = subprocess.run(
            ["perf", "stat", "-e", "instructions", "taskset", "-c", core, "/bin/true"],
            capture_output=True,
            text=True,
            timeout=15,
        )
    except (OSError, subprocess.TimeoutExpired):
        return False
    return p.returncode == 0 and "instructions" in p.stderr


def measure(core: str, suite: str = "core") -> dict:
    """Core-замер (min из REPEAT), формат прежнего check.py."""
    out = {}
    for b in spec.suite_benches(suite):
        exe = spec.exe_name(b, "sandy")
        if not (HERE / exe).exists():
            sys.exit(f"check: нет {exe}: сначала ./build.sh --suite {suite}")
        out[b] = {"instr": perf(exe, "instructions", core), "cycles": perf(exe, "cycles", core)}
        print(f"{b:12s} инструкции {out[b]['instr']:>13,} такты {out[b]['cycles']:>13,}")
    return out


# ---------------------------------------------------------------------------
# Extended: серии samples, spread, retry и baseline явной схемы
# ---------------------------------------------------------------------------


def pin_prefix(core: str | None) -> list[str]:
    if core is None:
        return []
    return ["taskset", "-c", str(core)]


def summarize_samples(samples: list[float] | list[int]) -> dict:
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


def parse_perf_count(stderr: str, event: str) -> int | None:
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


def perf_value_once(exe: str, event: str, core: str | None) -> int:
    cmd = ["perf", "stat", "-e", event, *pin_prefix(core), "./" + exe]
    try:
        proc = subprocess.run(cmd, cwd=HERE, capture_output=True, text=True, timeout=120)
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise GateError(f"check: perf {event} для {exe}: {exc}") from exc
    if proc.returncode != 0:
        raise GateError(
            f"check: perf {event} для {exe} завершился с кодом {proc.returncode}: "
            f"{' '.join(proc.stderr.strip().split())[:300]}"
        )
    low = proc.stderr.lower()
    if "<not supported>" in low or "not supported" in low:
        raise GateError(
            f"check: perf {event} для {exe}: <not supported>: "
            f"{' '.join(proc.stderr.strip().split())[:300]}"
        )
    val = parse_perf_count(proc.stderr, event)
    if val is None:
        raise GateError(
            f"check: perf не вернул числовое {event} для {exe}: "
            f"{' '.join(proc.stderr.strip().split())[:300]}"
        )
    return val


def measure_perf_series(
    exe: str, event: str, core: str | None, samples: int
) -> dict:
    vals = [perf_value_once(exe, event, core) for _ in range(samples)]
    return summarize_samples(vals)


def measure_wall_series(exe: str, core: str | None, samples: int) -> tuple[dict, str]:
    vals: list[float] = []
    outputs: set[str] = set()
    cmd = [*pin_prefix(core), "./" + exe]
    for _ in range(samples):
        start = time.perf_counter_ns()
        try:
            proc = subprocess.run(cmd, cwd=HERE, capture_output=True, text=True)
        except OSError as exc:
            raise GateError(f"check: {exe}: запуск не удался: {exc}") from exc
        elapsed_ms = (time.perf_counter_ns() - start) / 1e6
        if proc.returncode != 0:
            raise GateError(
                f"check: {exe}: rc={proc.returncode} (ожидался 0), stderr: "
                f"{' '.join(proc.stderr.strip().split())[:200]}"
            )
        outputs.add(proc.stdout)
        vals.append(round(elapsed_ms, 3))
    if len(outputs) != 1:
        raise GateError(f"check: {exe}: stdout различается между запусками")
    return summarize_samples(vals), outputs.pop()


def measure_extended_metrics(
    bench: str, core: str | None, samples: int, want_wall: bool
) -> dict:
    exe = spec.exe_name(bench, "sandy")
    if not (HERE / exe).exists():
        raise GateError(f"check: нет {exe}: сначала ./build.sh --suite extended")
    instr = measure_perf_series(exe, "instructions", core, samples)
    cycles = measure_perf_series(exe, "cycles", core, samples)
    wall = None
    output = None
    if want_wall:
        wall, output = measure_wall_series(exe, core, samples)
    return {
        "instr": instr,
        "cycles": cycles,
        "wall_ms": wall,
        "output": output,
    }


def measure_extended_with_retry(bench: str, core: str | None) -> dict:
    """Начальная серия и не более одного retry с большим числом samples."""
    want_wall = bench == X9_WALL_BENCH
    initial = measure_extended_metrics(bench, core, EXT_REPEAT, want_wall)
    reasons: list[str] = []
    if initial["cycles"]["spread_pct"] > CYCLES_SPREAD_RETRY_PCT:
        reasons.append(
            f"cycles_spread={initial['cycles']['spread_pct']:.3f}%>{CYCLES_SPREAD_RETRY_PCT:.1f}%"
        )
    if want_wall and initial["wall_ms"]["spread_pct"] > WALL_SPREAD_RETRY_PCT:
        reasons.append(
            f"wall_spread={initial['wall_ms']['spread_pct']:.3f}%>{WALL_SPREAD_RETRY_PCT:.1f}%"
        )
    retry = None
    final = initial
    if reasons:
        retry_metrics = measure_extended_metrics(bench, core, EXT_RETRY_REPEAT, want_wall)
        retry = {
            "samples": EXT_RETRY_REPEAT,
            "reasons": reasons,
            **retry_metrics,
        }
        final = retry_metrics
    return {
        "bench": bench,
        "initial": initial,
        "retry": retry,
        "final": final,
        "want_wall": want_wall,
    }


def baseline_stats(stats: dict) -> dict:
    return {
        "median": stats["median"],
        "min": stats["min"],
        "max": stats["max"],
        "spread_pct": stats["spread_pct"],
        "n_samples": len(stats["samples"]),
        "samples": stats["samples"],
    }


def host_info() -> dict:
    model = "неизвестно"
    try:
        text = pathlib.Path("/proc/cpuinfo").read_text(encoding="utf-8", errors="replace")
        for line in text.splitlines():
            if line.startswith("model name"):
                model = line.split(":", 1)[1].strip()
                break
    except OSError:
        pass
    return {
        "cpu_model": model,
        "kernel": f"{os.uname().sysname} {os.uname().release}",
        "hostname": os.uname().nodename,
    }


def baseline_spread_problems(benches: dict) -> list[str]:
    """Недостоверный baseline: cycles spread > 10% или x9 wall spread > 10%."""
    problems: list[str] = []
    for bench in spec.EXTENDED_BENCHES:
        entry = benches.get(bench)
        if not isinstance(entry, dict):
            continue
        cycles = entry.get("cycles")
        if (
            isinstance(cycles, dict)
            and isinstance(cycles.get("spread_pct"), (int, float))
            and not isinstance(cycles.get("spread_pct"), bool)
            and cycles["spread_pct"] > CYCLES_SPREAD_RETRY_PCT
        ):
            problems.append(
                f"{bench}.cycles.spread_pct={cycles['spread_pct']:.3f}% "
                f"> {CYCLES_SPREAD_RETRY_PCT:.1f}%"
            )
        if bench == X9_WALL_BENCH:
            wall = entry.get("wall_ms")
            if (
                isinstance(wall, dict)
                and isinstance(wall.get("spread_pct"), (int, float))
                and not isinstance(wall.get("spread_pct"), bool)
                and wall["spread_pct"] > WALL_SPREAD_RETRY_PCT
            ):
                problems.append(
                    f"{bench}.wall_ms.spread_pct={wall['spread_pct']:.3f}% "
                    f"> {WALL_SPREAD_RETRY_PCT:.1f}%"
                )
    return problems


def build_extended_baseline(core: str) -> dict:
    benchmarks: dict = {}
    for bench in spec.EXTENDED_BENCHES:
        measured = measure_extended_with_retry(bench, core)
        final = measured["final"]
        retry = measured["retry"]
        entry = {
            "instr": baseline_stats(final["instr"]),
            "cycles": baseline_stats(final["cycles"]),
            "retried": retry is not None,
            "retry_reasons": retry["reasons"] if retry else [],
        }
        if measured["want_wall"]:
            entry["wall_ms"] = baseline_stats(final["wall_ms"])
            entry["output"] = final["output"]
        benchmarks[bench] = entry
        extra = ""
        if measured["want_wall"]:
            extra = (
                f" wall={final['wall_ms']['median']:.3f}ms"
                f"±{final['wall_ms']['spread_pct']:.1f}%"
            )
        print(
            f"baseline {bench}: instr={final['instr']['median']} "
            f"±{final['instr']['spread_pct']:.1f}% cycles={final['cycles']['median']} "
            f"±{final['cycles']['spread_pct']:.1f}%{extra} "
            f"retried={'yes' if retry else 'no'}"
        )
    problems = baseline_spread_problems(benchmarks)
    if problems:
        raise GateError(
            "check: недостоверный extended baseline (spread выше порога): "
            + "; ".join(problems)
            + f"; допустимый spread <= {CYCLES_SPREAD_RETRY_PCT:.1f}%; baseline не записан"
        )
    return {
        "schema_version": BASELINE_SCHEMA_VERSION,
        "suite": "extended",
        "created_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
        "host": host_info(),
        "conditions": {
            "core": core,
            "taskset": core is not None and bool(shutil.which("taskset")),
            "samples": EXT_REPEAT,
            "retry_samples": EXT_RETRY_REPEAT,
            "cycles_spread_retry_pct": CYCLES_SPREAD_RETRY_PCT,
            "wall_spread_retry_pct": WALL_SPREAD_RETRY_PCT,
            "max_instr_growth": MAX_INSTR_GROWTH,
            "max_cycles_growth": MAX_CYCLES_GROWTH,
            "x9_wall_max_growth": X9_WALL_GROWTH,
            "events": ["instructions", "cycles"],
            "wall_bench": X9_WALL_BENCH,
            "wall_note": (
                "wall_ms captures kernel time (syscalls) not counted in user "
                "instructions/cycles; x9 stdout and rc are validated"
            ),
            "retry_policy": (
                "one retry with retry_samples if cycles or x9 wall spread exceeds "
                "spread limit; noisy series never confirms regression; noisy with "
                "ratio over limit -> INCONCLUSIVE (exit 2), confirmed regression -> FAIL (exit 1)"
            ),
            "noisy_over_threshold_verdict": (
                "INCONCLUSIVE (exit 2); confirmed regression in any metric has priority FAIL (exit 1)"
            ),
            "baseline_quality_limit_pct": CYCLES_SPREAD_RETRY_PCT,
        },
        "benchmarks": benchmarks,
    }


def _check_stat_entry(bench: str, key: str, entry: object) -> None:
    if not isinstance(entry, dict):
        raise GateError(f"check: в extended baseline нет {bench}.{key}")
    for field in ("median", "spread_pct"):
        value = entry.get(field)
        if not isinstance(value, (int, float)) or isinstance(value, bool):
            raise GateError(f"check: в extended baseline {bench}.{key}.{field} не число")
    if entry["median"] <= 0:
        raise GateError(f"check: в extended baseline {bench}.{key}.median <= 0")
    if entry["spread_pct"] < 0:
        raise GateError(f"check: в extended baseline {bench}.{key}.spread_pct < 0")


def load_extended_baseline(path: pathlib.Path) -> dict:
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except OSError as exc:
        raise GateError(f"check: не удалось прочитать baseline {path}: {exc}") from exc
    except json.JSONDecodeError as exc:
        raise GateError(f"check: baseline {path} не JSON: {exc}") from exc
    if not isinstance(data, dict):
        raise GateError(f"check: baseline {path} должен быть JSON-объектом")
    if data.get("schema_version") != BASELINE_SCHEMA_VERSION:
        raise GateError(
            f"check: неподдерживаемый schema_version={data.get('schema_version')!r} "
            f"(ожидался {BASELINE_SCHEMA_VERSION})"
        )
    if data.get("suite") != "extended":
        raise GateError(f"check: baseline suite={data.get('suite')!r} (ожидался 'extended')")
    if not isinstance(data.get("conditions"), dict):
        raise GateError("check: в extended baseline нет объекта conditions")
    benches = data.get("benchmarks")
    if not isinstance(benches, dict):
        raise GateError("check: в extended baseline нет объекта benchmarks")
    for bench in spec.EXTENDED_BENCHES:
        entry = benches.get(bench)
        if not isinstance(entry, dict):
            raise GateError(f"check: в extended baseline нет {bench}")
        _check_stat_entry(bench, "instr", entry.get("instr"))
        _check_stat_entry(bench, "cycles", entry.get("cycles"))
        if bench == X9_WALL_BENCH:
            _check_stat_entry(bench, "wall_ms", entry.get("wall_ms"))
            if not isinstance(entry.get("output"), str):
                raise GateError(f"check: в extended baseline нет {bench}.output")
    problems = baseline_spread_problems(benches)
    if problems:
        raise GateError(
            "check: недостоверный extended baseline (spread выше порога): "
            + "; ".join(problems)
            + f"; допустимый spread <= {CYCLES_SPREAD_RETRY_PCT:.1f}%; "
            "пересоздайте baseline на тихой машине"
        )
    return data


def evaluate_extended_gate(
    baseline: dict,
    measurements: dict,
) -> tuple[int, list[str]]:
    """Сравнить измерения с baseline; вернуть (код, строки отчёта)."""
    base_benches = baseline["benchmarks"]
    failures: list[str] = []
    inconclusive: list[str] = []
    warnings: list[str] = []
    lines: list[str] = []

    for bench in spec.EXTENDED_BENCHES:
        measured = measurements[bench]
        initial = measured["initial"]
        retry = measured["retry"]
        final = measured["final"]
        base_b = base_benches[bench]

        b_instr = base_b["instr"]["median"]
        fin_instr = final["instr"]
        instr_ratio = fin_instr["median"] / b_instr
        instr_bad = instr_ratio > MAX_INSTR_GROWTH
        instr_verdict = "fail" if instr_bad else "ok"
        instr_reason = (
            f"ratio {instr_ratio:.3f}x "
            f"{'>' if instr_bad else '<='} {MAX_INSTR_GROWTH:.3f}x"
        )
        if instr_bad:
            failures.append(
                f"{bench}.instr: {b_instr} -> {fin_instr['median']} "
                f"({instr_ratio:.3f}x > {MAX_INSTR_GROWTH:.3f}x)"
            )

        b_cyc = base_b["cycles"]["median"]
        init_cyc = initial["cycles"]
        fin_cyc = final["cycles"]
        init_cyc_ratio = init_cyc["median"] / b_cyc
        cyc_ratio = fin_cyc["median"] / b_cyc
        if fin_cyc["spread_pct"] > CYCLES_SPREAD_RETRY_PCT:
            if cyc_ratio > MAX_CYCLES_GROWTH:
                cyc_verdict = "inconclusive"
                cyc_reason = (
                    f"noisy_over_threshold: spread {fin_cyc['spread_pct']:.3f}% > "
                    f"{CYCLES_SPREAD_RETRY_PCT:.1f}% after {'retry' if retry else 'initial'} "
                    f"and ratio {cyc_ratio:.3f}x > {MAX_CYCLES_GROWTH:.3f}x; "
                    "noisy series cannot confirm regression, verdict inconclusive"
                )
                inconclusive.append(
                    f"{bench}.cycles: noisy spread {fin_cyc['spread_pct']:.3f}% "
                    f"and ratio {cyc_ratio:.3f}x > {MAX_CYCLES_GROWTH:.3f}x"
                )
            else:
                cyc_verdict = "ok_noisy"
                cyc_reason = (
                    f"noisy_within_limit: spread {fin_cyc['spread_pct']:.3f}% > "
                    f"{CYCLES_SPREAD_RETRY_PCT:.1f}% "
                    f"after {'retry' if retry else 'initial'}, ratio {cyc_ratio:.3f}x "
                    f"<= {MAX_CYCLES_GROWTH:.3f}x; regression not confirmed"
                )
                warnings.append(
                    f"{bench}.cycles: noisy spread {fin_cyc['spread_pct']:.3f}%"
                )
        elif cyc_ratio > MAX_CYCLES_GROWTH:
            cyc_verdict = "fail"
            cyc_reason = f"ratio {cyc_ratio:.3f}x > {MAX_CYCLES_GROWTH:.3f}x, spread within limit"
            failures.append(
                f"{bench}.cycles: {b_cyc} -> {fin_cyc['median']} "
                f"({cyc_ratio:.3f}x > {MAX_CYCLES_GROWTH:.3f}x)"
            )
        else:
            cyc_verdict = "ok"
            cyc_reason = (
                f"ratio {cyc_ratio:.3f}x <= {MAX_CYCLES_GROWTH:.3f}x, "
                f"spread {fin_cyc['spread_pct']:.3f}% <= {CYCLES_SPREAD_RETRY_PCT:.1f}%"
            )

        if retry:
            retry_desc = (
                f"yes({retry['samples']} samples; trigger={';'.join(retry['reasons'])})"
            )
        else:
            retry_desc = "no"
        lines.append(f"{bench}: retry={retry_desc}")
        lines.append(
            f"  instr: base={b_instr} initial={initial['instr']['median']} "
            f"final={fin_instr['median']} (n={len(fin_instr['samples'])}) "
            f"ratio={instr_ratio:.3f}x spread={fin_instr['spread_pct']:.3f}% "
            f"limit={MAX_INSTR_GROWTH:.3f}x verdict={instr_verdict} reason={instr_reason}"
        )
        lines.append(
            f"  cycles: base={b_cyc} initial_median={init_cyc['median']} "
            f"initial_spread={init_cyc['spread_pct']:.3f}% initial_ratio={init_cyc_ratio:.3f}x "
            f"retry={'yes' if retry else 'no'} final_median={fin_cyc['median']} "
            f"final_spread={fin_cyc['spread_pct']:.3f}% (n={len(fin_cyc['samples'])}) "
            f"ratio={cyc_ratio:.3f}x limit={MAX_CYCLES_GROWTH:.3f}x "
            f"spread_limit={CYCLES_SPREAD_RETRY_PCT:.1f}% verdict={cyc_verdict} reason={cyc_reason}"
        )

        if measured["want_wall"]:
            if final.get("output") != base_b["output"]:
                raise GateError(
                    f"check: {bench}: stdout не совпал с baseline (rc=0, вывод изменён)"
                )
            b_wall = base_b["wall_ms"]["median"]
            init_wall = initial["wall_ms"]
            fin_wall = final["wall_ms"]
            init_wall_ratio = init_wall["median"] / b_wall
            wall_ratio = fin_wall["median"] / b_wall
            if fin_wall["spread_pct"] > WALL_SPREAD_RETRY_PCT:
                if wall_ratio > X9_WALL_GROWTH:
                    wall_verdict = "inconclusive"
                    wall_reason = (
                        f"noisy_over_threshold: spread {fin_wall['spread_pct']:.3f}% > "
                        f"{WALL_SPREAD_RETRY_PCT:.1f}% after {'retry' if retry else 'initial'} "
                        f"and ratio {wall_ratio:.3f}x > {X9_WALL_GROWTH:.3f}x; "
                        "noisy series cannot confirm regression, verdict inconclusive"
                    )
                    inconclusive.append(
                        f"{bench}.wall_ms: noisy spread {fin_wall['spread_pct']:.3f}% "
                        f"and ratio {wall_ratio:.3f}x > {X9_WALL_GROWTH:.3f}x"
                    )
                else:
                    wall_verdict = "ok_noisy"
                    wall_reason = (
                        f"noisy_within_limit: spread {fin_wall['spread_pct']:.3f}% > "
                        f"{WALL_SPREAD_RETRY_PCT:.1f}% after {'retry' if retry else 'initial'}, "
                        f"ratio {wall_ratio:.3f}x <= {X9_WALL_GROWTH:.3f}x; "
                        "regression not confirmed"
                    )
                    warnings.append(
                        f"{bench}.wall_ms: noisy spread {fin_wall['spread_pct']:.3f}%"
                    )
            elif wall_ratio > X9_WALL_GROWTH:
                wall_verdict = "fail"
                wall_reason = (
                    f"ratio {wall_ratio:.3f}x > {X9_WALL_GROWTH:.3f}x, spread within limit"
                )
                failures.append(
                    f"{bench}.wall_ms: {b_wall}ms -> {fin_wall['median']}ms "
                    f"({wall_ratio:.3f}x > {X9_WALL_GROWTH:.3f}x)"
                )
            else:
                wall_verdict = "ok"
                wall_reason = (
                    f"ratio {wall_ratio:.3f}x <= {X9_WALL_GROWTH:.3f}x, "
                    f"spread {fin_wall['spread_pct']:.3f}% <= {WALL_SPREAD_RETRY_PCT:.1f}%"
                )
            lines.append(
                f"  wall_ms: base={b_wall}ms initial_median={init_wall['median']}ms "
                f"initial_spread={init_wall['spread_pct']:.3f}% initial_ratio={init_wall_ratio:.3f}x "
                f"retry={'yes' if retry else 'no'} final_median={fin_wall['median']}ms "
                f"final_spread={fin_wall['spread_pct']:.3f}% (n={len(fin_wall['samples'])}) "
                f"ratio={wall_ratio:.3f}x limit={X9_WALL_GROWTH:.3f}x "
                f"spread_limit={WALL_SPREAD_RETRY_PCT:.1f}% verdict={wall_verdict} "
                f"reason={wall_reason} rc=0 stdout=valid"
            )

    if failures:
        lines.append("VERDICT: FAIL reason=" + "; ".join(failures))
        return 1, lines
    if inconclusive:
        lines.append("VERDICT: INCONCLUSIVE reason=" + "; ".join(inconclusive))
        return 2, lines
    if warnings:
        lines.append(
            "VERDICT: PASS reason=confirmed metrics within limits; warnings=" + "; ".join(warnings)
        )
    else:
        lines.append("VERDICT: PASS reason=all confirmed metrics within limits")
    return 0, lines


def run_extended_gate(args: argparse.Namespace, base_path: pathlib.Path) -> int:
    baseline = load_extended_baseline(base_path)
    if not perf_works(args.core):
        print(
            "check: perf stat недоступен (или taskset не работает) — гейт по "
            "инструкциям/тактам невозможен; используйте run_bench.py --no-perf",
            file=sys.stderr,
        )
        return 2
    measurements: dict = {}
    for bench in spec.EXTENDED_BENCHES:
        measurements[bench] = measure_extended_with_retry(bench, args.core)
    code, lines = evaluate_extended_gate(baseline, measurements)
    for line in lines:
        print(line)
    return code


def main(argv: list[str]) -> int:
    p = argparse.ArgumentParser(description="Регрессионный гейт bench/vs_c")
    p.add_argument("--core", default="2", help="ядро для taskset (по умолчанию 2)")
    p.add_argument("--write-baseline", action="store_true", help="записать baseline.json")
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
            "путь к baseline: для extended обязателен (никогда не создаётся "
            "неявно), для core по умолчанию baseline.json"
        ),
    )
    args = p.parse_args(argv)

    if args.suite == "extended":
        if not args.baseline:
            print(
                "check: для --suite extended требуется явный --baseline PATH "
                "(неявное создание extended_baseline.json запрещено)",
                file=sys.stderr,
            )
            return 2
        base_path = pathlib.Path(args.baseline).expanduser()
        if args.write_baseline:
            if not perf_works(args.core):
                print(
                    "check: perf stat недоступен (или taskset не работает) — "
                    "запись extended baseline невозможна",
                    file=sys.stderr,
                )
                return 2
            try:
                data = build_extended_baseline(args.core)
            except GateError as exc:
                print(str(exc), file=sys.stderr)
                return 2
            base_path.parent.mkdir(parents=True, exist_ok=True)
            base_path.write_text(
                json.dumps(data, ensure_ascii=False, indent=1) + "\n", encoding="utf-8"
            )
            print(f"эталон extended записан: {base_path}")
            return 0
        if not base_path.exists():
            print(
                f"check: расширенный baseline не найден ({base_path}); "
                "измерения не сравнивались",
                file=sys.stderr,
            )
            return 2
        try:
            return run_extended_gate(args, base_path)
        except GateError as exc:
            print(str(exc), file=sys.stderr)
            return 2

    # ---- core: прежнее поведение и формат baseline.json ----
    if not perf_works(args.core):
        print(
            "check: perf stat недоступен (или taskset не работает) — гейт по "
            "инструкциям/тактам невозможен; используйте run_bench.py --no-perf",
            file=sys.stderr,
        )
        return 2

    cur = measure(args.core, "core")
    base_path = pathlib.Path(args.baseline) if args.baseline else HERE / "baseline.json"
    if args.write_baseline:
        base_path.write_text(json.dumps(cur, indent=1) + "\n", encoding="utf-8")
        print(f"эталон записан: {base_path}")
        return 0

    base = json.loads(base_path.read_text(encoding="utf-8"))
    bad = []
    for b in spec.BENCHES:
        if b not in base:
            print(f"check: в baseline.json нет {b}; перезапишите --write-baseline")
            return 2
        for key, limit in (("instr", MAX_INSTR_GROWTH), ("cycles", MAX_CYCLES_GROWTH)):
            was, now = base[b][key], cur[b][key]
            rel = now / was
            verdict = "ok" if rel <= limit else "РЕГРЕССИЯ"
            print(f"{b:12s} {key:6s} {was:>13,} -> {now:>13,}  {rel:5.3f}x  {verdict}")
            if rel > limit:
                bad.append(f"{b}.{key}: {was} -> {now} ({rel:.3f}x > {limit})")
    if bad:
        print("\nПРОВАЛ:")
        for x in bad:
            print("  " + x)
        return 1
    print("\nвсе бенчмарки в пределах допуска")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
