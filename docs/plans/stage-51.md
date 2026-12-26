# Этап 51. Объяснимость оптимизаций

Статус: **завершён (E51-01…E51-05 закрыты 26.12.2026)**.
Основание: [`docs/plans/ROADMAP-AI.md`](ROADMAP-AI.md) (этап 51),
[`docs/audit-stage-46.md`](../audit-stage-46.md) (пробел `A46-06`),
[`ARCH.md`](../../ARCH.md) §9; предшественники — этап 57 (`--llm --opt-report`,
схема 1), этап 58 (IR-проходы), этап 59б (схема 4 и `vec.*`).

## Цель

Дать агенту единый машиночитаемый ответ на вопрос «что оптимизатор сделал с
моей программой и почему»: новая команда `sandyc --llm --explain
[<файл.sl>]` (схема 1, `kind: "explain"`) — без файла отдаёт каталог
оптимизаций/ограничений цели, с файлом — список кандидатов автовекторизации
(применён/отклонён, причина, категория, точные позиции, затронутые операции
исходника, выбранные целевые формы, результат проверки алиасинга, ограничения
цели) и список применённых проходов IR/инлайна с точными позициями.
Поведение компилятора, `.asm`/ELF, 12 стабильных причин, схема отчёта 3 и
`--opt-report` схема 1 не меняются; `report_schema_version` остаётся 3,
`spec_version` — 4. Этап закрывает `A46-06`.

## Исходное состояние (проверено 26.12.2026, HEAD `d7ee9bf`)

* Дерево: отслеживаемые файлы чистые, неотслеживаемый `GG.md` (текст задания).
* Сборка/тесты: 519 тестов (474 интеграционных + 45 unit), 70 suites,
  `test_files` 64; `src` — 45 файлов, 30 233 строки; `scripts/ci.sh` —
  `CI OK` (run 51896489426): 44/44 сборок, `check-elf` 0, детерминизм,
  `sldiff` L1–L6 `ok=4 fail=0`, смоуки verify/opt-report, `status.py --check`.
* `--dump-spec` (схема 4): 38 126 Б, sha256
  `c4f54d7f79ea41ba9ab2d0e36974c2aecdf84dff5c47042001cef08ed6c93e42`;
  `report_schema_version` 3; `types` 11; `operations` 176;
  `diagnostic_codes`/`diagnostic_catalog` 23; `optimization_categories` 4;
  `optimization_reasons`/`optimization_catalog` 12 (поля `reason`/`category`);
  `capabilities` — 19 полей, `explain: false`, `opt_report: true`;
  `unsupported.ai_commands` = `["--explain (этап 51)", "MCP-сервер (этап 52)",
  "docs/ai/* (этап 53)"]`. `-h` — 6 770 Б.
* Существующая объяснимость (все линии):
  - `src/optnote.rs` (142 строки): `OptimizationNote { function, span,
    loop_span, pass, status, reason }` + `category()`; 12 стабильных
    `OptimizationReason`, 4 `OptimizationCategory`; `pass` всегда `"vectorize"`.
    Единственный производитель — `ir::loops::{analyze, run}` (этап 58,
    E58-05; AST-проход `vectorize.rs` удалён в E58-07).
  - Отчёт сборки (`diagnostic::render_report`, схема 3): `optimizations[]` —
    7 полей `{function, span, loop_span, pass, status, reason, category}`,
    только заметки `vectorize`.
  - `--llm --opt-report` (`src/optreport.rs`, 251 строка, схема 1,
    `kind: "optimization_report"`): `schema_version, kind, status, file,
    target, options, summary, optimizations, diagnostics`; запись — 10 полей
    `{function, optimization, status, reason, category, strategy, span,
    loop_span, target, estimated_speedup: null}`; `strategy` ∈
    `avx_256|masked|reduction|scalar`; строится через `ir::loops::analyze`
    (без применения), артефактов нет.
  - `ir::loops`/`ir::plan` (1 864 / 1 691 строк): `plan_loop` уже вычисляет
    всё нужное для объяснения (стратегия, `Elem`, `Plan.ops`, причины
    отказов с точными `span`, проверку независимости `independent_access`),
    но наружу отдаются только `OptimizationNote`.
  - `ir::opt::optimize_opts` (1 214 строк): 6 проходов
    (`canonicalize_commutative`, `fuse_mul_add`, `coalesce_left_spine`,
    `select_diamonds`, `hoist_loop_invariants`, `defer_latch_increment`);
    возвращает только счётчики `Stats` — без позиций и без привязки к
    функции/инструкции; вызывается в `lower::generate_ir` после
    `ir::loops::run` (порядок `AST → IR → inline → loops → opt → lowering`).
  - `ir::inline::run` (724 строки) возвращает только число раскрытий;
    сведения о месте встраивания (вызывающая функция, `span` вызова,
    callee, явный/авто) не сохраняются.
* Живые пробы: `sandyc --llm --explain` (с файлом и без) — `E_CLI_USAGE`
  `details.reason: "unknown_option"`, `option: "--explain"`, JSON схемы 3 в
  stdout, код 2, stderr пуст; `sandyc --llm --opt-report examples/exit42.sl` —
  схема 1, `status: "ok"`, `summary.total: 0`.
* Тесты, прибивающие текущее состояние (обновить точечно, не ослабляя):
  `tests/e2e_stage47.rs` (`unsupported.ai_commands` содержит `--explain`;
  `capabilities.explain == false`), `tests/e2e_stage48.rs` (порядок и
  19 полей `capabilities`, `"explain":false`), `tests/e2e_stage50.rs`
  (ai_commands), `tests/e2e_stage57.rs` (`capabilities.explain == false`),
  `tests/e2e_stage55.rs` и `tests/e2e_stage58.rs` (константы
  `SPEC_BYTES`/`SPEC_SHA256`), `tests/e2e_stage45.rs` (счётчики README/STATUS
  и md-ссылки). Схемы отчёта сборки и `--opt-report` тестами зафиксированы
  побайтово (`e2e_stage43_diag`, `e2e_stage44`, `e2e_stage49`,
  `e2e_stage57`) — их формат в этом этапе не меняется.

