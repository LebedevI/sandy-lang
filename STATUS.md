# Статус проекта SandyLang

Сводка проверяемого состояния компилятора `sandyc` для LLM и людей. Машинные
блоки `facts` и `bench` ниже генерируются скриптом
[`scripts/status.py`](scripts/status.py): `--write` перегенерирует оба блока,
`--check` (шаг обязательного CI, [`scripts/ci.sh`](scripts/ci.sh)) сверяет блок
`facts` с фактическим состоянием сборки и списком тестов. Рукописный текст вне
маркеров скрипт не изменяет; история этапов и замеров — в
[`docs/results.md`](docs/results.md).

## Факты сборки

<!-- status:facts:begin -->
- version: 3.1.0
- target: linux/x86_64 (sandybridge; features: x86-64-v2, AVX, SSE4.2, AES-NI, PCLMULQDQ, POPCNT; forbidden: AVX2, FMA, BMI1, BMI2, AVX-512, VAES)
- spec_version: 5
- report_schema_version: 3
- types: 11
- operations: 176
- diagnostic_codes: 22
- diagnostic_catalog: 22
- optimization_categories: 4
- optimization_reasons: 12
- optimization_catalog: 12
- tests: 738 (integration: 596, unit: 142)
- test_files: 71
- examples: 6
- projects: 16
- benchmarks: 7
- src_files: 54
- src_loc: 42679
<!-- status:facts:end -->

## Реализованные возможности

* Язык на S-выражениях: типы `i64`, `u64`, `f32`, `f64`, `ptr`, `vec4i`,
  `vec4f`, `vec8f`, `vec4d`, `void`; статическая типизация без неявных
  приведений; полная спецификация — [`SPEC.md`](SPEC.md).
* Компилятор на чистом Rust без внешних crate: `.sl` → AST → sema →
  `AST → IR → ir::inline → ir::loops → lowering` (единственный путь,
  E58-07; старый AST-кодоген и AST-оптимизации удалены) → NASM `.asm` →
  `nasm` + `ld` → статический ELF64 без libc, детерминированная сборка
  (`.asm` и ELF побайтово повторяются).
* Кодогенератор под Intel Xeon E3-1270 (Sandy Bridge, AVX 1.0): глобальный
  аллокатор регистров **Linear Scan** на типизированном IR (liveness/Live
  Intervals → `regalloc.rs`/`RegAllocMap` → эмиттер `emit_ra.rs`; пулы 14 GPR
  / 16 XMM-YMM, 12/14 аллоцируемых, callee-saved для `crosses_call`, spill в
  кадр), `cmov` для простых ромбов, `inline fn` и автоинлайнинг (`--no-inline`).
* Автовекторизация `f64`/`f32`-циклов: поэлементная (`applied_elementwise`),
  ветвления через AVX-маски (`applied_masked`), редукции сумм под `--vec-reduce`
  (`applied_reduction`); отключается `--no-vec` и под `--bounds-check`.
* Память и системные вызовы: статические буферы `alloc_aligned`, `sys.mmap`/
  `munmap`, `sys.argv`, файлы, сокеты (`socket`/`bind`/`listen`/`accept`/...),
  время; опциональная проверка границ `--bounds-check` (нарушение — PANIC 101).
* Многопоточность: `thread.spawn` (clone), атомарные операции `atomic.*`
  (выравнивание проверяется всегда), futex (wait/wake), `sys.exit` как
  `exit_group`.
* Скалярные IR-проходы и единый явный конвейер (этап 62, 27.12.2026):
  `src/ir/pipeline.rs` (`PASS_ORDER` — 10 стабильных ID: 6 прежних в прежнем
  порядке, затем `constant_folding`, `algebraic_simplification`,
  `copy_propagation`, `dead_code_elimination`; `PipelineOptions
  { bounds_check, disabled, verify_each_pass }`, `optimize_module`)
  вызывается явно в `main` после `ir::inline`/`ir::loops` и до
  `backend::active().emit_ir`; `lower::generate_ir` только проверяет
  `ir::verify` и понижает IR, `ir::opt::optimize*` и `--llm --explain`
  используют тот же конвейер. `verify_each_pass` по умолчанию `false`
  (замер: +0.047…+21.6 мс, 33–114 % к `emit_ir`; финальный `ir::verify`
  в `lower`/`main` всегда, `verify_func_known` без клонирования модуля).
  Публичный флаг `--opt-disable <id,...>` (с `trim`, повтором-объединением;
  `E_CLI_USAGE` `missing_value`/`invalid_value`/`unknown_opt_pass`;
  несовместим с `--check`/`--verify`/`--opt-report`/`--explain`/`--context`/
  `--dump-spec`/`--dump-capabilities` — `E_CLI_CONFLICT`). Новые проходы:
  `constant_folding` (блочная таблица `known`, только скалярные `i64`
  через `interp::eval` при `Ok`; trap не сворачивается),
  `algebraic_simplification` (безсостоятельные тождества `i64` белого
  списка без `0-x`/`x*0`/`/0`/`%0`), `copy_propagation` (локальная таблица
  `rep` с инвалидацией записей, подстановка в `Branch`/`Ret`, слот `dst`
  не подставляется в собственный `Assign` — закрытие регресса
  `b7_mask_f32` +9.1 %), `dead_code_elimination` (итеративно до
  неподвижной точки; чистые `Const`/`Copy`/`MulAddConst`/`Select`/`Builtin`
  без `div`/`rem`; `Eval`/`Call`/`Spawn`/`load.*`/`alloc_aligned` не
  удаляются, CFG и `SIGFPE` сохранены). `sldiff --extra-variant
  'NAME=ARGS'` (повторяемый; `all` — объединённый список; без `--variants`
  — 6 встроенных; ошибки — код 2) для pass-differential; `--llm --explain`
  — 12 видов/11 записей `passes[]`. 700 тестов (560 интегр. + 140 unit),
  75 suites; `--dump-spec` прежний (38 792 Б, sha256 `c4dda67d…`);
  pass-differential и `diff-fuzz` — 0 расхождений; `bench/vs_c` 7/7
  (`baseline.json` не перезаписан).
