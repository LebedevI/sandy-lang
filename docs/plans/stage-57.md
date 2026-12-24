# Этап 57. Optimization Report и измерительный контур для LLM

Статус: **завершён 24.12.2026**. Итоги — в разделе «Результат этапа» ниже.
Основание:
[`docs/architecture/multi-target-design.md`](../architecture/multi-target-design.md)
(§3, этап 57), `docs/plans/stage-55.md`, `stage-56.md`, `ROADMAP-AI.md`
(этап 51 — объяснимость; здесь только машинный отчёт и контур замера, без
`--explain` и MCP).

## Цель

Дать LLM-агенту машинно-читаемый отчёт об оптимизациях и воспроизводимый
контур проверки/замера альтернатив: новая CLI-команда
`sandyc <файл.sl> --llm --opt-report` (схема 1, `kind:
"optimization_report"`), которая строится только из существующих заметок
`vectorize` и не вводит новых преобразований; скрипт `scripts/opt-loop.sh`
(гейты `--verify` + `sldiff`, замер `taskset`, 7 повторов, медианы, порог,
JSON-результат) и документ `docs/optimization-loop.md`. Поведение
компилятора по умолчанию, `.asm`, ABI и `operations` (171) не меняются.

## Исходное состояние (проверено 24.12.2026, `HEAD a44a8a8`)

* `src` — 33 файла; 444 теста, 66 suites; `CI OK` (run 51598639222);
  `--dump-spec` 37 371 Б sha256 `8a546eb9…`; `.asm` 29 исходников — `c21538bd…`.
* Заметки `vectorize::OptimizationNote`: `function`, `span`, `loop_span`,
  `pass`, `status` (`applied`/`rejected`), `reason` (12 стабильных),
  `category()` (`applied`/`unsafe`/`unsupported`/`not_implemented`).
  В отчёте сборки схемы 3 (`diagnostic::render_report`) они уже рендерятся
  плоским массивом `optimizations`; отдельного документа с `strategy`,
  `estimated_speedup: null` и `target` нет.
* `--dump-spec` (`capabilities`, 18 ключей) не содержит команды отчёта;
  `unsupported.ai_commands` перечисляет `--explain (этап 51)`, MCP и
  `docs/ai/*` (этапы 52–53) — они остаются нереализованными.
* Внешний контур замера: `bench/vs_c/run_all.py` (свои бенчмарки, `perf stat`),
  общего скрипта «проверь кандидата и сравни медианы с порогом» нет.

## Объём работ

### 1. Библиотечный модуль `src/optreport.rs` (схема 1)

* `OPT_REPORT_SCHEMA_VERSION: u32 = 1`, `KIND = "optimization_report"`,
  `OPTIMIZATION = "auto_vectorization"` (единственный вид оптимизации в
  отчёте — та, которую реально делает `vectorize`).
* `Options { auto_inline: bool, vectorize: bool, vec_reduce: bool }` — какие
  проходы включены (для `--no-inline`/`--no-vec`/`--vec-reduce`).
* `build(input: &Path, opts: Options) -> OptReport { json, ok }`:
  чтение через `limits::read_source_limited` (лимит 2 МиБ), `lexer` →
  `parser` → `sema` → `inline::run` → (если `vectorize`) `vectorize::run`;
  ошибки — диагностики схемы 3, `status: "error"`, `ok: false`; артефакты не
  создаются, `nasm`/`ld` не запускаются.
* Формат JSON (один объект, фиксированный порядок полей):
  `schema_version`, `kind`, `status` (`ok`/`error`), `file`,
  `target` (тот же объект, что `target` в `--dump-spec`, через
  `spec::target_json()`), `options` (`inline`/`vectorize`/`vec_reduce`),
  `summary` (`total`/`applied`/`rejected`), `optimizations`, `diagnostics`.
* Запись `optimizations[]`: `function`, `optimization` (`auto_vectorization`),
  `status`, `reason` (12 существующих кодов), `category`, `strategy`,
  `span`, `loop_span`, `target` (идентификатор микроархитектуры, `sandybridge`),
  `estimated_speedup: null`.
