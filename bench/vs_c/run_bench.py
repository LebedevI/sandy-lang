#!/usr/bin/env python3
"""Замер b1–b7: SandyLang против C (gcc). min из REPEAT прогонов, taskset -c 2.

ВАЖНО: perf на этой машине мультиплексирует счётчики, если запросить больше
двух событий сразу, и тогда инструкции занижаются в разы (проверено: 406 млн
вместо 1.2 млрд на том же бинарнике). Поэтому каждое событие снимается
ОТДЕЛЬНЫМ запуском perf.
"""
import subprocess, re, statistics, json, os

HERE = os.path.dirname(os.path.abspath(__file__))
CORE = "2"
REPEAT = 7
BENCH = ["b1_int", "b2_dot", "b3_collatz", "b4_axpy_f64", "b5_scale_f32",
         "b6_dot_f64", "b7_mask_f32"]
VARIANTS = [("sandy", "{}_sandy"), ("sandy_novec", "{}_sandy_novec"),
            ("c_O2", "{}_c_O2"), ("c_O3", "{}_c_O3"),
            ("c_novec", "{}_c_novec")]


def perf_once(exe, event):
    cmd = ["perf", "stat", "-e", event, "taskset", "-c", CORE, "./" + exe]
    p = subprocess.run(cmd, capture_output=True, text=True, cwd=HERE)
    m = re.search(r"([\d\u202f\u00a0 ]+)\s+" + event, p.stderr)
    val = (int(m.group(1).replace("\u202f", "").replace("\u00a0", "").replace(" ", ""))
           if m else None)
    s = re.search(r"([\d,\.]+) seconds time elapsed", p.stderr)
    sec = float(s.group(1).replace(",", ".")) if s else None
    return val, sec, p.stdout.strip(), p.returncode


results = {}
for b in BENCH:
    results[b] = {}
    for vname, pat in VARIANTS:
        exe = pat.format(b)
        instrs, cycles, secs, outs = [], [], [], set()
        for _ in range(REPEAT):
            v, sec, out, rc = perf_once(exe, "instructions")
            instrs.append(v)
            secs.append(sec)
            outs.add(out)
            c, sec2, _, _ = perf_once(exe, "cycles")
            cycles.append(c)
            secs.append(sec2)
            assert rc == 0, (b, vname, rc)
        assert len(outs) == 1, (b, vname, outs)
        results[b][vname] = {
            "out": outs.pop(),
            "instr": min(instrs),
            "cycles": min(cycles),
            "sec_min": min(secs),
            "sec_med": statistics.median(secs),
            "sec_max": max(secs),
        }
    ref = float(results[b]["c_O2"]["out"])
    for vname, res in results[b].items():
        got = float(res["out"])
        if b == "b6_dot_f64":
            # --vec-reduce реассоциирует суммы float: допуск 1e-12
            assert abs(got - ref) <= 1e-12 * max(1.0, abs(ref)), (b, vname, got, ref)
        else:
            assert res["out"] == results[b]["c_O2"]["out"], (b, vname, res["out"], ref)
    print(json.dumps({b: results[b]}, ensure_ascii=False))

with open(os.path.join(HERE, "results.json"), "w") as f:
    json.dump(results, f, indent=1, ensure_ascii=False)