* Расширенный бенч-набор и perf-гейт (этап 64, E64-01/E64-02 завершены):
  `--suite extended` (`x1–x9` × 5 вариантов) с отдельными
  `extended_results.json`/`extended_REPORT.md`, необязательные события perf
  `branch-misses`/`cache-misses`/`page-faults` (`null` и причина при
  недоступности), extended baseline схемой 1 только по явному `--baseline PATH`;
  шумный `cycles`/x9 `wall_ms` после одного retry: ratio в допуске — warning
  (`ok_noisy`), ratio выше порога — `INCONCLUSIVE`/2, baseline spread >10%
  отклоняется. Core `b1–b7`/`baseline.json` не меняются; этап 64 завершён
  28.12.2026 (738 тестов / 78 suites, core 7/7, extended run — `PASS`).
* Машинный интерфейс для LLM: `--llm` = `--diagnostics=json`, JSON-отчёт схемы 3
  (`schema_version` 3: диагностика с `code`/`kind`/`severity`/`stage`/`message`/
  `span`/`details`/`recommendation`/`suggestions` — `suggestions` с полями
  `kind`/`description`/`safe`/`certainty`/`example`, 21 вид, 1–3 элемента,
  вычисляются только из `code`+`details`; у всех 22 кодов непустые `details`),
  манифест `--dump-spec` схемы 5 (`spec_version` 5, `report_schema_version` 3):
  12 ключей схемы 2 + `grammar`, `semantics`, `memory`, `limits`,
  `vectorization`, `unsupported`, `capabilities`, `registers` (пулы цели);
  `operations[].category`, `diagnostic_catalog[].stages`; `--llm --dump-spec`
  разрешён; `-h`/`--help` всегда в stdout с кодом 0.
* Структурированные диагностики и исправления (этап 49,
  [`src/suggestions.rs`](src/suggestions.rs)): `suggestions` — только
  рекомендательные (исходник не изменяется, флага `--fix` нет); `safe=true`
  лишь для снятия `inline` (`fix_inline_function`), `certainty` —
  `certain`/`speculative`; `did_you_mean` (Левенштейн ≤ 2, единственный
  ближайший), `reason`-теги, `after_line`/`after_column`,
  `first_line`/`first_column`, `found`/`found_kind`/`expected`, `env`;
  каскады устранены (ошибки типизации не считают поток завершённым,
  `void`/зарезервированные объявления без вторичных ошибок, одна
  синтаксическая диагностика на битую форму).
* Контекстная помощь для LLM (этап 48, [`src/context.rs`](src/context.rs)):
  `--llm --context [<файл.sl>] [--token-budget N]` — глобальный и локальный
  контекст схемы 1 (12 разделов `context`: `target`, `limits`, `grammar`,
  `types`, `rules`, `memory`, `vectorization`, `unsupported`,
  `diagnostics_catalog`, `operations`, `examples`, `source`; 5 встроенных
  исполняемых примеров); бюджет токенов `ceil(len_utf8(JSON)/4)` в диапазоне
  `256..=200000` (по умолчанию 4000) с детерминированным усечением по 13
  приоритетам и `truncated_sections`; `--dump-capabilities` (схема 1,
  совпадает с `--dump-spec.capabilities`). Контекст строится только из данных
  компилятора (`spec`/`sema`/`lexer`/`parser`/`ast`/`diagnostic`),
  неизвестные операции помечаются в `unknown_operations`, артефакты не
  создаются.
* Верификация и безопасность недоверенного ввода (этап 50,
  [`src/verify.rs`](src/verify.rs), [`src/limits.rs`](src/limits.rs)):
  `sandyc <файл.sl> --llm --verify [--allow-exec]` — один JSON-объект схемы 1
  (`schema_version: 1`, `kind: "verification"`) со статусами `verified`/
  `mismatch`/`unsupported`/`nondeterministic`/`denied`/`timeout`/`limit`/
  `error`; сравнение эталонной модели L1–L5 с нативным ELF по
  `exit_status`/`stdout`/`stderr` (`full_equivalence: false`,
  `memory_effects: not_compared`), `coverage` (уровни, операции,
  `nondeterministic`/`external_effects`/`unsupported` с позициями),
  `differences` с `offset`/`line`/`column`/preview, `repro` при
  расхождении/таймауте/лимите (`--repro-dir`). Политика по умолчанию
  запретительная (`--allow-exec` — компиляция/запуск ELF под `setrlimit`,
  таймаутом, приватным `TempDir` 0700 и `env_clear`; не песочница ОС);
  лимиты изменяются флагами `--compile-timeout-ms`, `--compile-memory-bytes`,
  `--timeout-ms`, `--memory-bytes`, `--max-steps`, `--max-output-bytes`;
  жёсткий лимит входа 2 МиБ действует всегда (`E_IO` с `details.reason` ∈
  `too_large`/`invalid_utf8`/`not_found`/`permission_denied`/`io_error`);
  `sldiff` переведён на общие примитивы `verify` без изменения CLI и
  протокола; `interp::Outcome::OutputLimit` и `Options::max_output_bytes`.
* Описание цели сборки (этап 55, [`src/target/`](src/target/mod.rs)):
  `TargetDescription` — единственный источник истины о платформе (ОС, `arch`,
  микроархитектура, `features`/`forbidden`, ширина вектора 256, кэш-линия 64,
  ABI, синтаксис NASM, пулы 14 GPR / 16 XMM-YMM, скретч `rcx`/`r11` и
  `xmm14`/`xmm15`, заголовок `.asm`); профиль `sandybridge` — в
  `src/target/sandybridge.rs`; `target::active()` — точка выбора. Кодоген,
  `spec` (`--dump-spec`), `context`, `sema`, диагностика, `suggestions`, `simd`
  и справка читают профиль; `--dump-spec` и `.asm` не изменились побайтово;
  тест-страж запрещает некомментарные литералы цели вне `src/target/`.
* Backend и платформа (этап 56): трейт `sandyc::backend::Backend` (`name`,
  `target`, `emit`; `Artifact`, `EmitOptions`, `active()` → `X86_64`),
  кодогенератор в `src/backend/x86_64/` (`codegen.rs` перенесён 1:1; `abi.rs`,
  `registers.rs`, `runtime.rs`, `peephole.rs` — выделенные блоки),
  `src/codegen.rs` — совместимый реэкспорт. Тулчейн (`nasm -f elf64`, `ld`,
  `--strip`, `SANDY_NASM`/`SANDY_LD`, `find_tool`) — в
  `src/platform/linux_x86_64.rs` (`ToolRun`, `assemble`, `link`); frontend и
  эталонная модель не содержат x86-сущностей (страж `tests/e2e_stage56.rs`).
  Поведение, `.asm` и `--dump-spec` не изменились.
