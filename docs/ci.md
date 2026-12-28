# CI и воспроизводимость SandyLang

Обязательные проверки (этапы 40–53) запускаются двумя способами с одинаковым
содержанием:

* локально — `scripts/ci.sh` (и `scripts/check-sandybridge.sh` на целевом
  процессоре);
* в GitHub Actions — workflow [`.github/workflows/ci.yml`](../.github/workflows/ci.yml)
  на `push` и `pull_request` (runner `ubuntu-24.04`, `timeout-minutes: 30`).

Workflow не дублирует проверки: он ставит тулчейн и NASM и вызывает
`scripts/ci.sh`, поэтому «зелёный» локальный прогон и CI выполняют одну и ту же
последовательность команд. Первый прогон на GitHub
([run 50822388779](https://github.com/LebedevI/sandy-lang/actions/runs/50822388779),
коммит `fe362ca`, этап 40) — **исторический**: rustc/cargo 1.100.1,
NASM 2.16.01, GNU ld 2.42, Python 3.12.3; 326 тестов, 40/40 сборок,
ELF/ISA — 0 нарушений, детерминизм и `sldiff` L1–L6 подтверждены; 1 мин 09 с.
Текущее состояние (этап 53 завершён, E53-01…E53-08; этап 59, E59-02; этап 61
завершён, этап 62, E62-00…E62-04; этап 63, E63-01…E63-03; этап 64, E64-01…E64-03 завершены): **738 тестов, 78 suites**, 44/44 сборки, ELF/ISA 0,
детерминизм, `sldiff` L1–L6 `ok=4 fail=0`, смоуки `--llm --verify`
(`status: "verified"`, схема 1), `--llm --opt-report` (схема 1,
`kind: "optimization_report"`), `--llm --explain` (схема 1,
`kind: "explain"`), MCP-сервера `mcp/sandy-mcp` (JSON-RPC 2.0 stdio,
6 инструментов, сценарий ARCH.md §18, схемы 1 verification/explain) и
AI-документации `docs/ai/*` (`scripts/ai-docs.py --check`, сборка/запуск
`docs/ai/examples` по `manifest.json`), шаг
`scripts/status.py --check`;
прогон закрытия этапа 44 — run 51065416057 на `3a7c344` (success), актуальные
прогоны этапа 45 — в [`docs/results.md`](results.md) и [`STATUS.md`](../STATUS.md).

## Что проверяет обязательный прогон

| Шаг | Команда | Что доказывает |
|---|---|---|
| Версии инструментов | `rustc --version`, `cargo --version`, `nasm -v`, `ld --version`, `python3 --version` | прогон выполнен закреплённым тулчейном; версии видны в логе |
| Форматирование | `cargo fmt --check` | код соответствует `rustfmt` |
| Сборка | `cargo build --release` | компилятор собирается без предупреждений-блокеров |
| Тесты | `cargo test` | все интеграционные, E2E, модельные, differential- и регрессионные тесты; каждый E2E-тест собирает и запускает настоящий ELF |
| Статус проекта | `python3 scripts/status.py --check` | блок `facts` в `STATUS.md` совпадает с `--dump-spec`, списком тестов (`cargo test -- --list` / `--lib -- --list`), числом файлов и строк исходников; в CI без `results.json` проверяется только `facts` |
| Сборка примеров | `sandyc` по всем `projects/*/*.sl` и `examples/*.sl` в режимах `default` и `--bounds-check` во временный каталог `target/ci-work` | 22 программы × 2 режима = 44 сборки; исходники не засоряют репозиторий |
| ELF и ISA | `scripts/check-elf.py` по всем 44 бинарникам | ELF64 x86-64 `EXEC` без `PT_INTERP`/`PT_DYNAMIC`/`DT_NEEDED` (без libc); в дизассемблере нет AVX2/FMA/BMI/AVX-512/VAES/VPCLMULQDQ, 256-битных целочисленных операций на `ymm` и регистровых `vbroadcastss`/`vbroadcastsd` |
| Детерминизм | `scripts/check-determinism.sh` (`fastgrep`, `mlp_engine`; `default` и `--bounds-check`) | два прогона `sandyc` с разными `-o` дают побайтово одинаковые `.asm` и ELF |
| Differential | `sldiff --level 1..6 --count 4 --seed 9000` с `timeout 120` на уровень | нативный код совпадает с эталонной моделью L1–L5 и вариантами оптимизаций (`default`, `no-vec`, `no-inline`, `vec-reduce`, `no-vec-reduce`, `bounds-check`); L6 покрывает маски, редукции, хвосты, алиасы и границы N; при расхождении seed, исходник и отчёт сохраняются в `target/ci-repro` |
| Верификация | `sandyc examples/exit42.sl --llm --verify --allow-exec` (TMPDIR — приватный каталог `target/ci-work/verify-tmp`) | ровно один JSON-объект схемы 1 одной строкой (`schema_version: 1`, `kind: "verification"`, `status: "verified"`, `reason: null`, `full_equivalence: false`), stderr пуст, код 0; временные каталоги `sandyc-verify-*` удалены; шаг занимает < 1 с и не пишет в рабочее дерево |
| Отчёт об оптимизациях | `sandyc <копия examples/03_vec8f.sl> --llm --opt-report` в `target/ci-work/opt-src` | ровно один JSON-объект схемы 1 одной строкой (`schema_version: 1`, `kind: "optimization_report"`, `status: "ok"`, `options`, `summary.total == len(optimizations)`, у записей `optimization: "auto_vectorization"`, `estimated_speedup: null`, `target: "sandybridge"`), stderr пуст, код 0; артефакты (`.asm`/`.o`/ELF) не создаются |
| Объяснение оптимизаций | `sandyc <копия examples/03_vec8f.sl> --llm --explain` в `target/ci-work/explain-src` | ровно один JSON-объект схемы 1 одной строкой (`schema_version: 1`, `kind: "explain"`, `status: "ok"`, `scope: "file"`, `options`, `summary` согласован с `candidates`/`passes`, 7 проходов в фиксированном порядке, `applied == len(sites)`, `estimated_speedup: null`), stderr пуст, код 0; артефакты (`.asm`/`.o`/ELF) не создаются |
| MCP-сервер | `python3 mcp/sandy-mcp --sandyc $SANDYC --root $WORK/mcp-src --allow-exec` (mock-клиент по stdio, копия `examples/exit42.sl` в `target/ci-work/mcp-src`, `TMPDIR=target/ci-work/mcp-tmp`) | `initialize` + `tools/list` (6 инструментов в фиксированном порядке), `dump_spec` (`capabilities.mcp: true`), `check` ok, `compile` (ELF `prog` возвращает 42), `verify` (`kind: "verification"`, `status: "verified"` с `--allow-exec`), `explain` (`kind: "explain"`, `status: "ok"`); `structuredContent` — JSON `sandyc`, stderr пуст, в `mcp-src` только `exit42.sl`, `exit42.asm`, `exit42.o`, `prog`, временных файлов в `mcp-tmp` нет |
| AI-документация и примеры | `python3 scripts/ai-docs.py --check --sandyc $SANDYC`; сборка/запуск `docs/ai/examples` по `manifest.json` в `target/ci-work/ai-examples` | `language-spec.json`/`capabilities.json` побайтово совпадают с `--dump-spec`/`--dump-capabilities`; 7 корректных примеров собраны и запущены с ожидаемыми `exit_code`/`stdout`, 4 некорректных дали заявленные коды диагностик; в репозитории артефактов нет |
| Итог | `CI OK` | все шаги выше пройдены |

Цена ограниченного differential-прогона в CI — 24 seed-а × 6 вариантов
компиляции; расширенный прогон в CI не входит (он идёт минуты) и запускается
отдельно:

```bash
scripts/diff-fuzz.sh 2 100 1     # уровень 2, 100 seed-ов с seed 1
scripts/diff-fuzz.sh 5 150 1     # L5, 150 seed-ов (как в приёмке этапа 39)
scripts/diff-fuzz.sh 6 30 1      # L6: векторизуемые циклы, все 6 вариантов
```

## Локальное повторение

```bash
# Всё обязательное (то же, что CI):
scripts/ci.sh

# Отдельные шаги:
cargo fmt --check
cargo build --release
cargo test
python3 scripts/status.py --check
python3 scripts/check-elf.py target/ci-work/default/* target/ci-work/bounds-check/*
scripts/check-determinism.sh                      # по умолчанию fastgrep и mlp_engine
scripts/check-determinism.sh examples/03_vec8f.sl # конкретные исходники
```

Скрипты `check-elf.py` и `check-determinism.sh` можно запускать на любых своих
бинарниках и исходниках. `check-elf.py` возвращает 0/1/2; при нарушении печатает
файл, причину и строку дизассемблера.

Когда ограниченный `sldiff` в `scripts/ci.sh` находит расхождение, он выходит с
кодом 1, а в `target/ci-repro` остаются `seed-<S>-L<L>.sl`,
`seed-<S>-L<L>.report.txt` и минимизированный `seed-<S>-L<L>.min.sl`. В GitHub
Actions эти файлы (вместе с логами `target/ci-work`) прикладываются к упавшему
запуску артефактом `ci-repro`.

## Воспроизводимость версий

* Rust закреплён файлом [`rust-toolchain.toml`](../rust-toolchain.toml):
  канал `1.100.1`, профиль `minimal`, компонент `rustfmt`. CI читает канал из
  этого файла и ставит его через `rustup toolchain install`, поэтому локально и
  в CI используется одна версия `rustc`/`cargo`.
* Внешние инструменты: `nasm` (проверено на 2.16.03), GNU `binutils` (`ld`,
  `readelf`, `objdump`), `python3` (только stdlib) и `timeout` из coreutils. В CI
  их версии берутся из `ubuntu-24.04` и печатаются в логе шага «Версии
  инструментов»; локально нужны те же программы в `PATH`.
* Rust-зависимостей нет (`[dependencies]` пуст), `Cargo.lock` фиксирует пакет
  `sandyc` (версия совпадает с `CARGO_PKG_VERSION`).
* Генерация детерминирована: случайность в компиляторе отсутствует, а
  `scripts/check-determinism.sh` каждый раз проверяет побайтовое совпадение
  `.asm` и ELF на двух крупных проектах в обоих режимах.

## Проверка на физическом Sandy Bridge

GitHub-раннеры работают на современных x86-64 CPU, поэтому CI доказывает
отсутствие запрещённых инструкций статически (по дизассемблеру), но не
исполняет код на Sandy Bridge. Для целевого процессора есть отдельная
процедура:

```bash
scripts/check-sandybridge.sh            # гейт по CPU + полный scripts/ci.sh
scripts/check-sandybridge.sh --cpu-only # только проверить профиль CPU
```

Гейт читает `/proc/cpuinfo` (путь можно переопределить `SANDY_CPUINFO`):

* обязательны флаги `sse4_1`, `sse4_2`, `ssse3`, `avx`, `aes`, `pclmulqdq`,
  `popcnt`;
* запрещены `avx2`, `fma`, `bmi1`, `bmi2`, `avx512f`, `vaes` — на таком CPU
  скрипт осознанно отказывается с кодом 1, потому что проверка на нём не
  доказывает отсутствие `SIGILL` на Sandy Bridge.

Если профиль подтверждён, скрипт запускает `scripts/ci.sh`: `cargo test`
собирает и исполняет ELF нативно, поэтому запрещённая инструкция проявится
`SIGILL`, а ограниченный `sldiff` дополнительно сверяет нативное исполнение с
моделью. Процедура выполнена на целевом Intel Xeon E3-1270 (Sandy Bridge) —
результат и числа в [`docs/results.md`](results.md).

## Известные ограничения

* `tests/e2e_stage25.rs::self_bench_speeds_up` в обязательном `cargo test`
  проверяет только структуру и корректность бенча (`vmulps`, отсутствие
  `vmovap` в горячем блоке, код возврата 0, числовая строка `GFLOPS:`); порог
  `> 35 GFLOPS` (на целевом Sandy Bridge ~53–56 GFLOPS, на шумном раннере
  возможен впритык) вынесен в локальный скрипт `scripts/check-perf-local.sh`
  (`SANDYC_PERF_ASSERT=1`) и в CI не входит. Порог не ослабляется без
  зафиксированного падения; при первом таком случае тест нужно переводить на
  метрику инструкций/тактов, а не снижать планку.
* Стенд `bench/vs_c` в обязательный CI не входит (на GitHub-раннере нет
  гарантированного `perf stat`). Core запускается локально одной командой
  `python3 bench/vs_c/run_all.py` (этап 41: переносим, без абсолютных путей;
  `tests/e2e_stage41.rs` проверяет сборку и замер на копии без perf); core
  `check.py` остаётся локальным гейтом по `baseline.json`. Extended-набор
  этапа 64 — отдельная команда `python3 bench/vs_c/run_all.py --suite extended`
  (`x1–x9` × 5 вариантов, отдельные `extended_results.json` и
  `extended_REPORT.md`, дополнительные события `branch-misses`, `cache-misses`,
  `page-faults`; в GitHub Actions не входит). Extended-гейт запускается только
  по существующему явному baseline: `run_all.py --suite extended --baseline PATH`
  или `check.py --suite extended --baseline PATH`; `--write-baseline` требует
  явный PATH, репозиторный `extended_baseline.json` не создаётся. Коды
  `check.py`: 0 — pass, 1 — подтверждённая регрессия, 2 — отсутствие или
  недостоверный baseline, нет обязательных метрик, `INCONCLUSIVE` или ошибка
  использования. Шумный `cycles`/x9 `wall_ms` после одного retry: ratio в
  допуске — warning (`ok_noisy`), ratio выше порога — `INCONCLUSIVE`/2 (не
  PASS); baseline с spread >10% отклоняется при записи и загрузке.
* Версии инструментов в CI: `ubuntu-24.04` даёт NASM 2.16.01, GNU ld 2.42,
  Python 3.12.3; Rust ставится ровно 1.100.1 из `rust-toolchain.toml`
  (проверено логом первого прогона). В `docs/ci.md` не зашито требование
  точной версии NASM сверх 2.16 — она печатается в логе.
* Шаг `scripts/status.py --check` проверяет только блок `facts`: блок `bench`
  строится из gitignored `bench/vs_c/results.json`, которого нет в чистом
  checkout и CI; локально медианы обновляются `python3 scripts/status.py --write`
  после прогона `run_all.py`.
* Первый реальный запуск `.github/workflows/ci.yml` выполнен на GitHub (см.
  выше) и прошёл; локально проверяются тот же скрипт `scripts/ci.sh` и контракт
  workflow тестом `tests/e2e_stage40.rs`.