## Подтверждённые пробелы (реестр)

| ID | Пробел | Где подтверждено |
|---|---|---|
| E51-01 | нет команды `--llm --explain` (ни каталожной, ни файловой формы); `capabilities.explain: false`, строка в `unsupported.ai_commands` | проба `--llm --explain`; `spec.rs:797,776` |
| E51-02 | объяснения только у автовекторизации: инлайн и 6 IR-проходов не имеют позиций/применений (только счётчики `Stats`/число), агент не видит, что и где сворачивалось | `src/ir/opt.rs` (`Stats`), `src/ir/inline.rs` (`-> usize`), `src/ir/loops.rs:790` |
| E51-03 | у кандидата нет затронутых операций исходника и выбранных целевых форм; результат проверки алиасинга виден только по коду причины `possible_alias` | `optnote.rs` (7 полей), `optreport.rs` (10 полей) |
| E51-04 | влияние ограничений цели (ширина 256, только f32/f64 на ymm, отсутствие AVX2/FMA, условие `--vec-reduce`) нигде не выражено машинно | `target/sandybridge.rs`, `ir/plan.rs::elem_for_scalar`, `spec.rs::vectorization_json` |
| E51-05 | нет контракта, как соотносятся отчёт сборки схемы 3, `--opt-report` сх. 1 и объяснение; SPEC §9.3 описывает только 7-полевую заметку | `SPEC.md` §9.3, §10.5 |

## Решения этапа

1. **CLI-форма — отдельная команда** `sandyc --llm --explain [<файл.sl>]`
   (схема 1, `kind: "explain"`), а не расширение существующих отчётов.
   * `--opt-report` (схема 1) остаётся сводкой для контура замера
     (`strategy`/`estimated_speedup`, без артефактов) — не меняется.
   * Отчёт сборки схемы 3 `optimizations[]` не расширяется (7 полей, байтовый
     контракт `report_schema_version` 3); в SPEC §9.3 добавляется ссылка на
     `--explain` как на детальное объяснение.
   * Причина: additive-поля в схемах 1/3 ломают побайтовые тесты и обещание
     «схема не расширяется без подъёма версии»; отдельная схема 1 следует
     политике `A46` («новые семейства ответов — своя схема 1»).
2. **Две области (`scope`)**: без файла — `"catalog"` (статические сведения об
   оптимизаторе и ограничениях цели), с файлом — `"file"` (анализ исходника,
   артефакты не создаются, `nasm`/`ld` не запускаются).
3. **Схемы и версии**: новая `schema_version: 1` у explain; `spec_version` 4,
   `report_schema_version` 3, схема `--opt-report` 1 не меняются. В
   `--dump-spec` меняются только значения: `capabilities.explain` → `true`,
   `unsupported.ai_commands` теряет строку `"--explain (этап 51)"` (остаются
   MCP и `docs/ai/*`); размер и sha256 фиксируются в `docs/results.md`, а
   константы — в `tests/e2e_stage55.rs`/`e2e_stage58.rs`.
4. **Стабильные словари**: 12 причин и 4 категории §9.3 — без изменений и без
   новых кодов; 8 идентификаторов оптимизаций и 6 кодов ограничений — новые
   стабильные строки (таблицы ниже), фиксируются тестом-стражем.
5. **Без раскрытия внутренних структур**: в JSON только имена функций из
   исходника, `span`, имена операций языка (`load.f64`, `avx.add_pd`, …),
   стабильные коды и числа; никаких имён слотов (`$tN`, `__vec_*`, `__inl_*`),
   номеров регистров, меток и адресов IR-блоков; stdout — ровно один
   JSON-объект, stderr пуст, свободного текста нет.
6. **Компилятор не меняется**: новые данные собираются additive-API только в
   explain-пути; `ir::inline::run`, `ir::opt::optimize*`, `ir::loops::{analyze,
   run}` сохраняют сигнатуры и результаты; `.asm`/ELF всех 29 исходников
   побайтово совпадают со сборкой HEAD `d7ee9bf` (`02_while_sum`
   `a2c910f1…`, `03_vec8f` `304c14ed…`).

## Объём и порядок работ

### E51-01. Сбор объяснений в проходах (additive, без изменения поведения) — [x] закрыт 26.12.2026

* `src/ir/plan.rs`:
  - в `Plan` добавить `pub alias_checked: bool` (заполняется после цикла
    проверок `independent_access`: `!parser.loads.is_empty() &&
    !parser.store_offsets.is_empty()`); сам цикл проверок и решения не менять;
  - `pub fn target_forms(plan: &Plan) -> Vec<&'static str>` не нужен: формы
    собираются из фактически понижённых инструкций (см. `loops.rs`).
* `src/ir/loops.rs`:
  - `pub struct LoopExplanation { pub note: OptimizationNote,
    pub affected: Vec<(String, Span)>, pub target_forms: Vec<String>,
    pub alias: &'static str, pub alias_checked: bool }`;
  - `pub fn analyze_explained(module: &Module, target, opts) ->
    Vec<LoopExplanation>` — анализ без изменения модуля (понижение на
    внутренней копии, `target_forms` заполнены) и `pub fn run_explained(module:
    &mut Module, target, opts) -> Vec<LoopExplanation>` — то же изменение
    модуля, что у `run`, плюс объяснения;
  - `run` при `apply = true` записывает для каждого применённого кандидата
    `target_forms` — имена операций `avx.*`/`sse.*`, реально созданных
    `lower_plan` в блоках этого цикла (сканирование блоков, затронутых
    понижением кандидата: добавленные инструкции preheader и новые блоки,
    в порядке появления, без дублей); `run` сохраняет текущую сигнатуру
    (`Vec<OptimizationNote>`) и поведение;
  - `affected` — операции языка тела цикла в порядке IR: инструкции
    `Rvalue::Builtin` с `span` из блоков natural loop, кроме каркаса
    индукции (условие `i64.lt` и инкремент `i64.add i 1`), типов
    `load.*`/`store.*` (любой тип) и арифметики/конверсий `f32.*`/`f64.*`
    и конверсий в/из float; пары `(операция, span)` дедуплицируются; для
    неканонического цикла (`build_loop_info == None`) — те же инструкции
    всех блоков natural loop; для `applied` — по телу до преобразования.