* Отчёт об оптимизациях и контур замера (этап 57): `sandyc <файл.sl> --llm
  --opt-report` — схема 1 `kind: "optimization_report"` (`src/optreport.rs`):
  заметки `vectorize` с `strategy` (`avx_256`/`masked`/`reduction`/`scalar`),
  `span`/`loop_span`, `target`, `options`, `summary`,
  `estimated_speedup: null`, `diagnostics` схемы 3; артефактов не создаёт;
  `capabilities.opt_report: true` (19 полей). `scripts/opt-loop.sh`
  (+`scripts/opt_loop.py`): гейты `--llm --verify --allow-exec` и `sldiff`
  L1–L6, совпадение вывода, медиана `taskset` (7 повторов), порог 2 %,
  JSON `optimization_loop`; документация — `docs/optimization-loop.md`.
  Новых преобразований и операций нет.
* Измерительный контур отбора кандидатов (этап 63, E63-02, 27.12.2026):
  `scripts/opt-loop.sh` (`scripts/opt_loop.py`) переведён на схему 2
  (`schema_version: 2`, `kind: "optimization_loop"`): компиляция ELF,
  парный семантический гейт `slcmp` при заданном baseline (эквивалентность
  только на тестовых входах: `full_equivalence: false`, `equivalence_basis`
  `"tested_inputs"`/`"not_checked"`, пользовательские `--cases`, `--inputs`
  24 по умолчанию, `prog_args` как кейс `cli-args`, явный `--repro-dir`),
  опциональный `--compiler-sldiff` (по умолчанию выключен), честный замер
  `instructions` (`perf stat`) / `wall_ns` под `taskset` с шумовым контролем
  (`--min-wall-ms` 30, `--max-spread` 0.10, `--noise-factor` 2.0) и
  `measured_noisy` вместо `accepted`; коды 0 (`accepted`/`measured`),
  1 (`rejected`/`measured_noisy`), 2 (CLI/IO), 3 (`gate_failed`); убийство
  группы процессов по таймауту; документация — `docs/optimization-loop.md`,
  `SPEC.md` §13.8.
* Эталонный драйвер итераций цикла (этап 63, E63-03, 27.12.2026):
  `scripts/opt-driver.sh` (`scripts/opt_driver.py`) — внешний драйвер поверх
  `opt-loop` без LLM API внутри: источники кандидатов (явный список,
  `--candidate-dir` верхнеуровневых `*.sl` в лексикографическом порядке,
  `--generator` для `/bin/sh -c` с `OPT_ITER`/`OPT_OUT`/`OPT_RUN_DIR`/
  `OPT_SEED` и плейсхолдерами `{out}`/`{iter}`/`{seed}`/`{run_dir}` через
  `shlex.quote`), бюджеты `--max-iters` 10 / `--time-budget-s` 300 /
  `--per-attempt-timeout-s` 120 / `--gen-timeout-s` 60 с убийством группы
  процессов (`SIGKILL`, `attempt_timeout`), sha256-дедупликация
  (`skipped_duplicate`, `duplicate_of` `"baseline"`/`"attempt-NNNN"`), единый
  набор входов судьи (`--inputs`/`--seed`/`--cases`) при отдельном `OPT_SEED`
  генератора (`--gen-seed` + номер попытки − 1), недоверчивая проверка
  отчёта `opt_loop` (`accepted` только при валидной схеме 2 с
  `full_equivalence: false`, `gates.pair.ok == true`, `checked_cases > 0` и
  числовом `improvement`; иначе `gate_contract_violation` без права на
  победу), победитель `best.sl` по максимальному `improvement` (при
  равенстве — ранняя попытка) и артефакты `attempts/attempt-NNNN/`
  (`candidate.sl`, `opt-loop-report.json`, `repro/`), `journal.jsonl`
  (`start`/`attempt`/`finish`, `flush` после строки), `report.json`
  (`schema_version: 1`, `kind: "optimization_driver"`, `status: "ok"`,
  `full_equivalence: false`, `counts` == `items_processed`); коды 0/2/130;
  детали — `docs/optimization-loop.md` §5, `SPEC.md` §13.8.
* Типизированное IR (этап 58, E58-01): `src/ir/` (`types`/`inst`/`block`/
  `builder`/`verify`/`dump`, позже `liveness.rs` E61-01) — `AST → IR` после
  `inline`/`vectorize` и верификация (типы, арность, определённость,
  достижимость, запрещённые целью операции; 21 код ошибки) перед
  `backend::active().emit`; ошибка IR — внутренняя ошибка кодогенерации
  `ir_build_failed`/`ir_verify_failed` — `E_CODEGEN` исключён из публичного
  каталога в E61-04a, reason `scratch_exhausted` удалён).
* Понижение IR → x86_64 и флаг `--ir` (E58-02): `src/backend/x86_64/lower.rs`
  (`codegen::lower::generate_ir`), `Backend::emit_ir`; путь по умолчанию
  по-прежнему AST-кодоген байт-в-байт прежний, `.asm` `--ir` детерминирован,
  `stdout`/код возврата ELF совпадают с default (29/29, `sldiff` L1–L6).
* IR-проходы оптимизаций (E58-03): `src/ir/opt.rs` (`optimize`):
  `canonicalize_commutative`, `fuse_mul_add` → `Rvalue::MulAddConst`,
  `coalesce_left_spine`, `select_diamonds` → `Rvalue::Select`,
  `hoist_loop_invariants`; верификатор/дамп/lowering знают новые формы,
  `generate_ir` прогоняет `optimize` + повторный `verify`; путь по умолчанию
  байт-в-байт не изменился, `--ir` эквивалентен по поведению; оставшиеся
  оптимизации AST-кодогена — предмет E58-05…E58-06 (удаление старых копий —
  E58-07).
* IR-инлайн (E58-04): `src/ir/inline.rs` (`ir::inline::run`) — явные
  `inline fn` и автоинлайнинг на IR (клонирование слотов/блоков, `Ret` →
  блок продолжения); на `--ir` AST-инлайн пропускается, IR-инлайн идёт после
  `check_ir` с повторным `verify`; путь по умолчанию байт-в-байт не изменился,
  `--ir` эквивалентен по поведению (29/29, `sldiff` L1–L6).