* `strategy(note)` — стабильное отображение: `applied_elementwise` →
  `avx_256`, `applied_masked` → `masked`, `applied_reduction` → `reduction`,
  любой `rejected` → `scalar`. Новых причин/стратегий не вводится.
* `estimated_speedup` всегда `null`: компилятор не выдаёт неподтверждённых
  прогнозов; выигрыш подтверждается только контуром замера.
* `diagnostic::render_span` и `spec::target_json` становятся `pub` (аддитивно).

### 2. CLI `--opt-report` (`src/main.rs`, `src/spec.rs`, `src/lib.rs`)

* Флаг `--opt-report`: требует JSON-режим (`--llm`/`--diagnostics=json`),
  иначе `E_CLI_USAGE` c `reason: "opt_report_requires_json_mode"`.
* Несовместим (`E_CLI_CONFLICT`): `-o`, `-S`, `--check`, `--dump-spec`,
  `--context`, `--dump-capabilities`, `--token-budget`, `-v`,
  `--bounds-check`, `--strip`, `--verify` и verify-флаги
  (`--allow-exec`, лимиты, `--repro-dir` — они по-прежнему только с
  `--verify`). Совместим: `--llm`/`--diagnostics=json`, `--no-inline`,
  `--no-vec`, `--vec-reduce` (влияют на `options` и состав заметок).
* Ветка `main()`: `optreport::build(&input, Options{…})` → печать одного
  JSON-объекта в stdout, `stderr` пуст; код 0 при `ok`, 1 при ошибках
  исходника/IO. Артефакты не создаются.
* Справка `usage_text()`: строка `--opt-report` в «Использовании» и «Опциях».
* `--dump-spec` → `capabilities`: новый ключ `"opt_report":true` (после
  `verify`); `spec_version`/`report_schema_version` (3) не меняются;
  `unsupported.ai_commands` не меняется (этапы 51–53 остаются открытыми).
  Байты/размер `--dump-spec` меняются — новый baseline фиксируется в
  `docs/results.md`, константы `tests/e2e_stage55.rs` обновляются, счётчики
  ключей/порядка `capabilities` в `tests/e2e_stage48.rs` — 18 → 19.

### 3. Измерительный контур: `scripts/opt-loop.sh` + `scripts/opt_loop.py`

* `scripts/opt-loop.sh` — тонкая обёртка (`exec python3 scripts/opt_loop.py`).
* `scripts/opt_loop.py`:
  `opt-loop.sh [options] <candidate.sl> [<baseline.sl>] [-- аргументы программы]`
  * гейт 1: `sandyc candidate.sl --llm --verify --allow-exec` — принять
    только `status: "verified"` (код 0), иначе `gate_failed`
    (`reason: "verify_failed"`), в JSON пишется фактический `status`;
  * гейт 2: компиляция кандидата и baseline в ELF (`sandyc … -o`), ошибка →
    `gate_failed` (`compile_failed`/`baseline_compile_failed`);
  * гейт 3: `sldiff --sandyc <sandyc> --level L --count N --seed S` по
    уровням L1–L6 (`--levels 1-6`, `--sldiff-count 4`, `--sldiff-seed 9000`
    по умолчанию) — любой `fail>0` или код ≠ 0 → `gate_failed`
    (`sldiff_failed`);
  * гейт 4 (если задан baseline): stdout и код возврата кандидата и baseline
    побайтово совпадают, иначе `output_mismatch`;
  * замер: `taskset -c <cpu>` (по умолчанию 2), `--runs 7` (нечётное),
    каждое измерение — наносекунды по `time.monotonic_ns()`, медиана;
  * сравнение: `improvement = (baseline_median - candidate_median) /
    baseline_median`, порог `--threshold 0.02`; `speedup =
    baseline_median / candidate_median`; baseline не задан → `status:
    "measured"`, код 0;
  * итог: `--out <file>` (по умолчанию `opt-loop-report.json`), один
    детерминированный JSON: `schema_version: 1`, `kind: "optimization_loop"`,
    `status` (`accepted`/`rejected`/`measured`/`gate_failed`), `reason`,
    `candidate`, `baseline`, `threshold`, `gates {verify, sldiff}`,
    `measurements {runs, cpu, candidate{median_ns, runs_ns, exit_code},
    baseline{…}|null, speedup, improvement}`.
  * коды выхода: 0 — `accepted`/`measured`; 1 — `rejected`
    (`below_threshold`); 2 — ошибка использования/IO; 3 — `gate_failed`.