* `src/ir/inline.rs`: `pub struct InlineSite { pub function: String,
  pub span: Span, pub callee: String, pub kind: &'static str /* explicit | auto */ }`;
  `pub fn run_logged(module, opts) -> (usize, Vec<InlineSite>)`; `run`
  делегирует `run_logged` и возвращает только число (число раскрытий не
  меняется). Порядок сайтов — порядок обхода функций/инструкций инлайнера.
* `src/ir/opt.rs`: `pub struct PassSite { pub function: String,
  pub pass: &'static str, pub span: Span }`;
  `pub fn optimize_logged(module, opts) -> (Stats, Vec<PassSite>)`;
  `optimize`/`optimize_opts` делегируют и отбрасывают лог; каждый инкремент
  `stats.*` дополнительно пишет сайт (для `hoist_loop_invariants` — каждая
  поднятая инструкция, для `select_diamonds` — ромб/ветвь, для
  `defer_latch_increment` — латч); `applied == sites.len()` — инвариант.
  Стабильные id проходов: `inline`, `commutative_canonicalization`
  (`vec_swap`), `mul_add_fusion` (`mul_scale`), `left_spine_coalescing`
  (`left_spine`), `select_diamond` (`cmov_rombus`),
  `loop_invariant_hoisting` (`zero_hoist`), `latch_increment_deferral`
  (`latch_defer`), плюс `auto_vectorization` (`vectorization`).
* Unit-тесты в `opt.rs`/`inline.rs`/`loops.rs`: счётчики `Stats` и число
  `run_logged` совпадают со старым поведением; сайты несут `span` исходника;
  `target_forms` непусты у applied и пусты у rejected.

**Результат E51-01 (26.12.2026):** `src/ir/plan.rs` (`Plan.alias_checked`),
`src/ir/loops.rs` (`LoopExplanation`, `analyze_explained`, `run_explained`,
`affected`/`target_forms`/`alias`/`alias_checked`, 2 unit-теста),
`src/ir/inline.rs` (`PASS_INLINE`, `InlineSite`, `run_logged` + 1 unit-тест),
`src/ir/opt.rs` (`PassSite`, 6 констант `PASS_*`, `optimize_logged` + 2
unit-теста); `run`/`analyze`/`optimize`/`optimize_opts` делегируют и сохраняют
сигнатуры; `.asm` 29/29 и `--dump-spec` побайтово совпали с HEAD `d7ee9bf`;
`cargo test` — 524 теста (474 интеграционных + 50 unit), 70 suites;
`scripts/ci.sh` — `CI OK`; GitHub Actions run 51899789768 — success (`250e182`).

### E51-02. Модуль `src/explain.rs` и команда `--llm --explain [<файл.sl>]` — [x] закрыт 26.12.2026

* Константы `EXPLAIN_SCHEMA_VERSION: u32 = 1`, `KIND = "explain"`.
* `Options { auto_inline: bool, vectorize: bool, vec_reduce: bool }`
  (семантика как у `optreport::Options`).
* **Режим `catalog`** (`explain::catalog()`), порядок полей:
  `schema_version`, `kind`, `status` (`ok`), `scope` (`"catalog"`), `target`
  (тот же объект, что `spec::target_json()`), `optimizations`, `constraints`,
  `diagnostics` (`[]`).
  * `optimizations` — 8 записей в фиксированном порядке:
    `{"id":"auto_vectorization","stage":"vectorization","candidates":true}`,
    затем 7 проходов (`inline` — `stage: "inline"`, остальные — `"ir_opt"`,
    `candidates: false`);
    у `auto_vectorization` дополнительно `strategies`
    `["avx_256","masked","reduction","scalar"]` и `reasons` —
    `[{"reason","category"}]` для всех 12 причин в порядке `ALL`.
  * `constraints` — массив 6 строк-кодов (словарь ниже), фиксированный
    порядок.
* **Режим `file`** (`explain::build(Some(path), opts)`), порядок полей:
  `schema_version`, `kind`, `status` (`ok`/`error`), `scope` (`"file"`),
  `file`, `target`, `options` (`{"inline","vectorize","vec_reduce"}`),
  `summary` (`{"candidates","applied","rejected","passes_applied"}`),
  `candidates`, `passes`, `diagnostics` (схема 3).
  * Конвейер: `limits::read_source_limited` (2 МиБ) → `lexer` → `parser` →
    `sema` → `ir::build` → `ir::verify` → `ir::inline::run_logged` →
    `ir::verify` → (если `vectorize`) `ir::loops::run` + объяснения →
    `ir::verify` → `ir::opt::optimize_logged(OptOptions{bounds_check:false})`.
    Ошибки чтения/лекс/парс/sema — `status: "error"`, `diagnostics` схемы 3,
    `candidates`/`passes` пусты, код 1; ошибки IR — диагностика `Codegen` с
    `details.reason` `ir_build_failed`/`ir_verify_failed` (как в
    `optreport.rs`). Артефакты не создаются, `nasm`/`ld` не запускаются.
  * `candidates[]` — по одной записи на кандидата автовекторизации, порядок
    как у заметок `ir::loops` (функции в порядке модуля, циклы в порядке
    `natural_loops`), поля в порядке:
    `function`, `optimization` (`"auto_vectorization"`), `status`, `reason`,
    `category`, `strategy`, `span`, `loop_span`,
    `affected` (`[{"operation":"<операция языка>","span":{...}}]`, из E51-01,
    порядок IR, без дублей; для rejected — тело цикла, для applied — до
    преобразования), `target_forms` (имена реально созданных `avx.*`/`sse.*`
    операций; у rejected — `[]`), `alias` (`proven_independent` | `may_alias`
    | `not_applicable` | `not_evaluated`), `constraints` (подмножество
    словаря, фиксированный порядок), `estimated_speedup` (`null`).
  * `passes[]` — 7 записей (все проходы, кроме `auto_vectorization`) в
    фиксированном порядке каталога: `{"id","stage","applied","sites"}`;
    `applied == sites.len()`; сайт — `{"function","span"}`; у `inline`
    дополнительно `"callee"` и `"kind":"explicit"|"auto"`. При `--no-inline`
    `inline.applied == 0` (явные `inline fn` по-прежнему встраиваются — это
    отражено в `kind: "explicit"`), при `--no-vec` `candidates: []`.