* IR-векторизация (E58-05): `src/ir/loops.rs` (естественные циклы по CFG,
  восстановление тела `Val`/`StmtIr`, `analyze`/`run`, `lower_plan`) +
  `src/ir/plan.rs` (`Elem` по ширине вектора цели, стратегии
  `avx_256`/`masked`/`reduction`, 12 причин отказа и точные `span`,
  алиас-анализ по IR); lowering плана добавляет preheader (broadcast-ы,
  нулевые аккумуляторы, guard) и блоки `vec_enter`/`vec_header`/`vec_body`/
  `vec_exit`/финализация редукции, исходный цикл остаётся скалярным хвостом.
  На `--ir` AST-векторизация пропускается (`ir::loops::run` после
  `ir::inline`), `--opt-report` строит заметки через `ir::loops::analyze` и
  остаётся побайтово прежним; путь по умолчанию байт-в-байт не изменился
  (`.asm` 29/29 = `0cc6fde1…`), `--ir` эквивалентен по поведению (29/29
  verify, `sldiff` L1–L6 24/24).
* Текстовые пепхолы (E58-06): `src/backend/x86_64/peephole.rs` (`line_rw`,
  `deferred_insert_offset`, `stmt_blocks_deferred`) оставлен явно помеченным
  временным текстовым этапом только AST-кодогена (обслуживает
  `try_deferred_increment`, опирается на промотированные регистры; на `--ir`
  не используется, удалить/заменить при E58-07). Решение зафиксировано
  замером: `b1_int` при отключении 400 834 919 → 493 983 661 тактов (+23 %),
  остальные в шуме; пробный IR-проход перестановки инкремента на стековом
  `--ir`-lowering выигрыша не дал. Поведение и `.asm` не изменились.
* Спецификация разделена на три контракта (E59-01 / 59а, 25.12.2026):
  [`SPEC.md`](SPEC.md) — язык (типы, грамматика, формы, семантика, память,
  диагностика, CLI, модель); [`docs/spec/target-sandybridge.md`](docs/spec/target-sandybridge.md)
  — ISA, лимиты, запреты SIGILL, стоимость инструкций;
  [`docs/spec/platform-linux-x86_64.md`](docs/spec/platform-linux-x86_64.md) —
  ABI, syscall, `--bounds-check`, ELF и рантайм. Разделы `SPEC.md` §1/1.1,
  §6.9, §7.1–7.2, §8 сохранены заголовками-указателями и прежней
  нумерацией; код компилятора и `.asm`/`--dump-spec` не менялись;
  `e2e_stage47` сверяет лимиты/запреты с суммой контрактов, добавлены 8
  тестов `e2e_stage59`; 506 тестов, 69 suites.
* Переносимые операции `vec.*` и ADR-001 (E59-02, 25.12.2026): принят
  [`ADR-001`](docs/architecture/adr-001-vec-types-and-128bit-target.md) —
  `vec4i`/`vec4f`/`vec8f`/`vec4d` не зависят от цели; на 128-битном target
  `vec8f`/`vec4d` легализуются расщеплением на два 128-битных регистра
  (`ir::types::requires_split`), а не запрещаются. Слой 1 — `vec.add`,
  `vec.mul`, `vec.load`, `vec.store`, `vec.splat` (`src/vec.rs`) с семантикой
  по типу (wrapping i32, IEEE float, невыровненные load/store, `splat` с
  `elem(T)`), вывод `T` из операнда и контекста (`expr_ty_hint`), без новых
  кодов диагностики; слой 2 (`sse.*`/`avx.*`/`aes.*`/`sse4.crc32c`) сохранён.
  В IR операция остаётся `vec.*`, на Sandy Bridge понижается в те же
  sse/avx-инструкции; `--dump-spec` схема 4 (`operations` 176,
  `type_parameter`/`type_arguments`, 38 126 Б), `simd::eval_vec`,
  `interp::eval_hint`, `context` (пример на `vec.*`), `slgen` L4 (все четыре
  типа); golden `.asm`/ELF прежних программ не изменены. Тесты:
  `tests/e2e_stage59b.rs` (10 тестов) + unit-тесты `vec.rs`/`ir::types`;
  519 тестов, 70 suites.
* Журналы объяснений оптимизаций (E51-01, 26.12.2026): additive-API без
  изменения поведения/IR/`.asm` — `ir::loops::{analyze_explained,
  run_explained}` → `LoopExplanation { note, affected, target_forms, alias,
  alias_checked }`, `Plan.alias_checked`; `ir::inline::run_logged` →
  `(usize, Vec<InlineSite>)` (`function`, `span`, `callee`,
  `kind: explicit|auto`); `ir::opt::optimize_logged` → `(Stats, Vec<PassSite>)`
  с 6 стабильными id проходов (`commutative_canonicalization`,
  `mul_add_fusion`, `left_spine_coalescing`, `select_diamond`,
  `loop_invariant_hoisting`, `latch_increment_deferral`), `sites.len()` ==
  сумме `Stats`; `analyze`/`run`/`optimize`/`optimize_opts` сохраняют
  сигнатуры; 5 unit-тестов (`opt` 2, `inline` 1, `loops` 2); 524 теста, 70
  suites; `.asm` 29/29 и `--dump-spec` побайтово совпали.
* Объяснение оптимизаций, библиотечная часть (E51-02, 26.12.2026):
  `src/explain.rs` (548 строк, `pub mod explain` в `lib.rs`) — схема 1
  `kind:"explain"`: `catalog()` (8 видов оптимизаций, 12 причин, 6 кодов
  ограничений, `target`) и `build(path, Options)` (`scope:"file"`:
  `candidates[]` с `affected`/`target_forms`/`alias`/`constraints`/
  `estimated_speedup:null`, `passes[]` — 7 проходов со `sites`, `summary` с
  `passes_applied`, `diagnostics` схемы 3; ошибки — `status:"error"`, пустые
  `candidates`/`passes`, `ok:false`); `constraints_for` — исчерпывающий
  маппинг 12 причин; конвейер `lexer → parser → sema → ir::build → verify →
  inline::run_logged → verify → loops::run_explained → verify →
  opt::optimize_logged → verify`; 5 unit-тестов; CLI-флаг `--explain` —
  E51-03; 529 тестов, 70 suites.
