#!/bin/bash
# Сборка бенчмарков: 5 программ на SandyLang и по 3 варианта gcc.
set -e
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
cd "$(dirname "$0")"
G=/home/felixtt/sandy-lang/target/release/sandyc
cargo build --release --manifest-path /home/felixtt/sandy-lang/Cargo.toml -q
for b in b1_int b2_dot b3_collatz b4_axpy_f64 b5_scale_f32; do
  extra=""
  [ "$b" = "b2_dot" ] && extra="-mavx"   # intrinsics требуют включённого AVX
  "$G" "$b.sl" -o "${b}_sandy" >/dev/null
  gcc -O2 $extra                     -o "${b}_c_O2"    "$b.c"
  gcc -O3 -march=sandybridge         -o "${b}_c_O3"    "$b.c"
  gcc -O2 $extra -fno-tree-vectorize -o "${b}_c_novec" "$b.c"
done
echo "build ok"