* **Стабильные словари** (тест-страж в `e2e_stage51`):

| `reason` | `status` | `category` | `strategy` | `alias` | `constraints` |
|---|---|---|---|---|---|
| `applied_elementwise` | `applied` | `applied` | `avx_256` | `proven_independent`/`not_applicable` | `avx_256_vectors` |
| `applied_masked` | `applied` | `applied` | `masked` | `proven_independent`/`not_applicable` | `avx_256_vectors` |
| `applied_reduction` | `applied` | `applied` | `reduction` | `proven_independent`/`not_applicable` | `avx_256_vectors` |
| `unsupported_loop_form` | `rejected` | `unsupported` | `scalar` | `not_evaluated` | `[]` |
| `unsupported_expression` | `rejected` | `unsupported` | `scalar` | `not_evaluated` | `[]` |
| `possible_alias` | `rejected` | `unsafe` | `scalar` | `may_alias` | `aliasing_unproven` |
| `conditional_store` | `rejected` | `unsafe` | `scalar` | `not_evaluated` | `masked_memory_unavailable` |
| `conditional_load` | `rejected` | `unsafe` | `scalar` | `not_evaluated` | `masked_memory_unavailable` |
| `external_accumulator` | `rejected` | `unsafe` | `scalar` | `not_evaluated` | `[]` |
| `float_reassociation_disabled` | `rejected` | `unsafe` | `scalar` | `not_evaluated` | `vec_reduce_required` |
| `not_implemented_integer_elementwise` | `rejected` | `not_implemented` | `scalar` | `not_evaluated` | `wide_int_vectors_unsupported` |
| `not_implemented_float_to_int` | `rejected` | `not_implemented` | `scalar` | `not_evaluated` | `float_to_int_vector_unsupported` |

  Для applied `alias` = `proven_independent`, если `Plan.alias_checked`
  (проверены пары load/store), иначе `not_applicable` (например, редукция
  без store). Словарь ограничений (6 кодов, фиксированный порядок):
  `avx_256_vectors` (стратегия использует 256-битные векторы цели),
  `wide_int_vectors_unsupported` (256-битные векторы на цели только
  f32/f64 — §контракт цели/`unsupported.vector_types`),
  `float_to_int_vector_unsupported` (векторной конверсии float→int нет),
  `vec_reduce_required` (реассоциация сумм требует `--vec-reduce`),
  `masked_memory_unavailable` (маскированных load/store нет),
  `aliasing_unproven` (независимость доступа не доказана).
* `src/lib.rs`: `pub mod explain;`.

**Результат E51-02 (26.12.2026):** `src/explain.rs` (548 строк) + `pub mod
explain` в `src/lib.rs`: `EXPLAIN_SCHEMA_VERSION` 1, `KIND = "explain"`,
`constraints_for` (исчерпывающий `match` по 12 причинам), `Options`
(`all_enabled`/`Default`), `ExplainReport { json, ok }`, `catalog()` и
`build(path, Options)`; JSON каталога и файла в полном соответствии с
контрактом E51-02 (порядок полей, 8 оптимизаций, 12 причин, 6 ограничений,
`candidates[]` с `affected`/`target_forms`/`alias`/`constraints`/
`estimated_speedup: null`, `passes[]` — 7 проходов со `sites` и `callee`/
`kind` у `inline`, `summary.passes_applied`); ошибки чтения/лекс/парс/sema/IR
дают `status:"error"`, пустые `candidates`/`passes`, диагностики схемы 3 и
`ok:false`. 5 unit-тестов (каталог/порядок/детерминизм, закрытость словаря
ограничений и полнота 12 причин, `Default == all_enabled`, анализ исходника
через `render_report`, форма отчёта ошибки). CLI-флаг, `capabilities` и
тесты `e2e_stage51` — в E51-03/E51-04. `.asm` 29/29 и `--dump-spec`
(38 126 Б, `c4f54d7f…`) не изменились; `cargo test` — 529 тестов (474
интеграционных + 55 unit), 70 suites; `scripts/ci.sh` — `CI OK`; GitHub
Actions run 51901192520 — success (`750b06d`).

### E51-03. CLI, `--dump-spec`/`capabilities` и справка — [x] закрыт 26.12.2026

* `src/main.rs`: флаг `--explain` (`Options::explain: bool`), правила как у
  `--opt-report`:
  * только JSON-режим (`--llm` или `--diagnostics=json`), иначе
    `E_CLI_USAGE` (`details.reason: "explain_requires_json_mode"`,
    `option: "--explain"`), код 2;
  * конфликты `E_CLI_CONFLICT` (`flag: "--explain"`,
    `conflicts_with: <флаг>`): `-o`, `-S`, `--check`, `--dump-spec`,
    `--context`, `--dump-capabilities`, `--token-budget`, `-v`,
    `--bounds-check`, `--strip`, `--verify`; взаимно несовместим с
    `--opt-report`; без входного файла несовместим с `--no-inline`,
    `--no-vec`, `--vec-reduce` (`conflicts_with: "input"`); совместим с
    `--llm`/`--diagnostics=json`, а с файлом — с `--no-inline`,
    `--no-vec`, `--vec-reduce`;
  * место проверки в `parse_args`: `verify` → verify-only опции →
    `--opt-report` → `--explain` → `--dump-spec` → `--dump-capabilities` →
    `--context` → `--token-budget` → `missing_input`; в блоки `--verify`,
    `--opt-report`, `--dump-spec`, `--dump-capabilities`, `--context` и
    `missing_input` добавить `explain` (при паре флагов побеждает первый в
    этом порядке);
  * ветка `main()`: `explain::catalog()` при `input.is_none()` или
    `explain::build(input, Options{…})`; печать одного JSON-объекта в stdout,
    код 0 при `ok`, 1 при `status: "error"`; артефактов нет;
  * `USAGE_BODY`: строки `sandyc [<файл.sl>] --llm --explain` и описание
    `--explain` в опциях.