* CLI `--llm --explain` (E51-03, 26.12.2026): `--explain` в `parse_args`
  (`verify` → verify-only → `--opt-report` → `--explain` → `--dump-spec` →
  `--dump-capabilities` → `--context` → `--token-budget` → `missing_input`),
  конфликты `E_CLI_CONFLICT` с `-o`/`-S`/`--check`/`--dump-spec`/`--context`/
  `--dump-capabilities`/`--token-budget`/`-v`/`--bounds-check`/`--strip`/
  `--verify`/`--opt-report` и с `--no-inline`/`--no-vec`/`--vec-reduce` без
  файла (`conflicts_with:"input"`), вне JSON-режима — `E_CLI_USAGE`
  `explain_requires_json_mode`; `main()` печатает `explain::catalog()` или
  `explain::build(...)`, код 0/1, артефактов нет; справка обновлена;
  `capabilities.explain: true` (19 полей), `ai_commands` без `--explain`
  (MCP и `docs/ai/*`); `--dump-spec` 38 099 Б sha256 `b235aa4b…`;
  `e2e_stage55`/`e2e_stage58`/`e2e_stage47`/`e2e_stage48`/`e2e_stage50`/
  `e2e_stage57` обновлены, `e2e_stage46` (A46-06: `--explain` убран из
проб-пробелов); 529 тестов, 70 suites.
* Тесты этапа 51 и смоук CI (E51-04, 26.12.2026): `tests/e2e_stage51.rs`
  (9 тестов — каталог/детерминизм, применённые стратегии и формы, все 12
  причин с точными span/affected/alias/constraints, 7 проходов и сайты
  инлайна, реальные программы и slgen L6 seed 1..3, ошибки без артефактов,
  CLI-конфликты/capabilities/эталоны sha256 `--opt-report` и отчёта сборки,
  сверка `target_forms` с `.asm`, SPEC/README/STATUS/ci.md/ci.sh);
  `scripts/ci.sh` — шаг «Объяснение оптимизаций» (`explain-src`); SPEC §9.3/
  §10/§10.6; 538 тестов, 71 suites, 65 тест-файлов.
* Этап 51 завершён (E51-05, 26.12.2026): `--llm --explain` (схема 1,
  `kind: "explain"`) — каталог 8 видов/12 причин/6 ограничений и файловый
  отчёт (13 полей кандидата, `passes[]` из 7 проходов со `sites`, `summary`);
  `capabilities` — 19 полей с `explain: true`, `ai_commands` — MCP (52) и
  `docs/ai/*` (53); `--dump-spec` 38 099 Б sha256 `b235aa4b…`; SPEC §9.3,
  §10, §10.1, §10.3, §10.5, §10.6, §13.1; закрыт `A46-06`; 539 тестов (484
  интеграционных + 55 unit), 71 suites, 65 тест-файлов; `.asm` 29/29, `--opt-report` и отчёт сборки
  схемы 3 побайтово равны HEAD `d7ee9bf`; `scripts/ci.sh` — `CI OK`.
* Этап 52 завершён (26.12.2026): MCP-сервер `mcp/sandy-mcp` — отдельный
  опциональный stdlib-скрипт (Python 3, без зависимостей, вне `src/` и
  `Cargo.toml`), JSON-RPC 2.0 stdio (`initialize`/`ping`/`tools/list`/
  `tools/call`, уведомления без ответа, batches отвергаются), 6 инструментов
  (`dump_spec`, `context`, `check`, `compile`, `verify`, `explain`) вызывают
  `sandyc` фиксированным argv и возвращают его JSON без изменений
  (`structuredContent` + `content[0].text`); пути разрешаются внутри `--root`
  (`path_outside_root`/`invalid_path`), произвольные флаги не принимаются,
  лимиты 1 048 576 Б на сообщение / 8 388 608 Б на вывод / `--timeout-ms`
  1..=600000 (по умолчанию 60000), коды ошибок инструментов `invalid_path`,
  `path_outside_root`, `sandyc_not_found`, `spawn_failed`, `timeout`,
  `output_too_large`, `invalid_output`; `verify` исполняет ELF только при
  `--allow-exec` у сервера (политика этапа 50); `capabilities.mcp: true`
  (19 полей), `unsupported.ai_commands` = `["docs/ai/* (этап 53)"]`,
  `--dump-spec` 38 065 Б sha256 `e38770df…` (`spec_version` 4,
  `report_schema_version` 3 не менялись); SPEC §10.7,
  `docs/ai/agent-integration.md`, смоук CI «MCP-сервер (`mcp/sandy-mcp`)»;
  `tests/e2e_stage52.rs` (11 тестов); 550 тестов (495 интеграционных + 55
  unit), 72 suites, 66 тест-файлов; `.asm` 29/29 не изменились.
* Этап 53 завершён (26.12.2026): каталог `docs/ai/*` по ARCH.md §11
  (`README.md` с компактным системным промптом, `language-overview.md`,
  `generation-guide.md`, `diagnostics.md`, `verification.md`,
  `optimization.md`, `agent-integration.md`), генерируемые
  `language-spec.json`/`capabilities.json` (`scripts/ai-docs.py --write/--check`,
  шаг CI «AI-документация и примеры»), исполняемые `examples/` (7 корректных +
  4 некорректных, `manifest.json`); `capabilities.docs_ai: true` (19 полей),
  `unsupported.ai_commands: []` (пустой), `--dump-spec` 38 039 Б sha256
  `51f4744b…`, версия `3.1.0` (релиз **v3.1.0**); сквозной сценарий ARCH.md §18
  автоматизирован (`tests/e2e_stage53.rs`, 9 тестов); AGENTS.md и SPEC.md
  согласованы с `docs/ai/*`; 559 тестов (504 интеграционных + 55 unit),
  73 suites, 67 тест-файлов; замер компиляции: old/new медиана
  6.9→6.7 мс (`examples/02_while_sum.sl`) и 26.82→27.06 мс (+0.9 %,
  `projects/mlp_engine/mlp_engine.sl`), `.asm` побайтово прежний.
* IR-путь по умолчанию (E58-07, 25.12.2026): удалены `src/inline.rs`,
  `src/vectorize.rs`, `src/backend/x86_64/peephole.rs` и AST-кодоген в
  `codegen.rs`; флаг `--ir` убран из CLI (неизвестная опция, код 2);
  `--llm --opt-report` использует `ir::loops::analyze`; IR-верификатор
  обязателен на каждом шаге (`ir_build_failed`/`ir_verify_failed`). Golden
  `.asm` по умолчанию: `02_while_sum` `a2c910f1…`, `03_vec8f` `304c14ed…`,
  сводный sha256 29 файлов `66220289…`; `--dump-spec` 37 389 Б `89ee73d8…`.
  `bench/vs_c/check.py`: все 7 бенчмарков в допуске (инструкции ≤ 1.002×,
  такты 0.971–1.003×); `sldiff` L1–L6 24/24; CI OK.
