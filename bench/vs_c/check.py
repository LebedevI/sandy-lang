#!/usr/bin/env python3
"""Регрессионный гейт стенда vs_c: кодоген не должен стать хуже.

Сравнивает инструкции и такты с эталоном baseline.json:
  * инструкции выросли больше чем на 3 %  -> провал;
  * такты выросли больше чем на 5 %       -> провал.

Почему инструкции важнее: `perf stat -e instructions` не зависит от фоновой
нагрузки, а время зависит (Firefox/konsole дают +15 %). Такты — второй сигнал,
на них видно, выиграла ли перестановка инструкций без изменения их числа.

Каждое событие снимается ОТДЕЛЬНЫМ запуском perf: на этой машине при запросе
нескольких событий сразу счётчики мультиплексируются (406 млн вместо 1.2 млрд
инструкций на том же бинарнике).

    python3 check.py                 # проверить против baseline.json
    python3 check.py --write-baseline  # зафиксировать текущие цифры как эталон
"""
import json
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
CORE = "2"
REPEAT = 5
MAX_INSTR_GROWTH = 1.03
MAX_CYCLES_GROWTH = 1.05
BENCH = ["b1_int", "b2_dot", "b3_collatz"]


def perf(exe: str, event: str) -> int:
    cmd = ["perf", "stat", "-e", event, "taskset", "-c", CORE, "./" + exe]
    vals = []
    for _ in range(REPEAT):
        p = subprocess.run(cmd, capture_output=True, text=True, cwd=HERE)
        m = re.search(r"([\d\u202f\u00a0 ]+)\s+" + event, p.stderr)
        if not m:
            sys.exit(f"perf не вернул {event} для {exe}:\n{p.stderr}")
        vals.append(int(m.group(1).replace("\u202f", "").replace("\u00a0", "").replace(" ", "")))
    return min(vals)


def measure() -> dict:
    out = {}
    for b in BENCH:
        exe = b + "_sandy"
        if not os.path.exists(os.path.join(HERE, exe)):
            sys.exit(f"нет {exe}: сначала ./build.sh")
        out[b] = {"instr": perf(exe, "instructions"), "cycles": perf(exe, "cycles")}
        print(f"{b:12s} инструкции {out[b]['instr']:>13,} такты {out[b]['cycles']:>13,}")
    return out


def main() -> int:
    cur = measure()
    base_path = os.path.join(HERE, "baseline.json")
    if "--write-baseline" in sys.argv:
        with open(base_path, "w") as f:
            json.dump(cur, f, indent=1)
        print(f"эталон записан: {base_path}")
        return 0
    with open(base_path) as f:
        base = json.load(f)
    bad = []
    for b in BENCH:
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
    sys.exit(main())
