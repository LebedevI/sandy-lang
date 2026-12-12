#!/usr/bin/env python3
"""Детерминированные входные данные для стенда vs_c (10.12.2026).

Входы читаются из файла, а не задаются в коде: иначе gcc сворачивает цикл
в константу (b1 давал 571 тыс. инструкций вместо 1.2 млрд, b2 выносил
скалярное произведение из цикла целиком).

    b1_in.bin — int64 n = 100000 (верхняя граница внутреннего цикла b1_int)
    b2_in.bin — 131072 f32: a[j] = ((j%97)+1)*0.5 (первые 256 КБ),
                             b[j] = ((j%89)+1)*0.25 (следующие 256 КБ),
                             j = 0..65535; порядок байт little-endian

Запуск: python3 gen_inputs.py
"""
import pathlib
import struct

HERE = pathlib.Path(__file__).resolve().parent

B1_N = 100000
B2_N = 65536


def main() -> None:
    (HERE / "b1_in.bin").write_bytes(struct.pack("<q", B1_N))
    a = [((j % 97) + 1) * 0.5 for j in range(B2_N)]
    b = [((j % 89) + 1) * 0.25 for j in range(B2_N)]
    (HERE / "b2_in.bin").write_bytes(struct.pack("<%df" % B2_N, *a) + struct.pack("<%df" % B2_N, *b))
    print(f"b1_in.bin: 8 байт (n={B1_N})")
    print(f"b2_in.bin: {8 * B2_N} байт ({B2_N} f32 x 2 массива)")


if __name__ == "__main__":
    main()
