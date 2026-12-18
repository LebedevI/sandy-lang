# Результаты этапов

## Этап 33 — 17.12.2026

* `cargo test`: **238 passed**, 34 suites.
* `cargo fmt --check`: пройден.
* `bench/vs_c/check.py`: все допуски пройдены; b3 — инструкции **0.616×**, такты **0.538×** от baseline.
* `b3_collatz`: SandyLang **713 888 840** тактов, **0.2014 с**; gcc -O2 **615 667 589** тактов; Sandy / gcc = **1.160×**.
* b1–b2, b4–b7 Sandy / gcc -O2 по тактам: **0.996×, 1.006×, 0.935×, 0.927×, 0.561×, 0.243×**.
* b1–b7 с `--bounds-check`: код 0, результаты совпали; b6 — в пределах 1e-12.
* AVX2/FMA/BMI в `objdump` b1–b7: **0** совпадений.
* Проекты: `mandelbrot`, `raytracer`, `mlp_engine`, `fastgrep` — stdout идентичен; `self_bench` — идентичен без временных полей; `nbody` — энергия и счётчики идентичны, сырые кадры недетерминированы между повторными запусками.
* Полные замеры: `bench/vs_c/RESULTS.md`.

## Этап 35 — 18.12.2026

* `cargo test`: **252 passed**, 36 suites; `cargo fmt --check` — пройден.
* `bench/vs_c/build.sh`, `check.py`, `run_bench.py`: пройдены; все допуски и выходные значения совпали.
* `--dump-spec`: **171** операция (170 исходных builtin + `thread.spawn`), **23** кода диагностик, **9** причин оптимизаций.
* `tests/e2e_stage35.rs`: **8** тестов JSON/CLI/spec/vectorize; вывод детерминирован, stderr в JSON-режиме пуст.
* Ассемблер b1–b7: **побайтово совпал** с эталоном старого `sandyc`.
* AVX2/FMA/BMI в `objdump` b1–b7: **0** совпадений.
