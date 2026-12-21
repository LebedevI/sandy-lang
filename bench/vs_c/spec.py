#!/usr/bin/env python3
"""Единое описание бенчмарков и вариантов сборки стенда vs_c (этап 41).

Здесь живёт единственный источник правды о том, какие есть бенчмарки, какими
вариантами они собираются и с какими флагами. `build.py`, `run_bench.py` и
`check.py` берут команды отсюда, поэтому отчёт и фактическая сборка не
расходятся.
"""
from __future__ import annotations

import os

BENCHES = [
    "b1_int",
    "b2_dot",
    "b3_collatz",
    "b4_axpy_f64",
    "b5_scale_f32",
    "b6_dot_f64",
    "b7_mask_f32",
]

# Краткое описание для отчёта (по историческим разделам RESULTS.md).
DESCRIPTIONS = {
    "b1_int": "скалярный целочисленный цикл: 2000 × сумма i² при i < n (n из b1_in.bin)",
    "b2_dot": "скалярное произведение 64K × f32, AVX вручную (524 млн MAC)",
    "b3_collatz": "ветвистый целочисленный код Collatz (~131 млн шагов)",
    "b4_axpy_f64": "векторный axpy f64: 64K элементов × 3000 проходов (автовекторизация)",
    "b5_scale_f32": "векторное масштабирование f32: 128K элементов × 3000 проходов",
    "b6_dot_f64": "скалярное произведение 64K × f64 × 3000 (--vec-reduce)",
    "b7_mask_f32": "clamp f32 по маске: 128K элементов × 3000 проходов",
}

VARIANTS = [
    "sandy",
    "sandy_novec",
    "c_O2",
    "c_O2_sb",
    "c_O3",
    "c_novec",
]

# Какие варианты компилируются в режиме с `--bounds-check` (для справки стенда).
DEFAULT_SANDYC = os.environ.get(
    "SANDYC",
    os.path.join(
        os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))),
        "target",
        "release",
        "sandyc",
    ),
)


def exe_name(bench: str, variant: str) -> str:
    return f"{bench}_{variant}"


def source_path(bench: str, variant: str) -> str:
    """Исходник варианта: .sl для sandy*, .c для gcc-вариантов."""
    if variant.startswith("sandy"):
        return f"{bench}.sl"
    if variant.startswith("c_"):
        return f"{bench}.c"
    raise ValueError(f"неизвестный вариант {variant}")


def compile_cmd(bench: str, variant: str, sandyc: str = DEFAULT_SANDYC) -> list[str]:
    """Команда компиляции варианта (argv без cwd)."""
    out = exe_name(bench, variant)
    src = source_path(bench, variant)
    if variant == "sandy":
        flags = ["--vec-reduce"] if bench == "b6_dot_f64" else []
        return [sandyc, *flags, src, "-o", out]
    if variant == "sandy_novec":
        return [sandyc, "--no-vec", src, "-o", out]
    if variant.startswith("c_"):
        extra: list[str] = []
        if bench == "b2_dot" and variant in ("c_O2", "c_novec"):
            extra = ["-mavx"]  # intrinsics требуют включённого AVX
        if variant == "c_O2":
            flags = ["-O2", *extra]
        elif variant == "c_O2_sb":
            flags = ["-O2", "-march=sandybridge"]
        elif variant == "c_O3":
            flags = ["-O3", "-march=sandybridge"]
        elif variant == "c_novec":
            flags = ["-O2", *extra, "-fno-tree-vectorize"]
        else:
            raise ValueError(f"неизвестный gcc-вариант {variant}")
        return ["gcc", *flags, "-o", out, src]
    raise ValueError(f"неизвестный вариант {variant}")


def display_cmd(argv: list[str], sandyc: str = DEFAULT_SANDYC) -> list[str]:
    """Команда для отчёта: путь к sandyc заменён на `sandyc`."""
    if argv and argv[0] == sandyc:
        return ["sandyc", *argv[1:]]
    return list(argv)


def run_cmd(core: str | None, exe: str) -> list[str]:
    """Команда запуска с привязкой к ядру (taskset, если доступен)."""
    if core is None:
        return ["./" + exe]
    return ["taskset", "-c", str(core), "./" + exe]
