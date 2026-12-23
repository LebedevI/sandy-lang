# Этап 50. Верификация программ и безопасность недоверенного ввода

Статус: **завершён 23.12.2026**. Основание:
[`ROADMAP-AI.md`](ROADMAP-AI.md), этап 50; [`ARCH.md`](../../ARCH.md) §8
(Program Verification) и §12 (Security and Reliability); аудит этапа 46 —
[`audit-stage-46.md`](../audit-stage-46.md) (пробелы `A46-03`, `A46-04`);
этап 39 (эталонная модель L1–L5, `slref`, `sldiff`, `slgen`), этап 43
(дифференциальный стенд L1–L6), этапы 44/47/49 (схема отчёта 3,
`--dump-spec` схемы 3, `suggestions`). Кодоген, автовекторизация, ABI,
грамматика и `optimizations` не меняются; `--dump-spec` остаётся
`spec_version: 3` и `report_schema_version: 3` — изменения аддитивные по
значениям: `capabilities.verify` `false → true`, `limits.compiler.source_bytes`
`null → 2097152`, новый объект `limits.verification`,
`unsupported.ai_commands` без строки `--verify (этап 50)`.

## Цель

Дать агенту единый воспроизводимый интерфейс верификации
`sandyc --llm --verify <файл.sl>`: компиляция нативного ELF, запуск его в
ограниченной среде только по явной политике исполнения (`--allow-exec`),
исполнение эталонной модели L1–L5 (`sandyc::interp`), сравнение наблюдаемых
результатов (stdout побитово, stderr, код выхода/сигнал; память и побочные
эффекты не наблюдаются и не заявляются) и один машинно-читаемый JSON-отчёт
схемы 1 (`kind: "verification"`) с явными статусами, позициями расхождений,
использованными уровнями покрытия L1–L5/L6, списками непроверяемого,
недетерминированного и внешних эффектов, а также repro-артефактами при
расхождении. Одновременно закрыть остаток `A46-04`: всегда действующий лимит
размера входного `.sl`, таймаут и лимит памяти компиляции в верификаторе,
таймаут/лимит памяти/лимит вывода исполнения ELF, лимит шагов и вывода
модели, безопасные временные каталоги и имена файлов (path traversal),
обработка malformed-исходников и валидность JSON при любых байтах входа.
Обычная компиляция не замедляется: для неё добавляется только ограниченное
чтение входа (2 МиБ) и `reason` в `details` ошибки `E_IO`, без таймаутов и
без запуска модели/ELF.

## Исходное состояние (проверено 23.12.2026, `HEAD cafda1e`, дерево чистое)

* Тесты/CI: **394 passed, 0 failed, 61 suite** (386 интеграционных + 8 unit,
  55 файлов тестов); `src` — 20 файлов, 20 012 строк; `scripts/ci.sh` —
  `CI OK` (40/40 сборок, ELF/ISA 0, детерминизм, `sldiff` L1–L6
  `ok=4 fail=0`, `status.py --check`); sha256 27 `.asm` —
  `967729971a4a5e70f9ab06ad834ada22704cd6a0fe97f9ce8b0b205bfd36edef`.
* `--dump-spec`: `spec_version: 3`, `report_schema_version: 3`, 37 145 Б,
  sha256 `f1a68f04dd5f00ddb4459ad72e723b7416b8bf0b3108bc303ae706d57aa9d06f`;
  `capabilities.verify` = `false`; `limits.compiler.source_bytes` = `null`,
  `source_bytes_note` = «не ограничен компилятором (пробел A46-04, этап 50)»;
  `unsupported.ai_commands` содержит `--verify (этап 50)`.
  `--context` и `--dump-capabilities` — схема 1; `limits` контекста совпадает
  с `limits` манифеста.
* `sandyc examples/exit42.sl --llm --verify` (живая проба): код 2, stdout —
  один JSON-объект схемы 3, `E_CLI_USAGE`, `details.option="--verify"`,
  `details.reason="unknown_option"`, `suggestions[0].kind="check_cli_arguments"`;
  stderr пуст.
* `src/bin/slref.rs`: `Options::default().max_steps` = 50 000 000; коды
  0–255 (выход), 2 (CLI/файл/компиляция), 3 (trap SIGFPE), 4 (лимит шагов),
  5 (unsupported/undefined); `std::fs::read_to_string` без лимита;
  `run_program` возвращает `Outcome::{Exit,Trap,StepLimit,Unsupported,Undefined}`,
  `stderr` модели всегда пуст, `steps` считается.
* `src/bin/sldiff.rs` (строки 255–389): собственные `run_elf` (таймаут
  `try_wait` + `kill`, вывод в `run.out`/`run.err`), `compare` (исход и
  stdout побитово, нативный stderr обязан быть пуст) и `run_model` (front-end
  + `run_program`); дефолты `max_steps` 5 000 000, `timeout_ms` 5000; варианты
  `default,no-vec,no-inline,vec-reduce,no-vec-reduce,bounds-check`; repro в
  `docs/repro/stage39`/`docs/repro/stage43` с минимизацией; рабочий каталог
  `env::temp_dir()/sldiff-<pid>` создаётся без приватных прав и снимается в
  конце `main` (при ошибке/панике не гарантируется).
* Модель (`src/interp.rs`, `src/memory.rs`, `src/simd.rs`): L1–L5; `Outcome`
  без лимита вывода (stdout — неограниченный `Vec<u8>`); `MAX_CALL_DEPTH`
  512; `memory::MAX_MEMORY` 256 МиБ (приватная константа); L6 — только
  генератор `slgen`/`sldiff`. Неподдерживаемое: `avx.rsqrt_ps` (и др.
  `SimdError::Unsupported`), внешние/недетерминированные операции
  (`time.now_ns`, `sys.clock_gettime`, `thread.spawn`, `sys.futex_wait/wake`,
  `sys.open/read/write/close/fstat/getdents64`, `sys.socket/setsockopt/bind/
  listen/accept/connect`, `sys.getuid`, `sys.sig_ignore`, `sys.mmap/munmap`
  и т.п.); неопределённое: `i64.ctz 0`, `_start` без `sys.exit`, выход за
  границы памяти. Модель запускает `_start` с `argv[0]="prog"` и без
  аргументов; нативный ELF сейчас получает путь к бинарю как `argv[0]`.
* Лимиты входа: `std::fs::read_to_string` в `src/main.rs` (`compile`),
  `src/context.rs` (локальный контекст), `src/bin/slref.rs` и `src/bin/sldiff.rs`
  (исходник генерируется в памяти) — без ограничения размера. `MAX_NESTING =
  256` в `src/parser.rs` уже закрывает переполнение стека (хотфикс
  22.12.2026, `A46-04` частично). Временные файлы создаются рядом с исходником
  (`.asm`/`.o` при компиляции) и в `/tmp/sldiff-<pid>` (не приватно).
* `OUTCOME`/`Options` используются в `src/bin/slref.rs`, `src/bin/sldiff.rs`,
  `src/interp.rs`, `tests/e2e_stage39.rs`, `tests/e2e_stage43_diff.rs`,
  `tests/model_l3..l5.rs` — при добавлении поля/варианта нужно обновить все
  исчерпывающие `match`/литералы.