* `src/spec.rs`: `capabilities_json` — `"explain":true` (позиция и число
  полей 19 сохраняются), `unsupported_json` — убрать `"--explain (этап 51)"`
  из `ai_commands` (остаются MCP и `docs/ai/*`); `SPEC_VERSION` 4 и
  `REPORT_SCHEMA_VERSION` 3 не меняются.
* `tests/e2e_stage55.rs` и `tests/e2e_stage58.rs`: новые `SPEC_BYTES` и
  `SPEC_SHA256`; `docs/results.md` — новый размер/sha.
* `--context`/`--dump-capabilities`/отчёт сборки/`--opt-report`: формат не
  меняется (меняются только значения `explain` и списка `ai_commands`).

**Результат E51-03 (26.12.2026):** `src/main.rs` — `Options::explain`,
разбор `--explain`; в `parse_args` проверки идут в порядке `verify` →
verify-only опции → `--opt-report` → `--explain` → `--dump-spec` →
`--dump-capabilities` → `--context` → `--token-budget` → `missing_input`
(в каждый блок добавлено `explain`); конфликты `E_CLI_CONFLICT` (`flag:
"--explain"`, `conflicts_with`: `-o`, `-S`, `--check`, `--dump-spec`,
`--context`, `--dump-capabilities`, `--token-budget`, `-v`, `--bounds-check`,
`--strip`, `--verify`, `--opt-report`; без файла — `--no-inline`/`--no-vec`/
`--vec-reduce` с `conflicts_with: "input"`); без JSON-режима — `E_CLI_USAGE`
(`reason: "explain_requires_json_mode"`, `option: "--explain"`), код 2;
ветка `main()`: `explain::catalog()` без файла или `explain::build(input,
Options{…})`, один JSON-объект в stdout, код 0/1, артефактов нет; справка
(`USAGE_BODY`) содержит строку `sandyc [<файл.sl>] --llm --explain` и
описание `--explain`. `src/spec.rs`: `capabilities.explain: true`
(19 полей и порядок прежние), `unsupported.ai_commands` — только
`MCP-сервер (этап 52)` и `docs/ai/* (этап 53)`; `--dump-spec` —
38 099 Б, sha256 `b235aa4b…`; `SPEC_VERSION` 4, `REPORT_SCHEMA_VERSION` 3
не менялись. Тесты `e2e_stage55`/`e2e_stage58` — новые `SPEC_BYTES`/
`SPEC_SHA256`; `e2e_stage47`/`e2e_stage48`/`e2e_stage50`/`e2e_stage57` —
ожидания `explain: true` и нового `ai_commands`; `e2e_stage46` — проба A46-06
убрала `--explain` из списка отсутствующих команд. Пробы: `--llm --explain` и
`--diagnostics=json --explain` побайтово равны, повтор детерминирован,
stderr пуст; ошибки IO/лексер/sema — `status:"error"`, пустые `candidates`/
`passes`, код 1; `.asm` 29/29 и `--opt-report`/отчёт сборки схемы 3
побайтово совпали с HEAD `fb0c2b0`; `cargo test` — 529 тестов, 70 suites;
`scripts/ci.sh` — `CI OK`; GitHub Actions run 51902864215 — success (`26ede89`).

### E51-04. Тесты `tests/e2e_stage51.rs` + смоук CI — [x] закрыт 26.12.2026

1. `explain_catalog_schema_and_determinism` — без файла: JSON сх. 1, порядок
   полей, `scope: "catalog"`, 8 оптимизаций, 12 причин, 6 ограничений,
   `target` == `--dump-spec.target`, `--llm --explain` == `--diagnostics=json
   --explain`, два прогона побайтово равны, stderr пуст, код 0.
2. `explain_applied_strategies_and_forms` — программы с elementwise-циклом
   f64, masked-циклом и редукцией (`--vec-reduce`): `applied`,
   `strategy`/`category`, точные `span`/`loop_span`, `affected` содержит
   `load.f64`/арифметику/`store.f64` с точными координатами,
   `target_forms` содержит фактические `avx.*`-операции (например
   `avx.load_pd`, `avx.mul_pd`, `avx.add_pd`, `avx.store_pd`; для masked —
   `avx.cmp_*`/`avx.blendv_*`; для reduction — `avx.reduce_add_pd`),
   `alias`, `constraints` по таблице, `estimated_speedup: null`.
3. `explain_all_twelve_reasons` — фикстуры на каждую из 12 причин (из
   `e2e_stage57`/`e2e_stage43_diag`): `status`, `reason`, `category`,
   `strategy`, `alias`, `constraints`, непустые `affected`/точный `span`
   виновного узла; `--no-vec` → `candidates: []`, `options.vectorize:false`;
   `--no-inline` → `options.inline:false` и `inline.applied == 0` для
   автоинлайна.
4. `explain_ir_passes_and_inline_sites` — программа с явным `inline fn`,
   автоинлайном, `mul_add_fusion` (`(i64.mul x 3)`+`+1` → lea),
   `select_diamond` (`if/else`-ромб), `commutative_canonicalization`,
   `coalesce_left_spine`, `hoist_loop_invariants`, `defer_latch_increment`:
   `passes[]` — 7 записей в фиксированном порядке, `applied == sites.len()`,
   `sites[]` несут функцию и точный `span`, у `inline` — `callee` и
   `kind`; `summary.passes_applied` == сумме `applied`.