* Объяснимость автовекторизации: заметки `optimizations` с точным `span`
  операции, `loop_span` цикла, категориями `applied`/`unsafe`/`unsupported`/
  `not_implemented` и стабильными причинами отказа.
* Эталонная модель семантики (`slref`, уровни L1–L5), генератор программ
  (`slgen`, уровни L1–L6), differential-стенд `sldiff` (6 вариантов компиляции,
  сохранение seed, минимизация failing case).
* Прикладные проекты в `projects/` (MLP-инференс и обучение, ML-рантайм с
  CRC32C, Мандельброт, трассировщик, HTTP-сервер, N-body, синтезатор, fastgrep,
  snake, X11-окно) и сравнительный стенд с GCC `bench/vs_c` (одна команда
  `python3 bench/vs_c/run_all.py`; расширенный набор этапа 64 —
  `python3 bench/vs_c/run_all.py --suite extended`: `x1–x9` × 5 вариантов,
  отдельные extended-артефакты, доп. события perf и явный `--baseline PATH`).
* Обязательный CI: `scripts/ci.sh` локально и `.github/workflows/ci.yml` в
  GitHub Actions — fmt, build, `cargo test`, 44/44 сборок проектов и примеров,
  ELF/ISA, детерминизм, ограниченный `sldiff` L1–L6, `status.py --check`.

## Известные ограничения

* **Целевой CPU — только Sandy Bridge** (x86-64-v2 + AVX 1.0 + SSE4.2 + AES-NI +
  PCLMULQDQ + POPCNT). AVX2, FMA, BMI1/BMI2, AVX-512, VAES/VPCLMULQDQ запрещены:
  sema отвергает такие операции с `E_SEMA_UNSUPPORTED_INSTRUCTION`, а
  `scripts/check-elf.py` статически проверяет дизассемблер.
* **Модель памяти и `--bounds-check`** (полностью — [`SPEC.md`](SPEC.md) §7.1–7.2):
  проверяется попадание в ЛЮБОЙ зарегистрированный диапазон, объектной
  идентичности нет (выход из буфера A в соседний B формально легален); кадры
  стека не проверяются; `sys.open` и другие C-строки без длины не проверяются;
  таблица живых `mmap`-отображений — 64 записи, частичный `munmap`
  консервативно снимает запись целиком; `--bounds-check` — диагностический
  инструмент, а не полная memory safety (гонки данных, утечки и логические
  ошибки индексации не ловятся). Без флага выход за границы — тихая порча.
* **ABI-лимиты:** не более 6 целочисленных и 8 векторных/плавающих параметров
  на функцию (проверяется в sema), стек-кадры и вызовы по System V AMD64;
  `_start` без параметров и только `void`.
* **`inline fn`:** допустим ровно один `ret` последним оператором; вызов в
  условии `while` запрещён; рекурсия запрещена (включая обычные функции);
  `alloc_aligned` в `inline fn` отвергается; `inline fn` нельзя передать в
  `thread.spawn` (намеренный запрет `sema::spawn_ty`).
* **Автовекторизация:** поддерживаются только `f64`/`f32`-циклы; 12 стабильных
  причин отказа (`--dump-spec`, `SPEC.md` §9.3); целочисленные поэлементные
  циклы (`not_implemented_integer_elementwise`) и float→int-конверсии
  (`not_implemented_float_to_int`) не векторизуются; условные записи и загрузки
  в ветвях отвергаются (`conditional_store`, `conditional_load`); битовая
  точность редукций с `--vec-reduce` не гарантируется (меняется порядок
  округления float).
* **Диагностика и AI-интерфейс:** предупреждений (warnings) нет — только
  ошибки; команда `--llm --explain` реализована (этап 51), MCP-сервер
  `mcp/sandy-mcp` реализован (этап 52, `capabilities.mcp: true`, полный
  контракт — SPEC §10.7 и `docs/ai/agent-integration.md`), полный каталог
  `docs/ai/*` не создан (этап 53; есть только `docs/ai/agent-integration.md`);
  `--context`
  возвращает срез по бюджету токенов (при 4000 по умолчанию полный
  `operations`/`diagnostics_catalog`/`examples` усекаются, полный набор —
  `--token-budget 200000`); у компилятора нет таймаута и лимита памяти
  (обычная сборка не замедляется), но есть жёсткий лимит размера входа 2 МиБ
  (`src/limits.rs`, всегда, `E_IO.reason: "too_large"`) и предел вложенности 256
  (`parser::MAX_NESTING`, `E_PARSE_INVALID_FORM` с `details.depth`/
  `max_depth`); таймауты/лимиты памяти применяются только в дочерних
  процессах верификатора; машинная грамматика, правила sema, модель
  памяти и лимиты экспортируются в `--dump-spec` схемы 4 (этапы 47, 59б), контекст и
  `capabilities` — схемами 1 (этап 48), схема отчёта 3 — `suggestions` и
  полные `details` (этап 49), отчёт верификации — схемой 1
  `kind: "verification"` (этап 50); предложения исправлений носят
  рекомендательный характер (автоприменения нет, `safe` не гарантирует
  корректность); формальные JSON Schema-файлы не создавались — машинные
  контракты закреплены `language-spec.json`/`capabilities.json` этапа 53 и
  тестами `e2e_stage47/48/49/50/51/53`; каталог `docs/ai/*` создан (этап 53:
  [`docs/ai/README.md`](docs/ai/README.md), компактный системный промпт,
  генерируемые `language-spec.json`/`capabilities.json`, исполняемые
  `examples/`); пробелы `A46-01…A46-12` — в
  [`docs/audit-stage-46.md`](docs/audit-stage-46.md).
* **Верификация (`--llm --verify`):** `--allow-exec` — осознанное согласие
  запускать сгенерированный ELF в ограниченной среде, а не OS-песочница
  (seccomp/namespaces/контейнеры не используются); модель покрывает L1–L5
  (L6 — только генератор `slgen`/`sldiff`), вне модели остаются `time.*`,
  `cpu.*`, `thread.spawn`, `sys.futex_*`, файловые/сетевые syscall'ы и
  `avx.rsqrt_ps` (статусы `nondeterministic`/`unsupported`); память и побочные
  эффекты не наблюдаются (`memory_effects: not_compared`,
  `full_equivalence: false`); `verified` означает совпадение только
  `exit_status`/`stdout`/`stderr`; произвольные аргументы программы
  не поддерживаются (`argv[0] = "prog"`); под `--memory-bytes` сигналы
  SIGSEGV/SIGKILL/SIGABRT/`ENOMEM` при `spawn` классифицируются как
  `native_memory_limit`; `--repro-dir` пишет файлы только при
  `mismatch`/`timeout`/`limit` с участием натива и не перезаписывает
  существующие имена (суффиксы `.1`..`.99`).

