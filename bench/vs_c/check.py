#!/usr/bin/env python3
"""Регрессионный гейт стенда vs_c: кодоген не должен стать хуже (этап 41).

Сравнивает инструкции и такты всех 7 бенчмарков с эталоном baseline.json:
  * инструкции выросли больше чем на 3 %  -> провал;
  * такты выросли больше чем на 5 %       -> провал.

Почему инструкции важнее: `perf stat -e instructions` не зависит от фоновой
нагрузки, а время зависит (Firefox/konsole дают +15 %). Такты — второй сигнал,
на них видно, выиграла ли перестановка инструкций без изменения их числа.

Каждое событие снимается ОТДЕЛЬНЫМ запуском perf: на этой машине при запросе
нескольких событий сразу счётчики мультиплексируются (406 млн вместо 1.2 млрд
инструкций на том же бинарнике).

    python3 check.py                   # проверить против baseline.json
    python3 check.py --write-baseline  # зафиксировать текущие цифры как эталон

Без доступного perf гейт не может работать: код 2 с понятным сообщением
(в run_all.py гейт тогда пропускается с предупреждением).
"""
from __future__ import annotations

import argparse
import json
import os
import pathlib
import re
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import spec  # noqa: E402

REPEAT = 5
MAX_INSTR_GROWTH = 1.03
MAX_CYCLES_GROWTH = 1.05


def perf(exe: str, event: str, core: str) -> int:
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


def measure(core: str, suite: str) -> dict:
    out = {}
    for b in spec.suite_benches(suite):
        exe = spec.exe_name(b, "sandy")
        if not (HERE / exe).exists():
            sys.exit(f"check: нет {exe}: сначала ./build.sh --suite {suite}")
        out[b] = {"instr": perf(exe, "instructions", core), "cycles": perf(exe, "cycles", core)}
        print(f"{b:12s} инструкции {out[b]['instr']:>13,} такты {out[b]['cycles']:>13,}")
    return out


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
        help="путь к baseline (по умолчанию baseline.json / extended_baseline.json)",
    )
    args = p.parse_args(argv)

    if not perf_works(args.core):
        print(
            "check: perf stat недоступен (или taskset не работает) — гейт по "
            "инструкциям/тактам невозможен; используйте run_bench.py --no-perf",
            file=sys.stderr,
        )
        return 2

    cur = measure(args.core, args.suite)
    default_base = "extended_baseline.json" if args.suite == "extended" else "baseline.json"
    base_path = pathlib.Path(args.baseline) if args.baseline else HERE / default_base
    if args.write_baseline:
        base_path.write_text(json.dumps(cur, indent=1) + "\n", encoding="utf-8")
        print(f"эталон записан: {base_path}")
        return 0

    if args.suite == "extended" and not base_path.exists():
        print(
            f"check: расширенный baseline не найден ({base_path}); "
            "измерения не сравнивались (E64-02)"
        )
        return 2

    base = json.loads(base_path.read_text(encoding="utf-8"))
    bad = []
    for b in spec.suite_benches(args.suite):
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