5. `explain_real_programs_and_l6` — `examples/*.sl`, ключевые
   `projects/*/*.sl` (без артефактов в репозиторий), `bench/vs_c/b*.sl` и
   `slgen --level 6 --seed 1..3`: инварианты схемы (все `reason`/`category`/
   `strategy`/`alias`/`constraints` из словарей; `span` внутри файла;
   `affected`/`target_forms` согласованы со статусом), побайтовый
   детерминизм на двух программах, отсутствие созданных файлов.
6. `explain_errors_and_no_artifacts` — отсутствующий файл, лексическая и
   sema-ошибки: `status: "error"`, `diagnostics` схемы 3, код 1, stderr пуст,
   `candidates: []`/`passes: []`, каталог не изменился.
7. `explain_cli_rules_and_capabilities` — конфликты (каждый флаг из списка →
   код 2, `E_CLI_CONFLICT`, `flag:"--explain"`), `--explain` без JSON-режима →
   `E_CLI_USAGE` `explain_requires_json_mode`, отсутствие файла допустимо,
   `-h` содержит `--explain`; `capabilities.explain == true` в
   `--dump-spec` и `--dump-capabilities`; `unsupported.ai_commands` без
   `--explain` (MCP/`docs/ai/*` на месте); `--opt-report` и отчёт сборки
   схемы 3 побайтово совпадают со эталоном HEAD `d7ee9bf` на фикстуре;
   `spec_version` 4; `--no-inline` без файла конфликтует.
8. `explain_matches_lowering` — для применённых кандидатов каждая строка
   `target_forms` встречается в соответствующем `.asm` как инструкция
   (например `vaddpd`/`vmulpd`/`vmovupd` для `avx.add_pd`/`avx.mul_pd`/
   `avx.load_pd`), т. е. объяснение не расходится с кодогеном.
9. `explain_docs_and_spec` — `SPEC.md` §9.3/§10.6 перечисляют поля и словари
   (8 id, 12 причин, 6 ограничений, 4 значения `alias`); README/STATUS/
   `docs/ci.md`/`docs/results.md` упоминают `--explain`; в
   `scripts/ci.sh` есть шаг «Объяснение оптимизаций» (на копии
   `examples/03_vec8f.sl` в `$WORK/explain-src`: ровно один JSON-объект схемы
   1, `kind:"explain"`, `status:"ok"`, stderr пуст, код 0, артефактов нет) и
   строка в `docs/ci.md`.
10. `stage_closed_in_docs` (добавляется при закрытии) — план/README/
    results/ROADMAP-AI (`Первый следующий этап: **52**`) и `ci.md` отражают
    завершение.
* Обновить существующие тесты точечно: `e2e_stage47` (ai_commands: нет
  `--explain`, есть MCP/`docs/ai/*`; `capabilities.explain` true),
  `e2e_stage48` (порядок `"explain":true`, 19 полей),
  `e2e_stage50` (ai_commands), `e2e_stage57` (`explain` true),
  `e2e_stage55`/`e2e_stage58` (новые `SPEC_BYTES`/`SPEC_SHA256`),
  `e2e_stage45` (счётчики README/STATUS, ссылки).

**Результат E51-04 (26.12.2026):** `tests/e2e_stage51.rs` (9 тестов):
`explain_catalog_schema_and_determinism`, `explain_applied_strategies_and_forms`,
`explain_all_twelve_reasons`, `explain_ir_passes_and_inline_sites`,
`explain_real_programs_and_l6`, `explain_errors_and_no_artifacts`,
`explain_cli_rules_and_capabilities`, `explain_matches_lowering`,
`explain_docs_and_spec`; фикстуры с точными `span`/`loop_span`/`affected`/
`target_forms`/`alias`/`constraints` для всех 12 причин, `PASSES_SRC` на 7
проходов (9 сайтов: `twice` explicit, `step`/`sq` auto + 6 IR-сайтов),
эталоны sha256 `--opt-report` (`f25dbe9c…`) и отчёта сборки `--llm --check`
(`09503ae1…`) на фикстуре `prog.sl` (HEAD `d7ee9bf`), маппинг
`avx.* → vmovups/vaddpd/vmulpd/vcmppd/vblendvpd/vhaddpd/...` для сверки с
`.asm`. `scripts/ci.sh`: шаг «Объяснение оптимизаций» на копии
`examples/03_vec8f.sl` в `$WORK/explain-src` (один JSON схемы 1, `kind:
"explain"`, `status: "ok"`, 7 проходов, `applied == sites.len()`, без
артефактов) + строка в `docs/ci.md`. `SPEC.md`: §10 (использование, опция
`--explain`, конфликты), §9.3 (ссылка на `--explain` и таблица «причина →
alias/constraints/target_forms»), новый §10.6 (оба `scope`, порядок полей,
словари, ошибки, CLI-правила), §10.1/§10.3/§10.5 (`explain: true`,
`ai_commands`, взаимосвязь с `--opt-report`). Обновлены `README.md`,
`STATUS.md`, `docs/ci.md`, `docs/plans/README.md`, `ROADMAP-AI.md`,
`docs/results.md`. `cargo test` — **538 тестов, 71 suites** (483
интеграционных + 55 unit), `test_files` 65; `scripts/ci.sh` — `CI OK`;
GitHub Actions run 51904307498 — success (`5f94f5d`).

### E51-05. Документация и закрытие — [x] закрыт 26.12.2026

* `SPEC.md`: §9.3 — ссылка на `--explain` и таблица «причина → alias /
  constraints / target_forms»; новый §10.6 «Объяснение оптимизаций
  (`--llm --explain`, схема 1)» — оба `scope`, поля и порядок, словари,
  правила CLI и кодов; §10 (список команд, таблица опций), §10.1/§10.3
  (`capabilities.explain: true`, `ai_commands`), §10.5 — взаимосвязь с
  `--opt-report`; §13.1 — `explain` в списке AI-команд.