## Технический долг

| Пункт | Статус | Комментарий |
|---|---|---|
| `A36-07` — явная модель эффектов инструкций и владения регистрами | Открыт, отложен | Точечные исправления этапов 37–38 достаточны; архитектурная переработка не оправдана текущими дефектами |
| `A36-09` — сверка `SPEC.md` с кодом | Закрыт в этапе 45 | Сверены §7.1–7.2, §8.1, §9, §10, §11; расхождений с кодом и тестами не найдено, статус — `docs/audit-stage-36.md` §10 |
| `b3_collatz` (O5, peeling) | Отрицательный результат | Алгоритм-специфично (peeling Collatz), в кодоген не принято |
| `--explain-vectorization` | Отложен | Отдельный флаг не добавлялся: причины отказа уже в `optimizations` JSON-отчёта схемы 3 |
| MCP-сервер | Закрыт в этапе 52 | Отдельный stdlib-скрипт `mcp/sandy-mcp` (JSON-RPC 2.0 stdio): 6 инструментов поверх CLI (`dump_spec`/`context`/`check`/`compile`/`verify`/`explain`), корень путей `--root`, политика исполнения этапа 50 (`--allow-exec` только у сервера), таймаут/лимиты/коды ошибок; SPEC §10.7, `docs/ai/agent-integration.md` |
| Документация `docs/ai/*` (A46-08) | Закрыт в этапе 53 | Каталог ARCH.md §11: компактный системный промпт, обзор языка, руководство генерации, диагностика, верификация, оптимизации, MCP; генерируемые `language-spec.json`/`capabilities.json` (`scripts/ai-docs.py --check`), исполняемые `examples/` по `manifest.json`; `tests/e2e_stage53.rs` |
| `tests/e2e_stage25.rs::self_bench_speeds_up` | Порог >35 GFLOPS | На целевом Sandy Bridge 53–56 GFLOPS; скоростной порог вынесен в локальный `scripts/check-perf-local.sh` (`SANDYC_PERF_ASSERT=1`), в `cargo test` проверяется структура и корректность бенча |
| `bench/vs_c` и расширенный `sldiff` вне CI | Осознанно | Нет гарантированного `perf stat` на GitHub-раннере; core и extended `bench/vs_c` запускаются локально (extended — отдельно `--suite extended` с явным baseline), `sldiff` — расширенные прогоны |
| `bench/vs_c/RESULTS.md` | Исторический отчёт 10.12.2026 | Актуальные медианы — `docs/results.md` и генерируемый `bench/vs_c/REPORT.md` |

## Покрытие тестами

Число тестов, unit/интеграционных и файлов — в генерируемом блоке `facts`
выше. Состав прогона: E2E по этапам (сборка и запуск настоящих ELF),
регрессии аудита, дифференциальные и модельные L1–L5, стенд `sldiff`,
дарвинг-инварианты CLI/JSON, проверки ссылок и закрытия этапов
(`tests/e2e_stage45.rs` сверяет `STATUS.md` с живым состоянием). Полный
список прогонов, замеров и приёмочных чисел — в
[`docs/results.md`](docs/results.md).

## Бенчмарки

<!-- status:bench:begin -->
Последний прогон стенда: 2026-12-28T14:11:36+00:00, git `176128d` (dirty: да), медианы из `bench/vs_c/results.json`:

| Бенчмарк | sandy инструкции | c_O2_sb инструкции | sandy такты | c_O2_sb такты |
|---|---|---|---|---|
| b1_int | 1200234266 | 1200366512 | 413818742 | 416670325 |
| b2_dot | 287000415 | 278915643 | 418101334 | 424063521 |
| b3_collatz | 797822811 | 566501168 | 687499504 | 622978326 |
| b4_axpy_f64 | 295444539 | 295399853 | 394279616 | 398896665 |
| b5_scale_f32 | 295998782 | 295649857 | 349635748 | 350550215 |
| b6_dot_f64 | 184695392 | 590224416 | 336197502 | 596578118 |
| b7_mask_f32 | 541761797 | 4029176499 | 398682062 | 1696439614 |
<!-- status:bench:end -->

Методика: `taskset -c 2` (или `0-3` для многопоточных), минимум/медиана из
нескольких прогонов, `perf stat` по одному событию за запуск; полный отчёт
стенда — `bench/vs_c/REPORT.md` (генерируется), сводка этапов — в
[`docs/results.md`](docs/results.md).

## CI и воспроизводимость

Обязательный локальный прогон — `scripts/ci.sh`; то же в GitHub Actions
(`.github/workflows/ci.yml`), описание шагов и ограничений — в
[`docs/ci.md`](docs/ci.md). Последние успешные прогоны `master`: run 52103320632 (`1b881a5`, этап 62 —
скалярные IR-проходы и единый конвейер, этап завершён), run
51967647705 (`75ca84f`, план этапа 61 — docs), run
51942848007 (`78cbab6`, этап 54 E54-08 — документация ловушек, этап завершён),
run 51940575166 (`cb34c93`, этап 54 E54-07 — f32-литералы),
run 51938036952 (`b99e4ab`, этап 54 E54-06 — стандартная библиотека),
run 51936164584 (`9538dd7`, этап 54 E54-05 — импорт файлов),
run 51932109816 (`65588e2`, этап 54 E54-04 — константы `const`),
run 51929350734 (`45eafdd`, этап 54 E54-03 — области видимости),
run 51925280051 (`2f62b4f`, этап 54 E54-02 — спил и liveness),
run 51922685458 (`8cbd22f`, релиз v3.1.0, этап 53 E53-01…E53-08 — этап завершён),
run 51922688358 (тег `v3.1.0`), run 51921363033 (`d9cc88a`, план этапа 53),
run 51912082341 (`6f49a3f`, этап 52 E52-01…E52-04 — MCP-сервер, этап завершён),
run 51909030790 (`475c31a`, docs этапа 51), run
51908821236 (`475c31a`, этап 51 E51-05 — этап завершён), run 51904307498 (`5f94f5d`, этап 51 E51-04), run 51902864215 (`26ede89`, этап 51 E51-03), run 51901192520 (`750b06d`, этап 51 E51-02), run 51899789768 (`250e182`, этап 51 E51-01), run 51896489426 (`35d18d8`, этап 59 E59-02), run 51826059693 (`87efd04`, этап 59 E59-01), run 51824753239 (`d1d2759`, docs этапа 58), run 51824491525 (`cf31dad`, этап 58 E58-07), run
51818895922 (`4cf44da`, этап 58 E58-06), run 51816527270 (`d2839e4`, этап 58 E58-05), run 51797063700 (`40863a7`, этап 58 E58-01), run 51602436426 (`7105090`, этап 57), run
51598639222 (`3bfab69`, этап 56), run
51595162695 (`fbe9a69`, этап 55), run
51407200051 (`98a83e4`, этап 50), run 51396021781 (`4271ceb`, E54-01), run
51354226288 (`5f9309e`, этап 49), run 51347812355 (`63446b9`, этап 48),
run 51101662075 (`641cf08`, этап 47), run 51096928621 (`459f4bb`, этап 46);
ранее — run 51085135176 (`151afa3`, docs этапа 45), run 51084165869
(`6b1a950`, релиз v3.0.0), run 51084170120 (тег `v3.0.0`), run 51065416057
(`3a7c344`, этап 44). Закреплённый тулчейн —
[`rust-toolchain.toml`](rust-toolchain.toml) (Rust 1.100.1), версии внешних
инструментов печатаются в логе шага 1.