* `docs/optimization-loop.md`: контракт контура и пошаговый цикл для
  внешнего агента (отчёт `--opt-report` → правка исходника → verify →
  sldiff → замер → приёмка только при подтверждённом гейтами выигрыше),
  границы эквивалентности (`full_equivalence: false`,
  `memory_effects: not_compared` — память и побочные эффекты не
  проверяются), шум замеров, примеры команд.

### 4. Тесты (`tests/e2e_stage57.rs`, unit-тесты `src/optreport.rs`)

1. `opt_report_schema_and_determinism` — форма схемы 1 (`schema_version`,
   `kind`, порядок полей), `target` совпадает с `--dump-spec.target`,
   `summary` согласован с массивом, у каждой записи `estimated_speedup:
   null`, `optimization: "auto_vectorization"`, два запуска дают одинаковые
   байты, `stderr` пуст, код 0.
2. `opt_report_strategies` — `applied_elementwise` → `strategy: avx_256`,
   `applied_masked` → `masked`, `applied_reduction` (с `--vec-reduce`) →
   `reduction`; категории и точные `span`/`loop_span` совпадают с заметками
   сборки (`--llm`).
3. `opt_report_rejections` — `not_implemented_integer_elementwise`,
   `not_implemented_float_to_int`, `possible_alias` → `status: "rejected"`,
   `strategy: "scalar"`, категории `not_implemented`/`unsafe`;
   `--no-vec` → `optimizations: []`, `options.vectorize: false`;
   `--no-inline` → `options.inline: false`.
4. `opt_report_errors_and_no_artifacts` — ошибка sema: `status: "error"`,
   `diagnostics` схемы 3 непусты, код 1, файлы-артефакты не созданы; для
   валидной программы — тоже только `.sl` (никаких `.asm/.o/ELF`).
5. `opt_report_cli_conflicts` — конфликты с `-o`/`-S`/`--check`/`--dump-spec`/
   `--context`/`--dump-capabilities`/`--verify`/`--bounds-check`/`--strip`/
   `--token-budget` → `E_CLI_CONFLICT`; без JSON-режима → `E_CLI_USAGE`
   `opt_report_requires_json_mode`; `capabilities.opt_report: true`.
6. `opt_loop_script_gates_and_measure` — `opt-loop.sh` на `examples/exit42.sl`
   с `--levels 1 --sldiff-count 1 --runs 3`: `status: "measured"`, гейты
   `verify: verified` и `sldiff ok`, `runs_ns` длины 3, медиана > 0, JSON
   по `--out`; с тем же файлом как baseline — `status: "rejected"`,
   `reason: "below_threshold"`, код 1; с `--threshold 0` (любое улучшение
   принимается) при равных медианах и `improvement >= 0` — `accepted`.
7. `opt_loop_script_verify_gate` — программа с `time.now_ns` (`verify`
   возвращает `nondeterministic`) → `status: "gate_failed"`, `reason:
   "verify_failed"`, код 3; отсутствующий исходник → код 2.
8. `stage_closed_in_docs` — `docs/plans/README.md` содержит строку этапа 57,
   `docs/results.md` — раздел этапа 57, `docs/optimization-loop.md` есть;
   `STATUS.md` `src_files >= 34`.
* Unit-тесты `src/optreport.rs`: `strategy` для всех 12 причин (`applied_*`
  → `avx_256`/`masked`/`reduction`, остальные → `scalar`), `summary`/
  `strategy` инварианты.

### 5. Документация