* `README.md` (таблица модулей — `src/explain.rs`, CLI-примеры и опции,
  абзац этапа, счётчики), `STATUS.md` (`status.py --write`; capabilities
  19 полей с `explain: true`; убрать «`--llm --explain` не реализованы»),
  `docs/README.md`, `docs/ci.md`, `docs/results.md` (раздел этапа 51:
  числа, `--dump-spec` sha/байты, run id), `docs/plans/README.md` (строка 51
  → «Завершён 26.12.2026»), `docs/plans/ROADMAP-AI.md` (этап 51 закрыт, статус
  вверху, `Первый следующий этап: 52`).
* `AGENTS.md` — защищённый файл, не изменяется. `audit-stage-46.md` —
  исторический отчёт, не переписывается (закрытие `A46-06` фиксируется в
  `docs/results.md` и `STATUS.md`).
* Финальный прогон: `cargo fmt --check`, `cargo build --release`,
  `env -u DISPLAY ./scripts/ci.sh` → `CI OK`; сверка `.asm` 29 исходников и
  `--opt-report`/отчёта сборки со сборкой HEAD `d7ee9bf`; `cargo test` без
  `--no-fail-fast`; коммит «Этап 51: …», push, GitHub Actions, отдельный
  docs-коммит с номером run.

**Результат E51-05 (26.12.2026):** SPEC §13.1 (AI-команды включая
`--explain`), README (CLI-примеры, опции, таблица модулей, абзац этапа,
счётчики), STATUS (`status.py --write`; 19 полей capabilities с
`explain: true`; пункт «Ближайшие приоритеты»: этап 51 завершён, следующий —
52), `docs/README.md`, `docs/ci.md`, `docs/results.md` (итоговый раздел этапа
51), `docs/plans/README.md` (строка 51 «Завершён 26.12.2026»),
`docs/plans/ROADMAP-AI.md` (этап 51 закрыт, `Первый следующий этап: **52**`),
10-й тест `e2e_stage51::stage_closed_in_docs`. `AGENTS.md` и
`docs/audit-stage-46.md` не изменялись; `e2e_stage48`/`e2e_stage50` —
указатель следующего этапа в ROADMAP-AI обновлён на 52 (закрытие `A46-06` зафиксировано в
`docs/results.md` и `STATUS.md`). Финальный прогон: `cargo fmt --check`,
`cargo build --release`, `.asm` 29/29 и `--opt-report`/отчёт сборки схемы 3
побайтово равны HEAD `d7ee9bf`, `cargo test` — **539 тестов, 71 suites**
(484 интеграционных + 55 unit), `env -u DISPLAY ./scripts/ci.sh` — `CI OK`;
GitHub Actions run 51908821236 — success (`475c31a`).

## Границы этапа (сознательно не делаем)

* Не меняем семантику, кодоген, lowering, IR-проходы и их решения; не
  добавляем оптимизаций и не включаем/не выключаем существующие.
* Не вводим новых `reason`/`category`/`strategy`; 12 кодов §9.3 и 4
  категории не переименовываются и не расширяются.
* Не меняем схемы отчёта сборки 3 и `--opt-report` 1 (байтово), не
  добавляем explain-поля в отчёт сборки.
* Не объясняем отклонённые кандидаты не-векторизационных проходов (у
  локальных IR-проходов нет понятия кандидата; новых причин отказа не
  вводится) — у них только применённые сайты; у автовекторизации —
  применённые и отклонённые (12 причин).
* Не раскрываем внутренние имена/регистры/метки/адреса IR; не выводим
  свободный текст; описания кодов — в SPEC/`--dump-spec.vectorization`/`--context`.
* Не трогаем `--verify`, `--context` форматы, MCP (этап 52), `docs/ai/*`
  (этап 53), `AGENTS.md`; не добавляем внешние зависимости.
* Не трогаем `--bounds-check`-ветку: как и `--opt-report`, `--explain`
  конфликтует с `--bounds-check` и описывает путь по умолчанию
  (`bounds_check: false`), включая проходы, которые под флагом отключены
  (например `select_diamond`).

## Риски и решения

| Риск | Контрмера |
|---|---|
| Словарь ограничений оторвётся от причин | Маппинг «причина → alias/constraints/strategy» — исчерпывающий `match` по `OptimizationReason` (новая причина не скомпилируется без маппинга); тест сверяет 12 строк таблицы с `OptimizationReason::ALL` и словарём из 6 кодов |
| `target_forms` разойдутся с кодогеном | Формы собираются из фактически созданных при понижении `avx.*`/`sse.*`-операций; тест сверяет с `.asm` (`vaddpd`/`vmulpd`/`vmovupd`…) |
| Поломка байтовых контрактов `--opt-report` и отчёта сборки | Их код не меняется; тест сравнивает вывод со сборкой HEAD `d7ee9bf` на фикстуре |
| Случайный дрейф `.asm`/ELF | Additive-лог включается только в explain-пути; golden `.asm` 29 исходников сверяется со сборкой HEAD (`02_while_sum` `a2c910f1…`, `03_vec8f` `304c14ed…`) |
| Несогласованные числа в доках (тесты/`--dump-spec`/счётчики) | `scripts/status.py --write` после последних правок; тест-страж счётчиков README/STATUS (`e2e_stage45`), явный список обновляемых тестов выше |
| Непреднамеренный человекочитаемый вывод в stdout | Все ветки explain печатают один JSON-объект; stderr проверяется пустым; `-v` конфликтует с `--explain` |
| Рост объёма JSON на больших программах | `affected`/`sites` без усечения (полнота и детерминизм важнее); вход ограничен `limits` 2 МиБ; объём на реальных программах зафиксировать в `docs/results.md` |

## Критерии приёмки