## Ближайшие приоритеты

1. Этап 59 завершён (E59-01 / E59-02, 25.12.2026): три контракта
   (`SPEC.md`, `docs/spec/target-sandybridge.md`,
   `docs/spec/platform-linux-x86_64.md`), ADR-001 по `vec8f`/`vec4d` и
   переносимые `vec.*`; следующий по RFC — этап 60 (ARM64/NEON,
   экспериментальный backend; предусловия — IR и семантика `vec.*`). Этап 61
   **завершён 27.12.2026** (E61-01…E61-05; план —
   [`docs/plans/stage-61.md`](docs/plans/stage-61.md)): liveness и Live
   Intervals на IR, пулы caller/callee-saved и клобберы, Linear Scan со spill
   и hole-aware интервалами (`regalloc.rs`), эмиттер `emit_ra.rs` по
   `RegAllocMap`, удаление `CAP_SCHEDULE`/продвижения слотов/LIFO-скретч-пула
   и старого механизма кодогена; `--dump-spec` схема 5 (`registers`), каталог
   22 кода / 18 `kind`; номер 60 (ARM64) сохраняется за ARM64. Дальнейшая дорога
   утверждена 27.12.2026: [`docs/plans/ROADMAP-NEXT.md`](docs/plans/ROADMAP-NEXT.md)
   (этапы 62–67: скалярные оптимизации IR и конвейер, честный судья `opt-loop`,
   бенчмарки/perf-гейт, векторизация по спросу, фаззинг/надёжность, опциональный DX);
   этап **62** завершён 27.12.2026 (план [`docs/plans/stage-62.md`](docs/plans/stage-62.md),
   итоги — [`docs/results.md`](docs/results.md)); этапы **63** и **64** завершены
   локально 28.12.2026 (парный компаратор `slcmp`, схема 2 `opt-loop`, драйвер
   итераций; extended suite `x1–x9` × 5 и устойчивый к шуму extended-гейт —
   [`docs/plans/stage-64.md`](docs/plans/stage-64.md); пуш — после решения
   пользователя); следующий по рекомендуемому порядку `ROADMAP-NEXT.md` — этап
   **65** (`62 → 63 → 64 → 65`, 66 можно ставить сразу после 62; план этапа 65
   ещё не заведён; этап 62 запушен в `origin/master`, GitHub Actions `success`).

2. Дорожная карта AI-native 46–53 выполнена (этап 53 завершён 26.12.2026:
   `docs/ai/*`, компактный промпт, автоприёмка ARCH.md §18, релиз **v3.1.0**;
   реестр пробелов `A46-01…A46-12` — в
   [`docs/audit-stage-46.md`](docs/audit-stage-46.md)); `A46-08` закрыт,
   `A46-10`/`A46-12` закрыты в объёме машинных контрактов и приёмки
   (формальных JSON Schema-файлов нет).
3. Этап 54 **завершён 26.12.2026** (E54-01…E54-08 закрыты, план —
   [`docs/plans/stage-54.md`](docs/plans/stage-54.md)): информативный
   `--bounds-check` PANIC, спил/liveness, области видимости (`src/scope.rs`),
   `const` (`src/consts.rs`), `import` (`src/frontend.rs`), `lib/std.sl`,
   f32-литералы с точными битами, документация ловушек `(if c a b)` и
   `alloc_aligned` в воркере. Этап 61 завершён 27.12.2026 (E61-01…E61-05,
   [`docs/plans/stage-61.md`](docs/plans/stage-61.md)): глобальный аллокатор
   регистров Linear Scan, `emit_ra.rs`, удаление старого механизма кодогена.
4. `A36-07` — явная модель эффектов инструкций только при появлении
   подтверждённого класса ошибок, который точечные исправления не закрывают.
5. Новые виды автовекторизации (целочисленные циклы, float→int) — только
   отдельным этапом с differential-покрытием L6 и замером эффекта.
6. Массовые отказы `--bounds-check`-модели (объектная идентичность) — только
   при доказанной необходимости, с оценкой влияния на ABI и скорость.

## Ссылки

* [`README.md`](README.md) — быстрый старт, CLI и каталог проектов.
* [`SPEC.md`](SPEC.md) — полная спецификация языка и контрактов.
* [`docs/README.md`](docs/README.md) — навигация по документации.
* [`docs/plans/ROADMAP.md`](docs/plans/ROADMAP.md) — дорожная карта этапов.
* [`docs/results.md`](docs/results.md) — числа этапов и приёмок.
* [`docs/ci.md`](docs/ci.md) — обязательные проверки и процедура Sandy Bridge.
* [`docs/audit-stage-36.md`](docs/audit-stage-36.md),
  [`docs/audit-stage-43.md`](docs/audit-stage-43.md) и
  [`docs/audit-stage-46.md`](docs/audit-stage-46.md) — актуальные аудиты
  (этап 46 — AI-native соответствие ARCH.md, baseline `v3.0.0` и реестр
  `A46-01…A46-12`).
