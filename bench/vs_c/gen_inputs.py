#!/usr/bin/env python3
"""Детерминированные входные данные для стенда vs_c (10.12.2026, этап 31).

Входы читаются из файла, а не задаются в коде: иначе gcc сворачивает цикл
в константу (b1 давал 571 тыс. инструкций вместо 1.2 млрд, b2 выносил
скалярное произведение из цикла целиком).

Ядро (core):
    b1_in.bin — int64 n = 100000 (верхняя граница внутреннего цикла b1_int)
    b2_in.bin — 131072 f32: a[j] = ((j%97)+1)*0.5 (первые 256 КБ),
                             b[j] = ((j%89)+1)*0.25 (следующие 256 КБ),
                             j = 0..65535; порядок байт little-endian
    b4_in.bin — 131072 f64: x[j] = ((j%97)+1)*0.125 (первые 512 КБ),
                             y[j] = ((j%89)+1)*0.25 (следующие 512 КБ)
    b5_in.bin — 262144 f32: x[j] = ((j%101)+1)*0.25 (первые 512 КБ),
                             y[j] = ((j%83)+1)*0.5 (следующие 512 КБ)
    b6_in.bin — 131072 f64: x[j] = ((j%97)+1)*0.125 (первые 512 КБ),
                             y[j] = ((j%89)+1)*0.25 (следующие 512 КБ)
    b7_in.bin — 262144 f32: x[j] = ((j%211)-40)*0.75 (первые 512 КБ, ~19% <= 0),
                             y[j] = 0 (следующие 512 КБ)

Расширенный набор (extended, этап 64, E64-01) — отдельные файлы x*_in.bin;
генерация extended не меняет байты b*_in.bin:
    x1_in.bin  — <QQ: n итераций и начальное состояние ветвлевого цикла
    x2_in.bin  — N=131072 i64 (1 МиБ), вход последовательного потока памяти
    x3_in.bin  — N=262144 i64 (2 МиБ), одна циклическая перестановка
                 (Fisher–Yates, фиксированный seed SplitMix64 0x5EED1234)
    x4_in.bin  — N=32768 i64, значения 40 бит (SplitMix64, seed 0x1234ABCD5678)
    x5_in.bin  — 65536 байт потока для FNV-1a (SplitMix64, seed 0xF00D5EED)
    x6_in.bin  — 16 Б known plaintext FIPS-197 + 176 Б раундовых ключей
                 AES-128 (ключ 000102..0f) + 32768 × 16 Б блоков;
                 блоки — SplitMix64 (seed 0xA65EED64)
    x7_in.bin  — 16 Б заголовок ("123456789" + 01..07) + 65536 Б данных;
                 known-answer CRC32C заголовка = 0x2BBF52D9
                 (стандартная проверка Castagnoli "123456789" = 0xE3069283)
    x8_in.bin  — 176 Б: 6 i64 скаляров + 8 × vec4i (4×i32) для ABI-вызова
    x9_in.bin  — 16 Б детерминированного файла для syscall-бенчмарка

Запуск: python3 gen_inputs.py [--suite core|extended|all]
"""
from __future__ import annotations

import argparse
import array
import struct
import sys
import pathlib

HERE = pathlib.Path(__file__).resolve().parent

B1_N = 100000
B2_N = 65536
B4_N = 65536
B5_N = 131072
B6_N = 65536
B7_N = 131072

MASK64 = (1 << 64) - 1


class SplitMix64:
    """Детерминированный ГПСЧ для расширенных входов."""

    def __init__(self, seed: int) -> None:
        self.state = seed & MASK64

    def next(self) -> int:
        self.state = (self.state + 0x9E3779B97F4A7C15) & MASK64
        z = self.state
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & MASK64
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & MASK64
        return (z ^ (z >> 31)) & MASK64

    def bytes(self, n: int) -> bytes:
        out = bytearray()
        while len(out) < n:
            out.extend(self.next().to_bytes(8, "little"))
        return bytes(out[:n])


def pack_u64(values: list[int]) -> bytes:
    arr = array.array("Q", values)
    if sys.byteorder != "little":
        arr.byteswap()
    return arr.tobytes()