* Тесты, пиннящие старое поведение (обновляются явно, без ослабления
  остальных проверок):
  - `tests/e2e_stage46.rs::ai_cli_gaps_probed_on_live_binary` (строки 100–108):
    `--verify` в списке отсутствующих флагов (`E_CLI_USAGE`, код 2) — после
    этапа 50 проверка относится только к `--explain`/`--compile`;
  - `tests/e2e_stage47.rs` (строки 599–600, 672–684): `source_bytes` is null,
    `ai_commands` требует `--verify`;
  - `tests/e2e_stage48.rs` (строки 937–965): `capabilities.verify` false,
    точная строка `"\"verify\":false"` в порядке полей;
  - `tests/e2e_stage44.rs:623`, `tests/e2e_stage49.rs:948` и `tests/e2e_stage48.rs:649`:
    проверяют `E_IO` с `details.operation="read"`/`path` — дополнение
    `details.reason` их не ломает, но точные `details` в `e2e_stage49`
    (полнота `details`) нужно проверить и при необходимости обновить;
  - `tests/e2e_stage39.rs`, `tests/e2e_stage43_diff.rs`, `tests/model_l3..l5.rs`:
    `Outcome`/`Options` — добавить `OutputLimit`/`max_output_bytes` arm;
  - `USAGE_TEXT` в `src/main.rs`: осталась устаревшая строка «JSON-отчёт
    схемы v2» (этап 49 не поправил справку) — исправить на «схемы 3» и
    добавить описание `--verify`/лимитов/политики.

## Подтверждённые пробелы (подлежат закрытию)

1. **`A46-03` (P1)**: нет `--llm --verify`/машинного отчёта верификации;
   `slref` и `sldiff` раздельно, их сравнение и запуск ELF не переиспользуются;
   `slgen`/L6 доступны только через стенд; модель L1–L5 с явными исключениями.
2. **`A46-04` (P1)**: нет предела размера входа (2 МиБ), таймаута/лимита
   памяти компиляции (в верификаторе), таймаута/лимита памяти/лимита вывода
   ELF, лимита вывода модели; нет явной политики исполнения сгенерированных
   бинарников; временный каталог не приватный и не гарантирует очистку;
   path traversal через имя входа/каталог repro не проработан; malformed
   JSON проверяется только для обычного отчёта, не для верификации.
3. **`A46-10` (частично)**: контракт отчёта верификации схемы 1 (порядок
   полей, статусы, детерминизм, границы значений) валидируется тестами;
   формальные JSON Schema-файлы и единый валидатор остаются этапу 53.

## Объём и порядок работ

### 1. Лимиты и безопасное чтение входа (`src/limits.rs`, всегда)

