#!/usr/bin/env bash
# Локальный скоростной гейт (вне ci.sh): проверка порога GFLOPS self_bench.
set -euo pipefail
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
cd "$(dirname "$0")/.."
cargo build --release -q
env -u DISPLAY SANDYC_PERF_ASSERT=1 cargo test --test e2e_stage25 self_bench_speeds_up -- --nocapture