1. `sandyc --llm --explain` (без файла) печатает детерминированный JSON схемы
   1 (`kind:"explain"`, `scope:"catalog"`): 8 оптимизаций, 12 причин,
   6 ограничений, `target`; `sandyc <файл.sl> --llm --explain` — `candidates[]`
   и `passes[]` с полями/словарями из E51-02; `stderr` пуст, код 0/1, артефактов
   нет.
2. Все 12 причин покрыты фикстурами (applied и rejected), `category`,
   `strategy`, `alias`, `constraints`, `span`/`loop_span`, `affected`,
   `target_forms` соответствуют таблице; `passes[]` — 7 записей,
   `applied == sites.len()`, у `inline` — `callee`/`kind`.
3. Реальные программы (`examples/`, `projects/`, `bench/vs_c/b*.sl`, `slgen`
   L6) проходят инварианты и детерминизм; `target_forms` согласованы с `.asm`.
4. `--opt-report` (схема 1) и отчёт сборки (схема 3) побайтово не изменились;
   `.asm` 29 исходников и ELF существующих программ не изменились;
   `spec_version` 4 и `report_schema_version` 3 сохранены.
5. `--dump-spec`: `capabilities.explain: true` (19 полей),
   `unsupported.ai_commands` без `--explain` (MCP и `docs/ai/*` на месте);
   новый размер/sha256 зафиксированы в `docs/results.md` и константах
   `e2e_stage55`/`e2e_stage58`.
6. `env -u DISPLAY ./scripts/ci.sh` — `CI OK` (новый смоук `--explain`),
   GitHub Actions success; `cargo test` полностью зелёный; документация
   обновлена (SPEC §9.3/§10.6, README, STATUS, results, ci, планы,
   ROADMAP-AI — `Первый следующий этап: 52`).
7. Этап закрывает `A46-06`.

## Результат этапа

**Завершён 26.12.2026** (E51-01…E51-05), закрыт пробел `A46-06`.

* **Команда**: `sandyc [<файл.sl>] --llm --explain` (или
  `--diagnostics=json --explain`) — один детерминированный JSON схемы 1
  (`schema_version: 1`, `kind: "explain"`), `stderr` пуст, код 0/1/2,
  артефактов нет. Без файла — `scope: "catalog"` (8 видов оптимизаций, 12
  причин с категориями, 4 стратегии, 6 кодов ограничений, `target`); с файлом
  — `scope: "file"` (`options`, `summary {candidates, applied, rejected,
  passes_applied}`, `candidates[]` из 13 полей: `function`, `optimization`,
  `status`, `reason`, `category`, `strategy`, `span`, `loop_span`,
  `affected[]`, `target_forms[]` из реально созданных понижением `avx.*`/
  `sse.*`-операций, `alias`, `constraints`, `estimated_speedup: null`;
  `passes[]` — 7 записей `{id, stage, applied, sites}`, `applied ==
  sites.len()`, `inline` с `callee`/`kind: explicit|auto`; `diagnostics[]`
  схемы 3).
* **Модули**: `src/explain.rs` (548 строк) + `pub mod explain` в `lib.rs`;
  `src/main.rs` — `--explain` и правила конфликтов (`E_CLI_CONFLICT` с 12
  флагами и с `--no-inline`/`--no-vec`/`--vec-reduce` без файла —
  `conflicts_with: "input"`; без JSON-режима `E_CLI_USAGE`
  `explain_requires_json_mode`); `src/ir/{loops,plan,inline,opt}.rs` —
  additive-журналы E51-01 (`LoopExplanation`, `InlineSite`, `PassSite`);
  `src/spec.rs` — `capabilities.explain: true` (19 полей), `ai_commands` без
  `--explain`.
* **Контракты**: `--opt-report` (схема 1) и отчёт сборки (схема 3)
  побайтово не изменились (эталоны sha256 `f25dbe9c…`/`09503ae1…` на
  фикстуре `prog.sl` относительно HEAD `d7ee9bf`); `.asm` 29 исходников
  побайтово совпали с HEAD `d7ee9bf`; `spec_version` 4,
  `report_schema_version` 3 сохранены; `--dump-spec` — **38 099 Б**, sha256
  `b235aa4b4fa15b106a5295cccc8a85434711cb8fcb456c8f7be0a065656049cc`;
  12 причин/4 категории/176 операций не менялись.
* **Тесты**: `tests/e2e_stage51.rs` — 10 тестов (каталог/детерминизм;
  применённые стратегии и формы; все 12 причин с точными `span`/`affected`/
  `alias`/`constraints`; 7 IR-проходов и сайты инлайна; реальные программы,
  `bench/vs_c/b*.sl` и `slgen` L6 seeds 1..3; ошибки IO/лексер/sema без
  артефактов; 12 CLI-конфликтов, справка, capabilities/ai_commands и эталоны
  `--opt-report`/схемы 3; сверка `target_forms` с `.asm`; SPEC/README/
  STATUS/ci.md/ci.sh; `stage_closed_in_docs`); всего **539 тестов, 71
  suites** (484 интеграционных + 55 unit), 65 тест-файлов, `src` — 46
  файлов, 31 490 строк; `scripts/ci.sh` — шаг «Объяснение оптимизаций»
  (`$WORK/explain-src`).
* **Документация**: SPEC §9.3 (таблица «причина → alias/constraints/
  target_forms»), §10/§10.1/§10.3/§10.5/§13.1, новый §10.6; README, STATUS,
  `docs/README.md`, `docs/ci.md`, `docs/results.md`, `docs/plans/README.md`
  (строка 51 «Завершён 26.12.2026»), `docs/plans/ROADMAP-AI.md` (этап 51
  закрыт, `Первый следующий этап: **52**`).
* **CI**: `cargo fmt --check`, `cargo build --release`, `cargo test` — 0
  failed; `env -u DISPLAY ./scripts/ci.sh` — `CI OK`; GitHub Actions run
  51908821236 — success (`475c31a`); итог — в
  [`docs/results.md`](../results.md).