def crc32c(data: bytes) -> int:
    """Эталонный CRC-32C (Castagnoli) для known-answer проверок."""
    crc = 0xFFFFFFFF
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = (crc >> 1) ^ (0x82F63B78 if (crc & 1) else 0)
    return crc ^ 0xFFFFFFFF


# ---- расширенный набор (этап 64, E64-01) ----
X1_ITERS = 30_000_000
X1_SEED = 0x0123456789ABCDEF
X2_N = 131072
X2_SEED = 0x2211223344556677
X3_N = 262144
X3_SEED = 0x5EED1234
X4_N = 32768
X4_SEED = 0x1234ABCD5678
X5_N = 65536
X5_SEED = 0xF00D5EED
X6_BLOCKS = 32768
X6_SEED = 0xA65EED64
X7_HEADER = b"123456789" + bytes([1, 2, 3, 4, 5, 6, 7])
X7_DATA = 65536
X7_SEED = 0xC7C32C64
X7_KAT = 0x2BBF52D9
X8_SEED = 0xAB1F8EED
X9_WORDS = (0x0123456789ABCDEF, 0x0FEDCBA987654321)

# FIPS-197 Appendix A: раундовые ключи AES-128 для ключа 000102..0f.
AES128_KEYS = bytes.fromhex(
    "000102030405060708090a0b0c0d0e0f"
    "d6aa74fdd2af72fadaa678f1d6ab76fe"
    "b692cf0b643dbdf1be9bc5006830b3fe"
    "b6ff744ed2c2c9bf6c590cbf0469bf41"
    "47f7f7bc95353e03f96c32bcfd058dfd"
    "3caaa3e8a99f9deb50f3af57adf622aa"
    "5e390f7df7a69296a7553dc10aa31f6b"
    "14f9701ae35fe28c440adf4d4ea9c026"
    "47438735a41c65b9e016baf4aebf7ad2"
    "549932d1f08557681093ed9cbe2c974e"
    "13111d7fe3944a17f307a78b4d2b30c5"
)
AES128_KNOWN_PT = bytes.fromhex("00112233445566778899aabbccddeeff")


def gen_core() -> None:
    (HERE / "b1_in.bin").write_bytes(struct.pack("<q", B1_N))
    a = [((j % 97) + 1) * 0.5 for j in range(B2_N)]
    b = [((j % 89) + 1) * 0.25 for j in range(B2_N)]
    (HERE / "b2_in.bin").write_bytes(struct.pack("<%df" % B2_N, *a) + struct.pack("<%df" % B2_N, *b))
    x4 = [((j % 97) + 1) * 0.125 for j in range(B4_N)]
    y4 = [((j % 89) + 1) * 0.25 for j in range(B4_N)]
    (HERE / "b4_in.bin").write_bytes(struct.pack("<%dd" % B4_N, *x4) + struct.pack("<%dd" % B4_N, *y4))
    x5 = [((j % 101) + 1) * 0.25 for j in range(B5_N)]
    y5 = [((j % 83) + 1) * 0.5 for j in range(B5_N)]
    (HERE / "b5_in.bin").write_bytes(struct.pack("<%df" % B5_N, *x5) + struct.pack("<%df" % B5_N, *y5))
    x6 = [((j % 97) + 1) * 0.125 for j in range(B6_N)]
    y6 = [((j % 89) + 1) * 0.25 for j in range(B6_N)]
    (HERE / "b6_in.bin").write_bytes(struct.pack("<%dd" % B6_N, *x6) + struct.pack("<%dd" % B6_N, *y6))
    x7 = [((j % 211) - 40) * 0.75 for j in range(B7_N)]
    (HERE / "b7_in.bin").write_bytes(struct.pack("<%df" % B7_N, *x7) + b"\0" * (4 * B7_N))
    print(f"b1_in.bin: 8 байт (n={B1_N})")
    print(f"b2_in.bin: {8 * B2_N} байт ({B2_N} f32 x 2 массива)")
    print(f"b4_in.bin: {16 * B4_N} байт ({B4_N} f64 x 2 массива)")
    print(f"b5_in.bin: {8 * B5_N} байт ({B5_N} f32 x 2 массива)")
    print(f"b6_in.bin: {16 * B6_N} байт ({B6_N} f64 x 2 массива)")
    print(f"b7_in.bin: {8 * B7_N} байт ({B7_N} f32 x 2 массива)")


