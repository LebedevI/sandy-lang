#!/usr/bin/env python3
"""Детерминированные входные данные для стенда vs_c (10.12.2026, этап 31).

Входы читаются из файла, а не задаются в коде: иначе gcc сворачивает цикл
в константу (b1 давал 571 тыс. инструкций вместо 1.2 млрд, b2 выносил
скалярное произведение из цикла целиком).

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

Запуск: python3 gen_inputs.py
"""
import pathlib
import struct

HERE = pathlib.Path(__file__).resolve().parent

B1_N = 100000
B2_N = 65536
B4_N = 65536
B5_N = 131072
B6_N = 65536
B7_N = 131072


def main() -> None:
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


if __name__ == "__main__":
    main()
