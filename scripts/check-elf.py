#!/usr/bin/env python3
"""Проверка ELF-бинарников SandyLang (этап 40).

Для каждого файла:
  * структура ELF: ELF64, x86-64, статический EXEC без PT_INTERP/PT_DYNAMIC
    и без DT_NEEDED (сборка без libc);
  * ISA: в дизассемблере нет инструкций, запрещённых на Intel Sandy Bridge
    (AVX2, FMA, BMI1/2, AVX-512, VAES/VPCLMULQDQ, 256-битные целочисленные
    операции на ymm, регистровые формы vbroadcastss/vbroadcastsd).

Использование: scripts/check-elf.py FILE [FILE ...]
Коды возврата: 0 — нарушений нет, 1 — есть нарушения, 2 — ошибка запуска.
"""

from __future__ import annotations

import os
import re
import subprocess
import sys

# AVX1-инструкции, которым законно иметь операнд %ymm (не только float:
# vmovdqa/vmovdqu на ymm — это AVX1).
ALLOWED_VP_YMM = {
    "vmovaps",
    "vmovups",
    "vmovapd",
    "vmovupd",
    "vmovdqa",
    "vmovdqu",
    "vpermilps",
    "vpermilpd",
    "vperm2f128",
    "vinsertf128",
    "vextractf128",
    "vblendps",
    "vblendpd",
    "vblendvps",
    "vblendvpd",
    "vbroadcastss",
    "vbroadcastsd",
    "vzeroupper",
    "vzeroall",
    "vptest",
    "vmaskmovps",
    "vmaskmovpd",
}

# Точные имена мнемоник, запрещённых на Sandy Bridge.
FORBIDDEN_MNEMONICS = {
    # AVX2 integer
    "vinserti128",
    "vextracti128",
    "vperm2i128",
    "vpermq",
    "vpermd",
    "vpermps",
    "vpmaskmovd",
    "vpmaskmovq",
    # AVX2 broadcast
    "vpbroadcastb",
    "vpbroadcastw",
    "vpbroadcastd",
    "vpbroadcastq",
    # BMI1/BMI2/ABM
    "shlx",
    "shrx",
    "sarx",
    "rorx",
    "mulx",
    "pdep",
    "pext",
    "bzhi",
    "andn",
    "bextr",
    "blsi",
    "blsmsk",
    "blsr",
    "tzcnt",
    "lzcnt",
    # AVX-512 / новые расширения
    "kmovb",
    "kmovw",
    "kmovd",
    "kmovq",
    "kaddb",
    "kaddw",
    "kaddd",
    "kaddq",
    "kandb",
    "kandw",
    "kandd",
    "kandq",
    "korb",
    "korw",
    "kord",
    "korq",
    "kxorb",
    "kxorw",
    "kxord",
    "kxorq",
    "knotb",
    "knotw",
    "knotd",
    "knotq",
    "ktestb",
    "ktestw",
    "ktestd",
    "ktestq",
    "vpternlogd",
    "vpternlogq",
    "vpbroadcastmb2q",
    "vpbroadcastmw2d",
}

# Префиксы мнемоник, запрещённых целиком (FMA, VAES, VPCLMULQDQ, GFNI,
# gather/scatter AVX2, 256-битные целочисленные AVX2).
FORBIDDEN_PREFIXES = (
    "vfmadd",
    "vfmsub",
    "vfnmadd",
    "vfnmsub",
    "vaes",
    "vpclmul",
    "gf2p8",
    "vpgather",
    "vgather",
    "vscatter",
)

INSTR_RE = re.compile(r"^\s*[0-9a-f]+:\s+(?:[0-9a-f]{2}\s+)+\s*([a-zA-Z][a-zA-Z0-9._]*)\s*(.*)$")
XMM_REG_RE = re.compile(r"%xmm\d+")


class CheckError(Exception):
    pass


def run(cmd: list[str]) -> str:
    try:
        env = os.environ.copy()
        env["LC_ALL"] = "C"
        proc = subprocess.run(cmd, capture_output=True, text=True, env=env)
    except FileNotFoundError as exc:
        raise CheckError(f"не найдена программа {cmd[0]}: {exc}") from exc
    if proc.returncode != 0:
        raise CheckError(f"{' '.join(cmd)} завершилась с кодом {proc.returncode}: {proc.stderr.strip()}")
    return proc.stdout


def check_structure(path: str) -> list[str]:
    problems: list[str] = []
    header = run(["readelf", "-hW", path])
    if "ELF64" not in header:
        problems.append("не ELF64")
    if "Advanced Micro Devices X86-64" not in header:
        problems.append("не x86-64")
    m = re.search(r"^\s*Type:\s*(\S+)", header, re.MULTILINE)
    if not m or m.group(1) != "EXEC":
        problems.append(f"тип ELF не EXEC ({m.group(1) if m else 'нет поля Type'})")
    segments = run(["readelf", "-lW", path])
    for line in segments.splitlines():
        words = line.split()
        if words and words[0] in {"INTERP", "DYNAMIC"}:
            problems.append(f"есть сегмент {words[0]} (ожидался статический бинарник без libc)")
    dynamic = run(["readelf", "-dW", path])
    if "NEEDED" in dynamic or "(NEEDED)" in dynamic:
        problems.append("есть DT_NEEDED (динамическая зависимость)")
    return problems


def check_isa(path: str) -> list[str]:
    problems: list[str] = []
    disasm = run(["objdump", "-d", path])
    for line in disasm.splitlines():
        m = INSTR_RE.match(line)
        if not m:
            continue
        mnemonic = m.group(1).lower()
        operands = m.group(2).split("#", 1)[0]
        reason = None
        if "%zmm" in operands:
            reason = "AVX-512 (zmm)"
        elif mnemonic in FORBIDDEN_MNEMONICS:
            reason = "запрещённая на Sandy Bridge инструкция"
        elif any(mnemonic.startswith(p) for p in FORBIDDEN_PREFIXES):
            reason = "запрещённая на Sandy Bridge инструкция"
        elif mnemonic in {"vbroadcastss", "vbroadcastsd"} and XMM_REG_RE.search(operands):
            reason = "vbroadcast из регистра — AVX2 (на Sandy Bridge только из памяти)"
        elif mnemonic.startswith("vp") and "%ymm" in operands and mnemonic not in ALLOWED_VP_YMM:
            reason = "256-битная целочисленная AVX2-операция на ymm"
        if reason:
            problems.append(f"{reason}: {line.strip()}")
    return problems


def main(argv: list[str]) -> int:
    if len(argv) < 2 or argv[1] in {"-h", "--help"}:
        print((__doc__ or "").strip())
        return 0 if len(argv) >= 2 else 2
    files = argv[1:]
    total_problems = 0
    for path in files:
        try:
            problems = check_structure(path) + check_isa(path)
        except CheckError as exc:
            print(f"check-elf: {path}: ОШИБКА: {exc}", file=sys.stderr)
            return 2
        for problem in problems:
            print(f"check-elf: НАРУШЕНИЕ {path}: {problem}", file=sys.stderr)
        total_problems += len(problems)
    if total_problems:
        print(f"check-elf: {len(files)} файлов, нарушений {total_problems}", file=sys.stderr)
        return 1
    print(f"check-elf: {len(files)} файлов, нарушений 0")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