def gen_extended() -> None:
    # x1: параметры ветвлевого цикла.
    (HERE / "x1_in.bin").write_bytes(struct.pack("<QQ", X1_ITERS, X1_SEED))

    # x2: 131072 случайных i64 (последовательный поток памяти).
    rng = SplitMix64(X2_SEED)
    (HERE / "x2_in.bin").write_bytes(pack_u64([rng.next() for _ in range(X2_N)]))

    # x3: одна циклическая перестановка из N индексов (Fisher–Yates).
    perm = list(range(X3_N))
    rng = SplitMix64(X3_SEED)
    for i in range(X3_N - 1, 0, -1):
        j = rng.next() % (i + 1)
        perm[i], perm[j] = perm[j], perm[i]
    nxt = [0] * X3_N
    for i in range(X3_N):
        nxt[perm[i]] = perm[(i + 1) % X3_N]
    (HERE / "x3_in.bin").write_bytes(pack_u64(nxt))

    # x4: массив для итеративной сортировки (40-битные значения).
    rng = SplitMix64(X4_SEED)
    vals4 = [rng.next() & ((1 << 40) - 1) for _ in range(X4_N)]
    (HERE / "x4_in.bin").write_bytes(pack_u64(vals4))

    # x5: байтовый поток FNV-1a.
    rng = SplitMix64(X5_SEED)
    (HERE / "x5_in.bin").write_bytes(rng.bytes(X5_N))

    # x6: known plaintext + 11 раундовых ключей + блоки AES-128.
    rng = SplitMix64(X6_SEED)
    blocks6 = rng.bytes(X6_BLOCKS * 16)
    (HERE / "x6_in.bin").write_bytes(AES128_KNOWN_PT + AES128_KEYS + blocks6)

    # x7: заголовок с known-answer + данные CRC32C.
    assert crc32c(b"123456789") == 0xE3069283
    assert crc32c(X7_HEADER) == X7_KAT
    rng = SplitMix64(X7_SEED)
    (HERE / "x7_in.bin").write_bytes(X7_HEADER + rng.bytes(X7_DATA))

    # x8: 6 скаляров + 8 векторов vec4i.
    rng = SplitMix64(X8_SEED)
    scalars = [rng.next() for _ in range(6)]
    vecs = [rng.next() & 0xFFFFFFFF for _ in range(8 * 4)]
    x8 = bytearray()
    for v in scalars:
        x8.extend(struct.pack("<Q", v))
    for v in vecs:
        x8.extend(struct.pack("<I", v))
    (HERE / "x8_in.bin").write_bytes(bytes(x8))

    # x9: детерминированный 16-байтовый файл для open/read/close.
    (HERE / "x9_in.bin").write_bytes(struct.pack("<QQ", *X9_WORDS))

    sizes = [
        ("x1_in.bin", 16, f"n={X1_ITERS}, seed=0x{X1_SEED:016x}"),
        ("x2_in.bin", 8 * X2_N, f"{X2_N} i64"),
        ("x3_in.bin", 8 * X3_N, f"{X3_N} i64, seed=0x{X3_SEED:08x}"),
        ("x4_in.bin", 8 * X4_N, f"{X4_N} i64, seed=0x{X4_SEED:x}"),
        ("x5_in.bin", X5_N, f"{X5_N} байт, seed=0x{X5_SEED:08x}"),
        ("x6_in.bin", 192 + 16 * X6_BLOCKS, f"{X6_BLOCKS} блоков, seed=0x{X6_SEED:08x}"),
        ("x7_in.bin", 16 + X7_DATA, f"CRC32C KAT=0x{X7_KAT:08x}, seed=0x{X7_SEED:08x}"),
        ("x8_in.bin", 48 + 128, "6 i64 + 8 vec4i"),
        ("x9_in.bin", 16, "16 байт"),
    ]
    for name, nbytes, note in sizes:
        print(f"{name}: {nbytes} байт ({note})")


def main(argv: list[str]) -> int:
    p = argparse.ArgumentParser(description="Генератор входов bench/vs_c")
    p.add_argument(
        "--suite",
        choices=["core", "extended", "all"],
        default="all",
        help="какой набор входов создать (по умолчанию all)",
    )
    args = p.parse_args(argv)
    if args.suite in ("core", "all"):
        gen_core()
    if args.suite in ("extended", "all"):
        gen_extended()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
