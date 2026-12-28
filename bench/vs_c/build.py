#!/usr/bin/env python3
"""Сборка бенчмарков vs_c: 7 программ × 6 вариантов (этап 41).

Команды компиляции берутся из spec.py. `sandyc` — из $SANDYC или
`target/release/sandyc` относительно корня репозитория; при отсутствии
бинарник собирается `cargo build --release`. Абсолютных путей нет.

    ./build.sh                                  # все 7 × 6
    ./build.sh b1_int b3_collatz                # подмножество бенчмарков
    ./build.sh --variants sandy,c_O2 b2_dot     # подмножество вариантов и бенчмарков
"""
from __future__ import annotations

import argparse
import os
import pathlib
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(HERE))
import spec  # noqa: E402


def parse_args(argv: list[str]) -> argparse.Namespace:
    p = argparse.ArgumentParser(description="Сборка бенчмарков bench/vs_c")
    p.add_argument("benches", nargs="*", help="бенчмарки (по умолчанию все)")
    p.add_argument(
        "--suite",
        choices=sorted(spec.SUITES),
        default="core",
        help="набор бенчмарков: core (b1–b7) или extended (x1–x9); по умолчанию core",
    )
    p.add_argument(
        "--variants",
        default="",
        help="варианты через запятую (по умолчанию все варианты выбранного набора)",
    )
    p.add_argument("--sandyc", default=spec.DEFAULT_SANDYC, help="путь к sandyc")
    return p.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    suite_benches = spec.suite_benches(args.suite)
    suite_variants = spec.suite_variants(args.suite)
    benches = args.benches or suite_benches
    variants = [v.strip() for v in args.variants.split(",") if v.strip()] or list(suite_variants)
    for b in benches:
        if b not in suite_benches:
            sys.exit(
                f"build: неизвестный бенчмарк {b} для suite={args.suite}; "
                f"есть: {', '.join(suite_benches)}"
            )
    for v in variants:
        if v not in suite_variants:
            sys.exit(
                f"build: неизвестный вариант {v} для suite={args.suite}; "
                f"есть: {', '.join(suite_variants)}"
            )

    sandyc = args.sandyc
    if not os.path.exists(sandyc):
        print("build: sandyc не найден, собираю cargo build --release", flush=True)
        subprocess.run(
            ["cargo", "build", "--release", "--manifest-path", str(ROOT / "Cargo.toml"), "-q"],
            check=True,
        )
    if not os.path.exists(sandyc):
        sys.exit(f"build: sandyc так и не найден: {sandyc}")

    for b in benches:
        if not (HERE / f"{b}.sl").exists() or not (HERE / f"{b}.c").exists():
            sys.exit(f"build: нет исходников {b}.sl/{b}.c")
        for v in variants:
            cmd = spec.compile_cmd(b, v, sandyc)
            proc = subprocess.run(cmd, cwd=HERE, capture_output=True, text=True)
            if proc.returncode != 0:
                sys.stderr.write(
                    f"build: не собрался {b} ({v}): {' '.join(spec.display_cmd(cmd, sandyc))}\n"
                    f"{proc.stdout}{proc.stderr}"
                )
                return 1
    print(f"build ok: {len(benches)} бенчмарков × {len(variants)} вариантов")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