- Новый модуль `src/limits.rs` (без внешних крейтов):
  - `pub const MAX_SOURCE_BYTES: u64 = 2_097_152;`
  - `pub fn read_source_limited(path: &Path) -> Result<String, Diagnostic>`:
    открыть файл, читать не более `MAX_SOURCE_BYTES + 1` байт
    (`Read::take`), проверить UTF-8; ошибки — `DiagnosticCode::Io`
    (`Stage::Io`, код `E_IO`) с существующими `details.operation="read"`,
    `details.path` и новым `details.reason`:
    `too_large` (+ `details.limit="2097152"`), `invalid_utf8`,
    `not_found`, `permission_denied`, `io_error`; сообщения понятные,
    без паники на каталог/спецфайл/битый ввод. Для `too_large` чтение не
    продолжается после `limit+1` байта (никаких гигантских `Vec`/`String`).
  - `pub struct TempDir` — приватный временный каталог с RAII `Drop`:
    имя `sandyc-verify-<pid>-<nanos>-<attempt>` в `std::env::temp_dir()`;
    создание через `create_dir` (не следует по существующему пути/симлинку;
    коллизия → следующая попытка), права `0700`
    (`std::os::unix::fs::PermissionsExt`); Drop делает `remove_dir_all`
    (ошибки игнорирует, но путь убирает); тест проверяет существование и
    отсутствие после успеха/ошибки. Временные файлы внутри — только
    фиксированные имена (`program.sl`, `prog`, `prog.asm`, `prog.o`,
    `compile.out`, `compile.err`, `run.out`, `run.err`), без имени
    пользовательского файла.
  - `pub fn safe_stem(input: &Path) -> String` — только ASCII
    `[A-Za-z0-9_-]`, максимум 40 символов, иначе `"program"`; для имён в
    `--repro-dir` (никогда не допускать `/`, `\`, `..`, NUL).
  - `pub fn write_new(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, io::Error>`
    — запись с `create_new(true)` (не перезаписывает и не идёт по симлинку),
    при существующем имени суффикс `.1`..`.99`; ошибка, если все заняты.
- Интегрировать в `src/main.rs::compile`, `src/context.rs` (локальный
  контекст) и `src/bin/slref.rs`: заменить `fs::read_to_string` на
  `read_source_limited`; для `sandyc` ошибка `E_IO` попадает в обычный
  отчёт схемы 3 (код 1) и в `--llm --verify` (код 1, отчёт схемы 1 с
  `diagnostics`), для `slref` — сообщение `slref: error: …` и код 2.
- `--max-source-bytes` не вводится: предел 2 МиБ действует всегда (решение
  этапа; максимальный существующий `.sl` — `projects/raytracer/raytracer.sl`
  27 153 Б). `--context` на файле >2 МиБ даёт локальный контекст с ошибкой
  `E_IO` (как раньше на нечитаемом файле) и `status: "error"`.
- Проверка: 2 МиБ + 1 байт отвергается за миллисекунды без большого
  выделения (тест с файлом-гигантом, в т.ч. из одних пробелов/комментариев);
  файл ≤2 МиБ читается; битый UTF-8 → `invalid_utf8`; каталог вместо файла →
  `io_error`/`io_error`-код без паники; существующие тесты `E_IO` проходят.

### 2. Лимит вывода модели (`src/interp.rs`, `src/memory.rs`)

- В `interp::Options` добавить `pub max_output_bytes: u64` (0 = без
  ограничения); `Options::new(max_steps)` ставит 0, добавить
  `pub fn with_max_output_bytes(mut self, bytes: u64) -> Self`. Значение по
  умолчанию для `slref`/существующих тестов — 0 (поведение не меняется).
- В `Outcome` добавить `OutputLimit`; в местах записи в `stdout`
  (`print.i64`/`print.hex64`/`print.f64`/`print.str`) проверять
  `stdout.len() + chunk.len() > max_output_bytes` (при ненулевом лимите) и
  возвращать `Err::OutputLimit`, который `run_program` превращает в
  `Outcome::OutputLimit`; `RunResult.stdout` остаётся неполным (до лимита) —
  в отчёте верификатора это видно как `model.status="output_limit"`.
- Сделать `memory::MAX_MEMORY` публичной (`pub const MAX_MEMORY: u64 =
  268_435_456;`) и экспортировать в `spec::limits.verification.model_memory_bytes`;
  смысл модели не меняется.
- Обновить все исчерпывающие `match Outcome`/`Options`:
  `src/bin/slref.rs` (`OutputLimit` → `slref: limit: превышен лимит вывода`,
  код 4; `Options { .. }` через `Options::new`), `src/bin/sldiff.rs`
  (`run_model`: `OutputLimit` → ошибка модели «превышен лимит вывода»),
  `src/interp.rs`, `tests/e2e_stage39.rs`, `tests/e2e_stage43_diff.rs`,
  `tests/model_l3.rs`, `tests/model_l4.rs`, `tests/model_l5.rs` (новый
  вариант не должен менять существующих ожиданий).
- Unit-тесты в `src/interp.rs`: программа с `print.i64` в цикле при
  `with_max_output_bytes(16)` даёт `Outcome::OutputLimit`, `steps <
  max_steps`, `stdout.len() <= 16`; без лимита (0) — прежний `Exit`;
  `SLREF`-эквивалент поведения по умолчанию не изменился.

### 3. Общий движок выполнения/сравнения (`src/verify.rs`, новый)

- Новый модуль `src/verify.rs` — единственный владелец механики
  верификации; `src/bin/sldiff.rs` переводится на его примитивы без
  изменения CLI, формата вывода, дефолтов и repro-протокола (важно:
  `sldiff` не получает новых обязательных лимитов и остаётся `ok=4 fail=0`
  в CI на L1–L6):
  - `pub enum Verdict { Exit(i32), Signal(i32), Timeout, MemoryLimit,
    OutputLimit }` (или эквивалент с `Timeout/Limit` отдельно от
    `Exit/Signal`), `pub struct RunOutcome { verdict, stdout, stderr }`;
    `sldiff` сохраняет свои `Verdict::{Exit,Signal,Timeout}` и текущие
    сообщения — либо общие типы с методом `describe()` для `sldiff`, либо
    тонкая обёртка; решение зафиксировать в коде и тестах `e2e_stage43_diff`.
  - `pub struct RunLimits { timeout_ms: u64, memory_bytes: u64,
    max_output_bytes: u64 }` (`0` = без лимита; `sldiff` передаёт
    `memory_bytes: 0, max_output_bytes: 0, timeout_ms: cfg.timeout` —
    поведение стенда не меняется; верификатор передаёт все три).
  - `pub fn run_elf_limited(exe: &Path, workdir: &Path, limits: &RunLimits) -> Result<RunOutcome, String>`:
    stdin `Stdio::null()`, stdout/stderr — файлы `run.out`/`run.err` в
    `workdir`; `env_clear()`, `current_dir(workdir)`, `.arg0("prog")`
    (argv[0] совпадает с моделью; аргументов нет); настройка лимитов ядра
    через `pre_exec`/FFI `setrlimit` (без нового крейта, маленький
    `unsafe`-блок с комментариями) для Linux x86-64: `RLIMIT_AS` =
    `memory_bytes` (если не 0), `RLIMIT_CORE=0`, `RLIMIT_CPU` =
    `ceil(timeout_ms/1000)+1` как страховка, `RLIMIT_FSIZE` =
    `max_output_bytes + 4096` (если не 0); ошибка настройки — `spawn`
    ошибка; ожидание с шагом 1 мс: проверять размеры `run.out`/`run.err`
    (если `max_output_bytes != 0` и любой > лимита → kill, wait,
    `Verdict::OutputLimit`), по истечении `timeout_ms` → kill, wait,
    `Timeout`; `spawn` с `ENOMEM` при заданном `memory_bytes` →
    `MemoryLimit`; после завершения читать файлы не более
    `max_output_bytes` байт (обрезать/пометить, чтобы отчёт не раздувался).
    Гарантировать `kill`+`wait` (нет зомби/висящих процессов), удаление
    временных файлов — забота `TempDir`.
  - `pub fn run_model_limited(prog: &Program, max_steps: u64,
    max_output_bytes: u64, args: &[String]) -> RunResult` — тонкая обёртка
    `run_program` с `Options::new(max_steps).with_max_output_bytes(...)`,
    `args` (в верификаторе пустой); `sldiff` использует её с 0 (или свою
    прежнюю) и сохраняет форматирование ошибок.
  - `pub fn compare_observables(model: &ModelOutcome, native: &RunOutcome) -> Comparison`
    — чистая функция, без I/O; сравнивает:
    * `exit_status`: `Outcome::Exit(c)` ↔ `Verdict::Exit(c)` (код выхода),
      `Outcome::Trap(_)` ↔ `Verdict::Signal(8)` (SIGFPE), иной сигнал/
      timeout/limit — расхождение (с указанием `model`/`native`);
    * `stdout`: побайтово (сравнение `Vec<u8>`), при различии — первая
      позиция `offset` (0-based байт), `line`/`column` (1-based в потоке
      stdout, байтовые), байты `model`/`native` (null, если поток
      закончился) и `kind`: `byte_mismatch`/`length_mismatch`;
    * `stderr`: модель всегда пуста; нативный stderr обязан быть пуст;
      непустой — расхождение с `bytes` и preview (≤120 байт, ASCII-escape);
    * `memory_effects`: всегда `status: "not_compared"`,
      `reason: "not_observable"`; в отчёте явно
      `full_equivalence: false`, `scope: ["exit_status","stdout","stderr"]`.
    Возвращает `Comparison { full_equivalence:false, scope, observables,
    differences, equal }`; при `equal=true` `status="verified"` (не
    «эквивалентность вообще»).
  - `pub fn collect_coverage(prog: &Program) -> Coverage` — обход AST
    (детерминированный порядок появления): `operations` (уникальные имена
    операций в порядке появления), `levels_used` по правилам:
    `L2` — всегда (исполнение функций/операторов), `L1` — любая
    скалярная/float/конверсионная/арифметическая операция или `call`/`ret`/
    `print.*`; `L3` — `alloc_aligned`/`load.*`/`store.*`/`ptr.*`,
    `sys.argc`/`sys.argv`, строковые литералы; `L4` — операции
    `vec4i`/`vec4f`/`vec8f`/`vec4d`/`sse.*`/`avx.*`/`aes.*`/`sse4.*`/`crc32c`;
    `L5` — `atomic.*`; `L6` в `levels_used` не входит (генератор, не
    программа). `model_levels: ["L1".."L5"]`, `generator_levels:
    ["L1".."L6"]` — из `spec`/контекста.
    `nondeterministic` — список вхождений `{operation,line,column}` для
    `time.now_ns`, `sys.clock_gettime`, `thread.spawn`, `sys.futex_wait`,
    `sys.futex_wake`; `external_effects` — для внешних системных операций
    (`sys.open`, `sys.close`, `sys.read`, `sys.write`, `sys.fstat`,
    `sys.getdents64`, `sys.socket`, `sys.setsockopt`, `sys.bind`,
    `sys.listen`, `sys.accept`, `sys.connect`, `sys.getuid`, `sys.sig_ignore`,
    `sys.mmap`, `sys.munmap`); `unsupported` — статически известные
    неподдерживаемые моделью операции (`avx.rsqrt_ps`), остальные
    `Unsupported` ловятся при запуске модели. Списки констант — в
    `src/verify.rs`, сверяются тестом с `BUILTIN_OPS`/`spec` (ни одного
    несуществующего имени; полнота покрытия классов).
  - `pub struct VerifyLimits { compile_timeout_ms, compile_memory_bytes,
    run_timeout_ms, run_memory_bytes, max_steps, max_output_bytes }` с
    дефолтами из `src/spec.rs` (см. §4) и валидацией диапазонов;
    `policy: ExecutePolicy { allow_exec: bool }` (по умолчанию `false`);
    `pub fn run_verify(input: &Path, limits: &VerifyLimits, policy:
    ExecutePolicy, repro_dir: Option<&Path>) -> (String, i32)` — оркестрация
    и сериализация отчёта (см. §4), только через `limits.rs`/`TempDir`/
    `compare_observables`.
- `src/bin/sldiff.rs` после рефакторинга: удалить дублирующие `run_elf`,
  `compare`, `run_model`/их внутренности, вызывать общие функции; сохранить
  CLI (`--seed/--count/--level/--sandyc/--variants/--repro-dir/--max-steps/
  --timeout-ms/--no-inline-fns`), дефолты, тексты ошибок/`MISMATCH`,
  минимизацию и repro-файлы; `sldiff --level 1..6 --count 4 --seed 9000`
  в CI должен дать те же `ok=4 fail=0`. Добавить/сохранить тест
  `tests/e2e_stage43_diff.rs`, что вывод `sldiff` L1–L6 и repro-протокол не
  изменились.

### 4. CLI `--llm --verify` и отчёт схемы 1 (`src/main.rs`, `src/verify.rs`)

- Синтаксис:
  ```
  sandyc <файл.sl> --llm --verify [--allow-exec]
         [--compile-timeout-ms N] [--compile-memory-bytes N]
         [--timeout-ms N] [--memory-bytes N] [--max-steps N]
         [--max-output-bytes N] [--repro-dir DIR]
  ```
  `--verify` допустим только с `--llm` (или эквивалентным
  `--diagnostics=json`); без JSON-режима — `E_CLI_USAGE` (код 2) с
  `details.option="--verify"`, `details.reason="verify_requires_json_mode"`,
  `suggestions[0].kind="check_cli_arguments"`. `--verify` несовместим с
  `--check`, `-S`, `-o`, `--context`, `--dump-spec`, `--dump-capabilities`,
  `--token-budget`, `-v`, `--bounds-check`, `--no-inline`, `--no-vec`,
  `--vec-reduce` — `E_CLI_CONFLICT` (код 2) с `flag="--verify"`,
  `conflicts_with=<флаг>` и suggestion `check_cli_arguments`. Флаги
  `--allow-exec`, лимиты и `--repro-dir` без `--verify` — `E_CLI_USAGE`
  (`option`, `reason="requires_verify"`). Ошибки CLI в JSON-режиме
  печатают существующий отчёт схемы 3 (код 2, stderr пуст) — как у
  `--context`/`--dump-capabilities`.
- Дефолты и диапазоны (константы в `src/spec.rs`, экспортируются в
  `limits.verification`):
  `DEFAULT_VERIFY_COMPILE_TIMEOUT_MS=10_000` (1..=600_000),
  `DEFAULT_VERIFY_COMPILE_MEMORY_BYTES=536_870_912` (1..=8_589_934_592),
  `DEFAULT_VERIFY_TIMEOUT_MS=5_000` (1..=600_000),
  `DEFAULT_VERIFY_MEMORY_BYTES=268_435_456` (1..=8_589_934_592),
  `DEFAULT_VERIFY_MAX_STEPS=5_000_000` (1..=1_000_000_000),
  `DEFAULT_VERIFY_MAX_OUTPUT_BYTES=1_048_576` (1..=67_108_864);
  `--max-source-bytes` нет (всегда `MAX_SOURCE_BYTES`). Некорректное
  значение — `E_CLI_USAGE` с `option`/`value`/`reason="invalid_value"`.
- Политика исполнения: **по умолчанию запрещено**. Без `--allow-exec`
  нативный ELF не компилируется и не запускается; отчёт:
  `status:"denied"`, `reason:"execution_denied"`, `policy.execute=false`,
  `native.status="not_run"`, `comparison.observables[*].status=
  "not_compared"`, `reason:"execution_denied"`, код 1. С `--allow-exec`
  `policy.execute=true`, `policy.flag="--allow-exec"`, `policy.default="deny"`.
  Модель выполняется в обоих случаях (безопасна и ограничена шагами/выводом;
  исключения — `unsupported`/`nondeterministic` — до неё). Отчёт никогда не
  утверждает, что программа безопасна; `--allow-exec` — осознанное согласие
  запускать сгенерированный ELF под лимитами, без OS-песочницы (см. Границы).
- Порядок оркестрации `run_verify`:
  1. `read_source_limited` (2 МиБ, UTF-8): ошибка → отчёт схемы 1
     `status:"error"`, `reason:"source_too_large"|"io_error"`,
     `diagnostics:[E_IO схемы 3]`, `model/native.status="not_run"`, код 1.
  2. Front-end в текущем процессе (`lexer::tokenize`, `parser::parse`,
     `sema::check`) — ошибки → `status:"error"`, `reason:"compile_error"`,
     `diagnostics` — массив схемы 3 (через `diagnostic::render_diagnostics`),
     `model/native.status="not_run"`, код 1; артефакты не создаются.
  3. `collect_coverage`: при непустых `nondeterministic`/`external_effects`
     → `status:"nondeterministic"`, `reason:"nondeterministic_operation"|
     "external_effect_operation"`, `model/native.status="not_run"`,
     сравнение не выполняется, код 1 (нативный код не запускается даже с
     `--allow-exec`).
  4. Модель `run_model_limited` с `DEFAULT_VERIFY_MAX_STEPS` и
     `max_output_bytes`: `Unsupported` → `status:"unsupported"`,
     `reason:"model_unsupported"`; `Undefined` → `status:"unsupported"`,
     `reason:"model_undefined"`; `StepLimit` → `status:"limit"`,
     `reason:"model_step_limit"`; `OutputLimit` → `status:"limit"`,
     `reason:"model_output_limit"`; во всех этих случаях `native.status=
     "not_run"`, сравнение — `not_compared` с причиной, код 1.
     `Exit`/`Trap` → `model.status="completed"|"trap"`, `outcome`, `exit_code`,
     `signal=8` для trap, `steps`.
  5. Если `!policy.execute` → `denied` (см. выше), модель в отчёте есть,
     натив не компилируется.
  6. Компиляция нативного ELF в `TempDir`: дочерний процесс —
     `std::env::current_exe()` (сам `sandyc`) с аргументами
     `--llm -o <temp>/prog <temp>/program.sl`, `cwd=<temp>`,
     `env_clear()`, stdin null, вывод в файлы; `pre_exec`/`setrlimit`:
     `RLIMIT_AS=compile_memory_bytes`, `RLIMIT_CORE=0`,
     `RLIMIT_FSIZE=max(compile_output_limit, ...)` (вывод ребёнка
     ограничен, например 4 МиБ, чтобы отчёт не раздувался); ожидание с
     wall-таймаутом `compile_timeout_ms` (шаг 1 мс, kill+wait при
     превышении). Таймаут → `status:"timeout"`, `reason:"compile_timeout"`,
     `native.status="compile_timeout"`; `ENOMEM`/сигнал при лимите памяти →
     `status:"limit"`, `reason:"compile_memory_limit"`, `native.status=
     "compile_memory_limit"`; ненулевой выход/ошибка `nasm`/`ld` →
     `status:"error"`, `reason:"compile_failed"`, `native.status=
     "compile_error"`, в отчёте `native.error` (`exit_code`, `signal`,
     `preview` ≤200 байт) — без разбора `message`; в `diagnostics` —
     диагностики front-end (пусты, т.к. он уже пройден): сбои кодогенерации
     и инструментов фиксируются в `native.error` и статусе `error`; тесты на
     `compile_error` используют синтаксическую/семантическую ошибку (шаг 2).
  7. Запуск ELF `run_elf_limited` с `run_timeout_ms`, `run_memory_bytes`,
     `max_output_bytes`; `status:"timeout"`, `reason:"native_timeout"`,
     `native.status="timeout"`; `MemoryLimit` → `status:"limit"`,
     `reason:"native_memory_limit"`, `native.status="memory_limit"`;
     `OutputLimit` → `status:"limit"`, `reason:"native_output_limit"`,
     `native.status="output_limit"`; `Exit(code)`/`Signal(s)` →
     `native.status="completed"|"signal"`, `outcome`, `exit_code`/`signal`.
  8. `compare_observables`: если `equal=true` и все статусы ok →
     `status:"verified"`, `reason:null`, код 0; иначе → `status:"mismatch"`,
     `reason:"exit_status_mismatch"|"stdout_mismatch"|"stderr_mismatch"|
     "multiple_mismatches"`, `differences` с позициями, код 1. Timeout/limit
     на этапе 7 — статусы `timeout`/`limit` (не `mismatch`), но в сравнении
     отражается наблюдавшееся (если модель завершилась): например, native
     timeout → observable `exit_status` `mismatch` с `native:"timeout"`;
     общий статус `timeout` приоритетнее.
  9. `--repro-dir DIR`: только при `status` ∈ {`mismatch`, `timeout`,
     `limit`} и участии натива (компиляция/запуск) — сохранить исходник
     байт-в-байт как `<safe_stem>.sl` и отчёт `<safe_stem>.report.txt`
     (текст: `source:`, `compiler:`, `status:`, `reason:`, `differences:`,
     `limits:`; пригоден для `sldiff`-разбора и повторного
     `sandyc --llm --verify <файл> --allow-exec`) через `write_new`
     (`create_new`, суффикс при занятом имени); в `repro` вернуть
     `{"dir":"...","source":"...","report":"...","command":"..."}`;
     при успехе `repro:null`. Ошибка записи → `repro.error`, статус
     сохраняется, код 1. Минимизация в этапе 50 не выполняется (остаётся в
     `sldiff`); каталог по умолчанию — только явный `--repro-dir` (в
     `docs/repro/` ничего не пишется без флага).
- Отчёт верификации — один JSON-объект в stdout, stderr пуст, ровно один
  перевод строки; **схема 1** (`VERIFY_SCHEMA_VERSION = 1` в
  `src/verify.rs`, `kind: "verification"`; не путать с `schema_version` 3
  отчёта сборки). Фиксированный порядок полей верхнего уровня:
  `schema_version`, `kind`, `spec_version`, `compiler_version`, `status`,
  `reason`, `file`, `policy`, `limits`, `coverage`, `model`, `native`,
  `comparison`, `diagnostics`, `repro`. Значения:
  - `schema_version: 1`, `kind: "verification"`, `spec_version: 3`,
    `compiler_version: env!("CARGO_PKG_VERSION")`;
  - `status` ∈ `verified | mismatch | unsupported | nondeterministic |
    denied | timeout | limit | error`; `reason` — строка или `null`
    (перечень выше; для `verified` — `null`);
  - `file` — путь как передан в CLI (lossy UTF-8, экранируется
    `escape_json`); временные пути в отчёт не попадают;
  - `policy`: `{"execute":false,"flag":"--allow-exec","default":"deny"}`;
  - `limits`: объект с фактическими значениями запуска:
    `{"source_bytes":2097152,"compile_timeout_ms":...,"compile_memory_bytes":...,
    "run_timeout_ms":...,"run_memory_bytes":...,"model_max_steps":...,
    "model_max_output_bytes":...,"model_memory_bytes":268435456}` (порядок
    фиксирован; числа целые);
  - `coverage`: `{"model_levels":[...5],"generator_levels":[...6],
    "levels_used":[...],"operations":[...],"nondeterministic":[{"operation",
    "line","column"}],"external_effects":[...],"unsupported":[{"operation",
    "line","column"}]}` (вхождения — в порядке появления в AST;
    `nondeterministic`/`external_effects`/`unsupported` — пустые массивы,
    если нет);
  - `model`: `{"status":"completed|trap|unsupported|undefined|step_limit|
    output_limit|not_run","outcome":"exit|trap|null","exit_code":N|null,
    "signal":8|null,"steps":N}` (для `not_run` — `outcome:null`,
    `exit_code:null`, `signal:null`, `steps:0`);
  - `native`: `{"status":"completed|signal|timeout|memory_limit|
    output_limit|compile_error|compile_timeout|compile_memory_limit|not_run",
    "outcome":"exit|signal|null","exit_code":N|null,"signal":N|null}`;
  - `comparison`: `{"full_equivalence":false,"scope":["exit_status","stdout",
    "stderr"],"observables":[{"name":"exit_status","status":"match|mismatch|
    not_compared","model":"exit:42|null","native":"exit:42|null"},
    {"name":"stdout","status":...,"model_bytes":N,"native_bytes":N},
    {"name":"stderr","status":...,"model_bytes":N,"native_bytes":N},
    {"name":"memory_effects","status":"not_compared","reason":
    "not_observable"}],"differences":[...]}`; элемент `differences`:
    `{"observable":"exit_status|stdout|stderr","kind":"value_mismatch|
    byte_mismatch|length_mismatch|unexpected_stderr","offset":N|null,
    "line":N|null,"column":N|null,"model":"...|N|null","native":"...|N|null,
    "model_preview":"...|null","native_preview":"...|null"}` (preview ≤120
    байт, только для stdout/stderr; позиции — байтовые offset/line/column в
    потоке, не в исходнике);
  - `diagnostics`: массив диагностик схемы 3 (как `render_diagnostics`):
    все диагностики front-end/IO (объём ограничен входом 2 МиБ); для
    `verified`/`mismatch`/`unsupported` — `[]`;
  - `repro`: `null` или `{"dir":"...","source":"...","report":"...",
    "command":"..."}`.
  - Детерминизм: без времени, PID, размеров времени, абсолютных временных
    путей; одинаковые вход/флаги/лимиты и окружение → байт-идентичный JSON
    для `verified`/`denied`/`unsupported`/`nondeterministic`/`compile_error`/
    `error` (для timeout/limit — тот же набор полей, значения по факту).
  - Экранирование: все строки через `escape_json`; путь с `"`, `\`, `\n`,
    управляющими символами и не-UTF-8 байтами (lossy) даёт валидный JSON.
- Коды возврата: `0` только `status:"verified"`; `1` — любой другой статус
  верификации; `2` — ошибка разбора CLI/конфликт/некорректное значение
  (существующий JSON-отчёт схемы 3 в JSON-режиме). `--help` — код 0,
  stdout, как и раньше; в справку добавить `--verify`/`--allow-exec`/
  лимиты/`--repro-dir` и исправить «схему v2» на «схему 3».
- `--dump-spec`/`--dump-capabilities`/`--context`:
  - `src/spec.rs`: `limits_json` — `compiler.source_bytes` =
    `MAX_SOURCE_BYTES` (2097152), `source_bytes_note` = «жёсткий лимит
    размера входного `.sl` (всегда, этап 50)», новый объект
    `"verification":{"compile_timeout_ms":10000,"compile_memory_bytes":
    536870912,"run_timeout_ms":5000,"run_memory_bytes":268435456,
    "model_max_steps":5000000,"model_max_output_bytes":1048576,
    "model_memory_bytes":268435456,"source_bytes":2097152}` (порядок
    фиксирован; ключи `limits` верхнего уровня — `compiler`, `abi`,
    `runtime`, `model`, `verification`); `capabilities_json` — `verify:true`
    (порядок полей `capabilities` не меняется);
    `unsupported_json` — из `ai_commands` убрать `"--verify (этап 50)"`,
    оставить `--explain (этап 51)`, `MCP-сервер (этап 52)`,
    `docs/ai/* (этап 53)`; `spec_version` 3, `report_schema_version` 3.
    `--context` получает новые `limits` автоматически (раздел `limits`
    теперь не содержит `null` и примечания о пробеле A46-04); `--context`
    остаётся схемой 1, `--dump-capabilities` — схемой 1 с `verify:true`.
  - Ожидаемая дельта `--dump-spec`: меняются только `limits` (число+объект),
    `capabilities.verify`, `unsupported.ai_commands`; структура/порядок
    корневых 12 + 7 ключей и каталоги (171 операция, 23 кода) сохраняются;
    новые размер и sha256 манифеста фиксируются в `docs/results.md` после
    реализации (baseline 37 145 Б sha256 `f1a68f04…`).
- Проверки-пробы (обязательны в `tests/e2e_stage50.rs`):
  `examples/exit42.sl`/`02_while_sum.sl`/`memory_roundtrip`/`vec8f_loop` →
  `verified` с ожидаемыми `levels_used` (`["L2"]`, `["L1","L2"]`,
  `["L1","L2","L3"]`, `["L1","L2","L3","L4"]`); повтор — байт-идентичный
  JSON; без `--allow-exec` — `denied`, с `--allow-exec` — `verified`.

### 5. `src/spec.rs`/`scripts/ci.sh`/документация и тесты

- `scripts/ci.sh`: добавить быстрый шаг «Верификация эталона
  (`--llm --verify`)»: запустить `"$SANDYC" examples/exit42.sl --llm
  --verify --allow-exec` во временный файл, проверить код 0 и (через
  `python3 -c` или grep) ровно один JSON-объект с
  `"schema_version":1`/`"kind":"verification"`/`"status":"verified"`,
  пустой stderr, отсутствие временных каталогов `sandyc-verify-*`; плюс
  убедиться, что `sldiff` L1–L6 по-прежнему `ok=4 fail=0`. Шаг должен
  занимать <1 с и не писать в рабочее дерево.
- `tests/e2e_stage50.rs` (новый, 10–12 тестов): схема/порядок полей/
  детерминизм и матч на 4 примерах; отказ политики (без `--allow-exec` нет
  запуска ELF, `denied`, код 1); `unsupported` (`avx.rsqrt_ps`) и
  `undefined` (`i64.ctz 0`) с позициями; `nondeterministic` (`time.now_ns`)
  и `external_effects` (`sys.open`/`sys.mmap`), натив не запускается;
  ошибка компиляции/`source_too_large`/`invalid_utf8`/гигантский вход;
  mismatch/repro (управляемый таймаут + unit-тест `compare_observables` с
  синтетическими `RunOutcome` — реального семантического расхождения в
  текущем компиляторе нет: `sldiff` L1–L6 `ok=4 fail=0`; проверить
  `differences`/offset/line/column, сохранение `<stem>.sl`/`.report.txt`,
  повтор с `--allow-exec`, симлинк/занятое имя/`..` в имени входа не
  ведут к записи вне каталога); таймаут натива (маленький `--timeout-ms` на
  конечном цикле, модель завершается, процесс убит, нет зомби, отчёт
  `timeout`/`native_timeout`); лимиты модели (`--max-steps`,
  `--max-output-bytes`), лимит памяти натива (`--memory-bytes` на
  программе с большим статическим `alloc_aligned` → `limit`/
  `native_memory_limit` без падения верификатора), compile-лимиты
  (`--compile-timeout-ms 1`, `--compile-memory-bytes 1048576`); CLI-конфликты
  и диапазоны (JSON схемы 3, код 2); JSON-валидность при кавычках/переводах
  строк/управляющих символах в пути/сообщениях; закрытие этапа в реестрах
  (`docs/plans/stage-50.md` «завершён», `ROADMAP-AI`, `docs/plans/README`,
  `docs/results.md`, `docs/audit-stage-46.md` A46-03/A46-04).
- Обновить старые тесты осознанно: `e2e_stage46` (убрать `--verify` из
  отсутствующих), `e2e_stage47` (`source_bytes` 2097152 и note,
  `ai_commands` без verify, `limits.verification` 8 ключей),
  `e2e_stage48` (`"verify":true` и порядок полей), `e2e_stage49`
  (проверить полноту `details` `E_IO` с `reason`), `e2e_stage39`/
  `e2e_stage43_diff`/`model_l3..l5` (`OutputLimit`/поле `Options`),
  `e2e_stage44` (при необходимости `reason` в `E_IO` не ломает проверки).
- Документация (обязательные разделы):
  - `SPEC.md`: §10 — новые флаги/политика/коды; новый §10.4 «Верификация
    (`--llm --verify`, схема 1)» с полным описанием полей/статусов/
    сравнения/политики/лимитов/repro; §9.2 — `E_IO.details.reason` и
    `limit`; §13.3 — общие правила сравнения для `sldiff`/верификатора;
    §13.5/§13.6 — `slref`/`sldiff` после переиспользования
    `src/verify.rs`; §10.1/§10.2 — новые `limits`/`capabilities`;
    упомянуть, что `memory_effects` не сравниваются и эквивалентность
    заявляется только для `exit_status`/`stdout`/`stderr`.
  - `STATUS.md`: `facts` через `status.py --write` (новые счётчики
    тестов/файлов/строк, `report_schema_version` 3), раздел этапа 50,
    ограничения (нет OS-песочницы, `--allow-exec` — осознанное согласие,
    модель L1–L5/`L6` только генератор, `memory_effects` не наблюдаются,
    обычная сборка без таймаута, только лимит входа/вложенности),
    приоритеты 51–53, журнал CI-прогонов.
  - `README.md`: команды `--llm --verify [--allow-exec]`/лимиты, таблица
    `src/*` (новые `src/limits.rs`, `src/verify.rs`, строки после `wc`),
    счётчики тестов/«За 50 этапов», раздел «Документация для LLM» и «Итог»,
    `--dump-spec`/`--dump-capabilities`/`--context` обновления.
  - `AGENTS.md`: сценарий «сгенерировал → `--llm --verify` (с
    `--allow-exec` только если политика разрешает)», поля отчёта схемы 1,
    статусы/коды, лимиты/политика, «не заявлять эквивалентность вне
    наблюдаемого», обновление `--llm --check`/`--context` при необходимости.
  - `docs/README.md`, `docs/ci.md` (шаг verify и счётчики), `docs/results.md`
    (раздел «Этап 50 — … — дата»: baseline, схема, лимиты, тесты, CI,
    GitHub Actions), `docs/audit-stage-46.md` (§2/§5.1/§10: `A46-03`
    закрыт, `A46-04` закрыт; `A46-10` — частично), `ROADMAP-AI.md` (этап 50
    закрыт, следующий — 51), `docs/plans/README.md` (таблица: этап 50
    завершён; запись результата), `stage-50.md` (статус и «Результат
    этапа»).

## Границы и решения этапа

- **Не меняются**: кодогенерация, автовекторизация, ABI, грамматика,
  `optimizations`, `report_schema_version` 3, `spec_version` 3, существующие
  коды диагностик (кроме аддитивного `reason` в `E_IO`), новые Rust-крейты
  не добавляются, Sandy Bridge — единственная цель.
- **Схема отчёта верификации — 1** (`kind:"verification"`), независимая от
  схемы отчёта сборки 3; `--dump-spec` остаётся схемой 3 с аддитивными
  изменениями значений/полей (прецедент этапа 48: `spec_version` 3 не
  менялся при добавлении `--dump-capabilities`).
- **Политика исполнения по умолчанию запретительная**: без явного
  `--allow-exec` сгенерированный ELF не компилируется и не запускается;
  модель может исполняться (она ограничена шагами/выводом/памятью), но
  неподдерживаемое/недетерминированное/внешние эффекты отсекаются до
  запуска. `--allow-exec` — согласие на запуск в ограниченной среде
  (rlimit, timeout, cwd `<temp>`, env_clear, stdin null), а не sandbox:
  seccomp/namespaces/контейнеры вне этапа 50; компилятор не заявляет
  безопасность программы по факту компиляции.
- **Обычная компиляция не замедляется**: добавляется только ограниченное
  чтение входа 2 МиБ (O(1) до лимита) и `reason` в `E_IO`; таймауты
  компиляции применяются только в дочернем процессе верификатора.
  Вложенность уже ограничена `MAX_NESTING=256`; интерпретатор —
  `MAX_CALL_DEPTH=512`, `MAX_MEMORY` 256 МиБ, `max_steps`/`max_output_bytes`
  верификатора.
- **Честность сравнения**: память и побочные эффекты не наблюдаются
  (`memory_effects: not_compared`), `full_equivalence:false`; `stdout`
  сравнивается побайтово, `stderr` натива обязан быть пуст, `exit_status`
  учитывает `Trap`↔SIGFPE(8). Позиции расхождений — offset/line/column в
  потоке, а не в исходнике; позиции неподдерживаемых/недетерминированных
  операций — строка/колонка AST (1-based).
- **Нативный argv**: запуск с `.arg0("prog")` и без аргументов, как модель;
  `sys.argc/sys.argv` сравнимы; произвольные аргументы программы в
  верификаторе этапа 50 не поддерживаются.
- **Модель L1–L5**: `avx.rsqrt_ps` и прочие `Unsupported` — явный статус
  `unsupported` с позицией; `i64.ctz 0` — `undefined`; `time.now_ns`/
  `thread.spawn`/futex — `nondeterministic`; внешние syscall-эффекты —
  `external_effects`; покрытие модели расширяется только при доказанной
  необходимости (в этапе 50 не расширяется).
- **Тест «намеренного расхождения»**: в текущем компиляторе известного
  семантического расхождения нет (`sldiff` L1–L6 `ok=4 fail=0`), поэтому
  ветка mismatch/repro проверяется E2E управляемым таймаутом (модель
  завершилась, натив убит по `--timeout-ms`) и unit-тестом
  `compare_observables` с синтетическими `RunOutcome`; это не подмена
  продакшн-данных, а покрытие чистой функции сравнения и записи repro.
- **Repro**: только по явному `--repro-dir`; имена — `safe_stem`, запись
  `create_new` (без перезаписи/симлинков), без минимизации (она остаётся в
  `sldiff`); `sldiff`-совместимость — общий движок и читаемый
  `.report.txt`/исходник; повторный запуск — `sandyc --llm --verify
  <файл>.sl --allow-exec`.
- **Malformed JSON**: компилятор не принимает JSON на входе; этап 50
  гарантирует строгую валидность всех своих JSON-ответов при любых байтах
  входа (экранирование `escape_json`, lossy-пути) и проверяет это
  тестами; формальные JSON Schema/валидатор — этап 53.
- **Риск**: `unsafe`-блок с `setrlimit` — минимальный, только Linux
  x86-64, с тестами отказа (ENOMEM/таймаут); при недоступности
  `pre_exec`/syscall отчёт `error`/`reason:"io_error"`, без паники.
  `RLIMIT_AS` может мешать `ld.so`/Rust-рантайму дочернего компилятора —
  дефолт 512 МиБ и тест с 1 МиБ, статус `compile_memory_limit`.

## Критерии приёмки

- `sandyc examples/exit42.sl --llm --verify --allow-exec` → код 0, ровно
  один JSON-объект схемы 1 (`schema_version:1`, `kind:"verification"`,
  `status:"verified"`, `reason:null`), `model`/`native` совпали по
  `exit_status`/stdout/stderr, `memory_effects` — `not_compared`,
  `full_equivalence:false`, `diagnostics:[]`, `repro:null`, stderr пуст;
  повторный запуск байт-идентичен; `--verify` без `--allow-exec` → код 1,
  `denied`/`execution_denied`, натив не запускается.
- `unsupported` (`avx.rsqrt_ps`), `undefined` (`i64.ctz 0`),
  `nondeterministic` (`time.now_ns`, `thread.spawn`), `external_effects`
  (`sys.open`), `compile_error`/`source_too_large`/`invalid_utf8`,
  `timeout` (натив), `limit` (шаги/вывод модели, память/вывод/компиляция
  натива, таймаут/память компиляции), `mismatch` с `differences` и
  repro-файлами — воспроизводимо подтверждены тестами; эквивалентность вне
  наблюдаемого нигде не заявляется.
- Лимит 2 МиБ действует для `sandyc` (обычная сборка/`--check`/
  `--context`/`--verify`) и `slref`; гигантский вход отвергается быстро и
  без большого выделения; временные каталоги приватны (0700) и удаляются
  после успеха/ошибки; `..`/симлинки/занятые имена не позволяют выйти за
  `--repro-dir`/`TempDir`; нет зомби/висящих процессов после таймаута.
- `sldiff` CLI/вывод/дефолты/repro не изменились, CI L1–L6 `ok=4 fail=0`;
  `sldiff` переиспользует `src/verify.rs` (дублирования `run_elf`/`compare`/
  `run_model` нет).
- `--dump-spec`: `spec_version` 3, `report_schema_version` 3, корневые
  ключи/порядок и каталоги (171/23/23) сохранены; `limits.compiler.
  source_bytes=2097152`, `source_bytes_note` без пробела A46-04,
  `limits.verification` (8 ключей), `capabilities.verify=true`,
  `unsupported.ai_commands` без `--verify (этап 50)`; `--dump-capabilities`
  (`verify:true`) и `--context` (новые `limits`, схема 1) согласованы;
  новый размер/sha256 манифеста и `.asm` = `96772997…` зафиксированы в
  `docs/results.md`.
- Новый `tests/e2e_stage50.rs` (10–12 тестов) и обновлённые старые тесты
  (`e2e_stage46/47/48/49/39/43_diff`, `model_l3..l5`) проходят без
  ослабления; `cargo fmt --check`, `cargo build --release`,
  `env -u DISPLAY cargo test` (все зелёные, счётчики синхронизированы),
  `env -u DISPLAY ./scripts/ci.sh` — `CI OK` (40/40 сборок, ELF/ISA 0,
  детерминизм, `sldiff` L1–L6, новый verify-smoke, `status.py --check`).
- Документация (`SPEC.md` §9.2/§10/§10.4/§13.3/§13.5/§13.6, `STATUS.md`,
  `README.md`, `AGENTS.md`, `docs/ci.md`, `docs/README.md`,
  `docs/results.md`, `docs/audit-stage-46.md`, `ROADMAP-AI.md`,
  `docs/plans/README.md`, `stage-50.md`) обновлена; этап закоммичен и
  запушен, GitHub Actions — success; план этапа 51 не создаётся в этом
  коммите.

## Результат этапа

**Этап завершён 23.12.2026.** Реализовано всё, что запланировано:

* `src/limits.rs` (303 строки): `MAX_SOURCE_BYTES` 2 097 152,
  `read_source_limited` (`E_IO` с `details.reason` ∈ `too_large`/
  `invalid_utf8`/`not_found`/`permission_denied`/`io_error`, `limit` для
  `too_large`, чтение не более `лимит+1` байт), `TempDir` (0700, RAII),
  `safe_stem`, `write_new` (`create_new`, суффиксы `.1`..`.99`, отказ на
  `/`, `\`, `..`, NUL); интегрировано в `main.rs::compile`, `context.rs`,
  `slref.rs`.
* `src/interp.rs`/`src/memory.rs`: `Options::max_output_bytes` (0 — без
  лимита), `with_max_output_bytes`, `Outcome::OutputLimit`; `MAX_MEMORY`
  публичная (268 435 456), экспортируется в `limits.verification.
  model_memory_bytes`.
* `src/verify.rs` (1 731 строка): `Verdict`/`RunOutcome`/`RunLimits`,
  `run_elf_limited` (`setrlimit` RLIMIT_AS/CPU/FSIZE/CORE, wall-таймаут,
  `argv[0]="prog"`, `env_clear`, cwd — TempDir, опрос 1 мс, kill+wait,
  классификация SIGXFSZ/SIGXCPU/сигналов под RLIMIT_AS), `run_model_limited`,
  `outcome_to_run`, `compare_observables` (offset/line/column, preview 120
  байт ASCII-escape, `memory_effects: not_compared`), `collect_coverage`
  (L1–L5, списки `nondeterministic`/`external_effects`/`unsupported`),
  `VerifyLimits`, `ExecutePolicy`, `run_verify` — отчёт схемы 1
  (`VERIFY_SCHEMA_VERSION = 1`, `kind: "verification"`), порядок полей и все
  статусы/причины по плану, `repro` (`--repro-dir`, `<stem>.sl` +
  `<stem>.report.txt`), временные пути из отчёта вычищаются (`<temp>`).
* `sldiff` переведён на `sandyc::verify` (`run_elf_limited` с `memory_bytes:
  0, max_output_bytes: 0`, `run_model_limited(max_steps, 0)`,
  `compare_observables` + прежние тексты сообщений); CLI, дефолты, формат
  вывода и repro-протокол не изменились (CI L1–L6 `ok=4 fail=0`).
* CLI (`src/main.rs`): `--verify`, `--allow-exec`, `--compile-timeout-ms`,
  `--compile-memory-bytes`, `--timeout-ms`, `--memory-bytes`, `--max-steps`,
  `--max-output-bytes`, `--repro-dir`; конфликты `E_CLI_CONFLICT` (flag
  `--verify`), `E_CLI_USAGE` (`verify_requires_json_mode`, `requires_verify`,
  `invalid_value`); справка обновлена и исправлена строка «схемы v2» →
  «схемы 3».
* `src/spec.rs`: `limits.compiler.source_bytes` 2097152 (примечание без
  `A46-04`), `limits.verification` (8 ключей), `capabilities.verify` true,
  `unsupported.ai_commands` без `--verify (этап 50)`; `spec_version` 3 и
  `report_schema_version` 3 сохранены; `--dump-spec` 37 371 Б, sha256
  `8a546eb9936ff7efc689849f517ee9b797982a3737ff5655657b2504a7c2c6d1`.
* `scripts/ci.sh`: шаг 10 «Верификация эталона (`--llm --verify`)» — смоук на
  `examples/exit42.sl` (TMPDIR — приватный `target/ci-work/verify-tmp`),
  проверка кода 0, одного JSON-объекта схемы 1 `status: "verified"`, пустого
  stderr и отсутствия временных каталогов.
* Тесты: `tests/e2e_stage50.rs` (13 тестов), unit-тесты `src/limits.rs` (5) и
  `src/interp.rs` (2); обновлены `e2e_stage46` (список отсутствующих команд
  без `--verify`), `e2e_stage47` (`source_bytes` 2097152, `limits.
  verification` 8 ключей, `ai_commands` без `--verify`), `e2e_stage48`
  (`verify: true`, порядок полей, следующий этап 51), `e2e_stage49`
  (`E_IO.details.reason`). Всего **425 passed, 0 failed, 64 suites**
  (410 интеграционных + 15 unit, 58 файлов тестов); `status.py --write`
  (`tests: 425`, `test_files: 58`, `src_files: 22`, `src_loc: 22596`).
* Кодоген/ABI/автовекторизация/грамматика/`optimizations` не менялись:
  `.asm` 27 базовых исходников побайтово совпал со сборкой HEAD до
  изменений (сводный sha256 `38866c225f8e3329232fbffe6dd1368abf8665e1f6b55718b1c7345da6161656`; эталон
  `96772997…` из плана относился к старой версии `projects/snake/snake.sl`
  до коммита `d64a618`); `CI OK` (44/44 сборки,
  `check-elf` 44/0, детерминизм, `sldiff` L1–L6, verify-smoke); GitHub
  Actions — success (run 51407200051, `98a83e4`; первый прогон 51406815834
  выявил зависимость таймаут-теста от скорости раннера — исправлено).
* Документация: `SPEC.md` (§9.2, §10, §10.1–10.4, §13.3–13.6), `STATUS.md`,
  `README.md`, `AGENTS.md`, `docs/ci.md`, `docs/README.md`,
  `docs/results.md`, `docs/audit-stage-46.md` (A46-03/A46-04 закрыты,
  A46-10 частично), `ROADMAP-AI.md` (этап 50 закрыт, следующий — 51),
  `docs/plans/README.md`.

**Отклонения от плана (сверено с реальным репозиторием):**

* `examples/exit42.sl` содержит `i64.add` и, по правилу «L1 — скалярные/
  арифметические операции», даёт `levels_used: ["L1","L2"]` (в плане было
  ожидание `["L2"]`, несовместимое с правилом и с `02_while_sum.sl`); в
  тестах зафиксированы фактические уровни. Примеров `memory_roundtrip` и
  `vec8f_loop` в `examples/` нет (это имена встроенных примеров `--context`);
  вместо них проверяются `exit42`, `02_while_sum`, `03_vec8f` и
  `demo_report` (L1–L4, непустой stdout).
* Дочерний компилятор получает не полностью пустое окружение: `env_clear()`
  плюс минимальные `PATH`/`HOME` и `SANDY_NASM`/`SANDY_LD` — иначе `sandyc` не
  находит `nasm`/`ld` (в плане `env_clear()` без исключений).
* `native.error.preview` дополнительно санитизируется (путь TempDir →
  `<temp>`) — иначе абсолютный временный путь из JSON-отчёта компилятора
  нарушал бы детерминизм отчёта.
* `--verify` конфликтует и с `--strip` (в списке плана его не было);
  `compile_failed` в тесте управляется `SANDY_NASM=/bin/false` (реального
  сбоя кодогенерации в текущем компиляторе нет).
* Лимит `--memory-bytes` на большом статическом буфере классифицируется как
  `native_memory_limit` по `ENOMEM` при `spawn` или сигналу SIGSEGV/SIGKILL/
  SIGABRT под `RLIMIT_AS`; без лимита сигналы остаются расхождением.