`STATUS.md` (`status.py --write` + пункт «Отчёт об оптимизациях и контур
замера»), `README.md` (модуль `src/optreport.rs`, раздел CLI, счётчики
тестов, история этапа), `SPEC.md` (§10 CLI-флаг, новый §10.5
«Отчёт об оптимизациях (`--llm --opt-report`, схема 1)», `capabilities` в
§10.3), `AGENTS.md` (новый флаг и контур), `docs/results.md`,
`docs/plans/README.md`, `docs/README.md` (ссылка на `docs/optimization-loop.md`),
`docs/architecture/multi-target-design.md` (статус этапа 57).

## Границы

* Не меняются: `.asm`/ELF по умолчанию (при тех же флагах), ABI,
  автовекторизация (новых преобразований нет), 12 причин и 4 категории,
  `operations` (171), `types` (11), схема отчёта сборки 3, версия
  `spec_version` 3.
* Не делаются: `--explain` (этап 51 ROADMAP-AI), MCP (52), `docs/ai/*` (53),
  IR (58), универсальные `vec.*` (59), профилировщик внутри компилятора.
* `--dump-spec` меняется только аддитивно: `capabilities.opt_report: true`.

## Критерии приёмки

* `cargo fmt --check`, `cargo build --release`,
  `env -u DISPLAY cargo test` — все тесты (444 + новые) проходят.
* `env -u DISPLAY ./scripts/ci.sh` — `CI OK`; GitHub Actions — success.
* `.asm` 29 исходников побайтово = `c21538bd…`; новый `--dump-spec` sha/размер
  зафиксированы в `docs/results.md`; `--llm --opt-report` детерминирован,
  без прогнозов; `scripts/opt-loop.sh` проходит гейты и пишет JSON.
* `STATUS.md` сверен `scripts/status.py --check`.

## Результат этапа (24.12.2026)

* **Код**: новый `src/optreport.rs` (220 строк: `OPT_REPORT_SCHEMA_VERSION = 1`,
  `KIND = "optimization_report"`, `OPTIMIZATION = "auto_vectorization"`,
  `Options`, `OptReport`, `strategy`, `build`, 2 unit-теста);
  `diagnostic::render_span` и `spec::target_json` стали `pub`;
  `spec::capabilities_json` — поле `"opt_report":true` после `verify`
  (19 полей, `spec_version`/`report_schema_version` 3 не менялись);
  `main.rs` — флаг `--opt-report`, конфликты/`opt_report_requires_json_mode`,
  ветка вывода JSON без артефактов, справка.
* **Контур**: `scripts/opt-loop.sh` (обёртка) + `scripts/opt_loop.py`
  (`--out`/`--runs`/`--cpu`/`--threshold`/`--levels`/`--sldiff-count`/
  `--sldiff-seed`/`--sandyc`/`--sldiff`; коды 0/1/2/3; JSON
  `optimization_loop`), `docs/optimization-loop.md`.
* **Инварианты**: `.asm` 29 исходников — `c21538bd…` (без изменений);
  `--dump-spec` 37 389 Б, sha256
  `89ee73d81d351b1c47eef4c23561696eadcae0cb53751a22b0bdf237fcf68023`
  (отличие от этапа 56 — только `capabilities.opt_report`); `operations`
  171, `types` 11, причины 12, категории 4.
* **Тесты**: `tests/e2e_stage57.rs` — 8 тестов; unit-тесты `src/optreport.rs`
  — 2; всего **454 теста, 67 suites** (434 интеграционных + 20 unit,
  61 файл тестов), `status.py --write` (`src_files: 34`, `tests: 454`,
  `test_files: 61`).
* **Проверки**: `cargo fmt --check`, `cargo build --release`,
  `env -u DISPLAY cargo test` — 0 failed; `env -u DISPLAY ./scripts/ci.sh` —
  `CI OK` (добавлен шаг 11: смоук `--llm --opt-report`); GitHub Actions на
  `master` — success (run 51602436426, `7105090`).
* **Документы**: `STATUS.md`, `README.md`, `SPEC.md` (§10, §10.3, §10.5),
  `AGENTS.md`, `docs/README.md`, `docs/optimization-loop.md`,
  `docs/plans/README.md`, `docs/results.md`,
  `docs/architecture/multi-target-design.md`.
