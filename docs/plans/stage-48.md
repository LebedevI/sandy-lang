# Этап 48. Контекстная помощь для LLM

Статус: **завершён 23.12.2026**. Основание:
[`ROADMAP-AI.md`](ROADMAP-AI.md), этап 48; [`ARCH.md`](../../ARCH.md) §6;
аудит этапа 46 — [`audit-stage-46.md`](../audit-stage-46.md) (пробелы
`A46-02`, `A46-09`, частично `A46-10`); этап 47 —
[`stage-47.md`](stage-47.md) (`--dump-spec` схема 3). Кодоген,
автовекторизация, ABI и JSON-отчёт `--llm` (схема 2) не меняются.

## Цель

Добавить машинную контекстную помощь: `sandyc --llm --context [<файл.sl>]`
(глобальный контекст языка/платформы и локальный контекст по файлу) с
детерминированным бюджетом токенов и версионированной схемой, а также
`sandyc --llm --dump-capabilities` — отдельную машинную выдачу возможностей,
согласованную с `--dump-spec` схемы 3. Контекст строится только из данных
компилятора (`spec`/`sema`/`parser`/`ast`/`diagnostic`/`vectorize`), не
выдумывает конструкции и не влияет на обычную компиляцию (opt-in).

## Исходное состояние (проверено 22.12.2026, `HEAD acf177e`, дерево чистое)

* Тесты/CI: **377 passed, 0 failed, 59 suites** (372 интеграционных + 5 unit,
  53 файла тестов); `scripts/ci.sh` — `CI OK` (40/40 сборок, ELF/ISA 0,
  детерминизм, `sldiff` L1–L6 `ok=4 fail=0`, `status.py --check`);
  sha256 27 `.asm` — `967729971a4a5e70f9ab06ad834ada22704cd6a0fe97f9ce8b0b205bfd36edef`.
* `--dump-spec`: `spec_version: 3`, `report_schema_version: 2`, 37 209 Б,
  sha256 `39a71c772ad24d6352c07d37dc6a828bb6ee98ea1bd045ba779e06031e6a88ec`;
  12 ключей схемы 2 + `grammar`/`semantics`/`memory`/`limits`/`vectorization`/
  `unsupported`/`capabilities`; `operations[].category` (15 категорий),
  `diagnostic_catalog[].stages`. `--llm --dump-spec` разрешён и совпадает с
  `--dump-spec`.
* Живой CLI: `sandyc --llm --context` и `sandyc --llm --dump-capabilities`
  (а также без `--llm`) дают `E_CLI_USAGE` «неизвестная опция», код 2 (JSON в
  `--llm`, текст без него). Флага `--token-budget` нет; опции в
  `src/main.rs` перечислены в `parse_args` (строки ~124–230), `Options` не
  содержит контекстных полей; `USAGE_TEXT` (2 579 Б).
* `src/lib.rs`: модули `ast`, `codegen`, `diagnostic`, `inline`, `interp`,
  `lexer`, `memory`, `parser`, `sema`, `simd`, `slgen`, `spec`, `vectorize`
  — модуля контекста нет. `src/spec.rs` (691 строка) публично отдаёт только
  `SPEC_VERSION`, `REPORT_SCHEMA_VERSION`, `OP_CATEGORIES`, `op_category` и
  `dump()`; функции построения секций (`grammar_json`, `semantics_json`,
  `memory_json`, `limits_json`, `vectorization_json`, `unsupported_json`,
  `capabilities_json`, `diagnostic_*`) приватные, готовых JSON-хелперов для
  локального контекста нет.
* Для локального анализа доступны: `lexer::tokenize` (`&str -> Result<Vec<Token>, Vec<Diagnostic>>`),
  `parser::parse` (`&[Token] -> Result<Program, Vec<Diagnostic>>`),
  `sema::check` (`&Program -> Result<(), Vec<Diagnostic>>`); `ast` публикует
  `Program`, `FnDef { name, params, ret, body, span, inline }`, `Stmt`,
  `Expr`, `Ty`; `Span { line, column }`.
* Константы/источники для контекста уже доступны из схемы 3:
  `sema::BUILTIN_OPS` (171) + `spec::op_category`, `DiagnosticCode::ALL` (23),
  `OptimizationReason::ALL` (12), `parser::MAX_NESTING` (256),
  `sema::MAX_INT_PARAMS/MAX_VEC_PARAMS` (6/8), `codegen::MMAP_CAP` (64),
  `interp::DEFAULT_MAX_STEPS`/`MAX_CALL_DEPTH`, `spec::DEFAULT_SLDIFF_*`.
* Примеры в репозитории: `examples/*.sl` — 6, `projects/*/*.sl` — 14;
  компактных встроенных фрагментов для контекста нет.
* Тесты, пиннящие текущее отсутствие (обновляются в этапе 48 осознанно):
  - `tests/e2e_stage46.rs::ai_cli_gaps_probed_on_live_binary` — ожидает
    `E_CLI_USAGE` для `--context` и `--dump-capabilities`;
  - `tests/e2e_stage47.rs::dump_spec_v3_sections_complete` — ожидает
    `capabilities.context == false`, `capabilities.dump_capabilities == false`,
    а в `unsupported.ai_commands` — упоминания `--context` и
    `--dump-capabilities`.

## Подтверждённые пробелы (подлежат закрытию)

1. **`A46-02`**: нет `--llm --context` (ни глобального, ни локального
   контекста), нет бюджета токенов, нет релевантных примеров.
2. **`A46-09`**: нет `--dump-capabilities`; секция `capabilities` уже есть в
   `--dump-spec` схемы 3, но отдельной CLI-формы нет.
3. **`A46-10` (частично)**: у новых ответов (`context`, `capabilities`) должны
   быть явные версии схемы (`schema_version: 1`), фиксированный порядок полей,
   детерминизм и тесты; формальные JSON Schema-артефакты и валидатор всех
   ответов остаются этапам 49/53.

## Объём и порядок работ

### 1. CLI (`src/main.rs`)

- Новые опции:
  - `--context` — включить машиночитаемый контекст; допустим `--llm` (и без
    него: вывод всегда JSON), входной файл необязателен (без файла —
    глобальный контекст, с файлом — локальный + глобальный);
  - `--dump-capabilities` — вывести машинный capabilities-ответ (как
    `--dump-spec`, допустим с `--llm` и без, файл не нужен);
  - `--token-budget N` — только вместе с `--context`: положительное целое,
    диапазон `256..=200000`, по умолчанию `4000`; неверное значение или
    использование без `--context` → `E_CLI_USAGE` (код 2; в `--llm` —
    JSON-объект, stderr пуст).
- Конфликты (`E_CLI_CONFLICT`, код 2):
  - `--context` несовместим с `--dump-spec`, `--dump-capabilities`, `-o`,
    `-S`, `--check`, `--bounds-check`, `--no-inline`, `--no-vec`,
    `--vec-reduce`; `-v` подавляется; `--llm` + `--diagnostics=text` —
    существующий конфликт;
  - `--dump-capabilities` несовместим с входным файлом, `-o`, `-S`,
    `--check`, `--dump-spec`, `--context`, `--bounds-check` и флагами
    оптимизаций; `--llm` разрешён и ничего не меняет (вывод тот же);
  - `--check`/`-S`/`-o` и прочие существующие конфликты не меняются.
- Команды `--context`/`--dump-capabilities` не читают/не создают артефакты
  компиляции (`.asm`/`.o`/ELF), `nasm`/`ld` не запускаются; `USAGE_TEXT`
  дополняется новыми опциями и ограничениями.

### 2. `--dump-capabilities` (ответ схемы 1)

Фиксированный порядок полей:

```json
{"schema_version":1,"kind":"capabilities","spec_version":3,"compiler_version":"3.0.0","capabilities":{"compile":true,"check":true,"asm_only":true,"dump_spec":true,"llm_json":true,"llm_dump_spec":true,"report_schema_version":2,"context":true,"verify":false,"explain":false,"dump_capabilities":true,"mcp":false,"docs_ai":false,"bounds_check":true,"auto_vectorization":true,"inline":true,"model_levels":["L1","L2","L3","L4","L5"],"generator_levels":["L1","L2","L3","L4","L5","L6"]}}
```

- Значения `capabilities` — те же функции/порядок полей, что в
  `--dump-spec.capabilities`; в этапе 48 `context` и `dump_capabilities`
  становятся `true`, `verify`/`explain`/`mcp`/`docs_ai` остаются `false`;
  `unsupported.ai_commands` в манифесте теряет `--context` и
  `--dump-capabilities` (остаются `--verify` этап 50, `--explain` этап 51,
  MCP этап 52, `docs/ai/*` этап 53).
- Вывод: один JSON-объект, детерминирован, файлов не создаёт, код 0, stderr
  пуст; `--llm --dump-capabilities` побайтово совпадает с
  `--dump-capabilities`; `--dump-spec` и его `spec_version` не меняются.

### 3. Контекст: ответ схемы 1 (`--context`)

Порядок полей верхнего уровня:

`schema_version` (1), `kind` ("context"), `spec_version` (3),
`compiler_version`, `status` ("ok"/"error"), `scope` ("global"/"file"),
`file` (null или строка пути как передана), `token_budget`,
`estimated_tokens`, `truncated` (bool), `truncated_sections` (массив имён
разделов в фиксированном порядке), `context` (объект), `diagnostics` (массив
объектов схемы 2; пустой при успехе).

`context` (порядок полей фиксирован):

1. `target` — объект как в `--dump-spec.target`;
2. `limits` — как `--dump-spec.limits` (вложенность 256, ABI 6/8, mmap 64,
   дефолты модели);
3. `grammar` — компактный срез `--dump-spec.grammar`: `entry_point`,
   `reserved`, `reserved_prefixes`, `forms` (имя + `syntax`), `expressions`,
   `escapes`, `comment`;
4. `types` — объекты как в `--dump-spec.types` (11);
5. `rules` — правила `semantics.rules` (`id`, `requirement`, `diagnostics`),
   `type_rules`, `conversions`;
6. `memory` — объект как в `--dump-spec.memory` (гарантии/исключения
   `--bounds-check` без заявлений о полной memory safety);
7. `vectorization` — объект как в `--dump-spec.vectorization` (12 причин);
8. `unsupported` — объект как в `--dump-spec.unsupported`;
9. `diagnostics_catalog` — 23 объекта каталога (`code`/`kind`/`severity`/
   `stage`/`recommendation`/`stages`) — «частые ошибки» и стабильные коды;
10. `operations` — 171 объект `operations` (`name`/`params`/`result`/
    `category`), отсортированы по имени (как в манифесте), при усечении —
    префикс;
11. `examples` — встроенные компактные проверяемые сниппеты
    (`name`, `description`, `source`, `expected_exit`): минимум `_start` +
    `sys.exit`, `while`/арифметика, функция + `(call ...)`, память
    (`alloc_aligned`/`store`/`load`), векторный `vec8f`-цикл; каждый
    компилируется (`--llm --check`) и исполняется с указанным кодом;
12. `source` — `null` для глобального контекста; для файла объект:
    - `functions` — в порядке объявления: `name`, `inline`, `params`
      (`[{"name","ty"}]`), `ret`, `span {line,column}`;
    - `variables` — в объявлении: `function`, `name`, `ty` (из `let`);
    - `used_operations` — отсортированные уникальные имена операций из
      `Expr::Call`, известные в `BUILTIN_OPS`;
    - `relevant_operations` — объекты `operations` для `used_operations`
      (отсортированы по имени) — чтобы подсказка работала и при усечённом
      общем списке;
    - `called_functions` — отсортированные уникальные имена из `(call ...)`;
    - `unknown_operations` — отсортированные имена операций из файла, которых
      нет в `BUILTIN_OPS` (явно помечены, не выдумываются).

Локальный анализ: `lexer::tokenize` → `parser::parse` → `sema::check`.
- Лекс/парс-ошибка: `status: "error"`, `diagnostics` заполнены кодами схемы 2,
  `source: null`, глобальная часть контекста всё равно возвращается;
- sema-ошибки: `status: "error"`, `diagnostics` заполнены, `source` строится
  по AST (функции/переменные/используемые операции доступны);
- код возврата: `0` — `status: "ok"`, `1` — `status: "error"` (как у
  компиляции); stderr пуст; JSON всегда один валидный объект.
- Скрытых чтений других файлов и запусков нет; путь файла — только явный
  аргумент.

### 4. Бюджет токенов (`--token-budget`)

- Оценка: `estimated_tokens = ceil(len_utf8(JSON) / 4)` — детерминированная
  приближённая оценка (не токенизатор; формула фиксируется в SPEC), считается
  по итоговому JSON.
- По умолчанию `4000`; диапазон `256..=200000`; вне диапазона/не число —
  `E_CLI_USAGE`.
- Усечение детерминированное, приоритет сохранения (сверху вниз):
  1) заголовок (`schema_version`… `diagnostics`), 2) `target`, `limits`,
  3) `source` (+ `diagnostics`), 4) `grammar`, 5) `rules`/`type_rules`/
  `conversions`, 6) `types`, 7) `relevant_operations` и `used_operations`,
  8) `memory`, 9) `vectorization`, 10) `unsupported`, 11) `operations`
  (префикс по имени), 12) `diagnostics_catalog` (префикс), 13) `examples`
  (с конца).
- Механизм: изначально все разделы; пока оценка > бюджета — усекается
  низший по приоритету непустой раздел (сначала массивы поэлементно с конца,
  затем раздел помечается как усечённый/пустой); имена усечённых разделов
  попадают в `truncated_sections`, `truncated = !truncated_sections.is_empty()`.
  При минимальном бюджете (256) ответ обязан быть валидным JSON с заголовком и
  ключевыми ограничениями; зависаний/циклов нет.
- Свойства (проверяются тестами): `estimated_tokens <= token_budget` всегда;
  с ростом бюджета `estimated_tokens` не убывает, содержимое не уменьшается
  (монотонность размера массивов); при большом бюджете `truncated=false` и
  полные 171 операция / 23 каталога / 18 правил / все примеры; два прогона
  побайтово равны.

### 5. Единый источник истины (`src/spec.rs` + новый `src/context.rs`)

- `src/spec.rs`: разбить `dump()` на переиспользуемые построители секций
  (`pub(crate)`): `target_json`, `types_json`, `operations_json`,
  `operations_json_prefix(n)`, `diagnostic_codes_json`,
  `diagnostic_catalog_json`, `diagnostic_catalog_json_prefix(n)`,
  `grammar_json`, `semantics_json`, `memory_json`, `limits_json`,
  `vectorization_json`, `unsupported_json`, `capabilities_json`; `dump()`
  собирает их в прежнем порядке/байтах (вывод `--dump-spec` схемы 3 не
  меняется — sha256 `39a71c77…` сохраняется).
- `src/context.rs` (новый, подключается в `src/lib.rs`): глобальный и локальный
  контекст, встроенные `EXAMPLES` (сниппеты компилируются тестами), сборка
  JSON по схеме выше, оценка токенов и усечение; использует только
  `spec`/`sema::BUILTIN_OPS`/`spec::op_category`/`diagnostic`/`lexer`/`parser`/
  `sema::check`/`ast` — без дублирования таблиц операций/кодов/причин.
- Рендер массива диагностик схемы 2 переиспользуется из `src/diagnostic.rs`
  (при необходимости — небольшой `pub`-хелпер; формат полей не меняется).
- Внешних зависимостей не добавлять; `src/lib.rs` получает `pub mod context;`.

### 6. Тесты (`tests/e2e_stage48.rs`, ~6–7 тестов + обновления старых)

- `context_global_schema_and_determinism`: `--llm --context` без файла —
  код 0, один JSON, `schema_version: 1`, `kind: "context"`, `scope: "global"`,
  `file: null`, stderr пуст, файлов не создаёт, два прогона равны;
  `target`/`limits`/`memory`/`unsupported`/`capabilities`-совместимые срезы
  совпадают с `--dump-spec` (сравнение распарсенных объектов); `types` 11,
  `rules` 18, `grammar.forms` 10; при `--token-budget 200000` —
  `operations` 171, `diagnostics_catalog` 23, `truncated=false`.
- `context_local_file_analysis`: файл `examples/02_while_sum.sl` и крупный
  `projects/mlp_engine/mlp_engine.sl` — `scope: "file"`, `file` как передан,
  `functions` в порядке объявления (`_start`), `variables`, `used_operations`
  (отсортированы, все есть в `operations`), `relevant_operations` совпадают по
  именам, `unknown_operations: []`; файл с `(sys.exit missing)` —
  `status: "error"`, код 1, `diagnostics` содержит `E_SEMA_UNKNOWN_NAME`,
  `source.functions` присутствует; файл с синтаксической ошибкой — код 1,
  `source: null`, валидный JSON; файл с `foo.bar` — `unknown_operations`
  содержит `"foo.bar"` и его нет в `operations`.
- `context_token_budget_truncation`: бюджеты 256, 600, 1200, 4000, 200000 —
  всегда `estimated_tokens <= token_budget`, валидный JSON, детерминизм;
  при 600 `truncated=true`, `truncated_sections` непуст и в фиксированном
  порядке; монотонность (`estimated_tokens` и число операций не убывают с
  ростом бюджета); неверные значения (`0`, `255`, `200001`, `abc`, без
  `--context`) → код 2, `E_CLI_USAGE` (в `--llm` — JSON, stderr пуст).
- `context_examples_are_real`: каждый встроенный пример из `context.examples`
  компилируется (`--llm --check`, код 0) и исполняется с `expected_exit`;
  исходник примера непуст и не содержит неизвестных операций.
- `dump_capabilities_matches_spec`: `--dump-capabilities` и
  `--llm --dump-capabilities` — код 0, один JSON, `schema_version: 1`,
  `kind: "capabilities"`, `spec_version: 3`, `compiler_version` = версии
  пакета; `capabilities` совпадает по составу/значениям с
  `--dump-spec.capabilities` (поля `context` и `dump_capabilities` = `true`,
  `verify`/`explain`/`mcp`/`docs_ai` = `false`); порядок полей фиксирован;
  файлов не создаёт.
- `context_cli_conflicts_and_help`: конфликты `--context` с `--dump-spec`,
  `--dump-capabilities`, `-o`, `-S`, `--check`, `--no-vec`, `--bounds-check`;
  `--dump-capabilities` с файлом, `--dump-spec`, `--context`, `--no-vec` —
  код 2, `E_CLI_CONFLICT` (с `--llm` JSON); `-h` содержит `--context`,
  `--token-budget`, `--dump-capabilities`, и не упоминает их как
  отсутствующие; `--context --llm --diagnostics=text` — существующий конфликт.
- Обновления существующих тестов (явно, без ослабления):
  - `e2e_stage46::ai_cli_gaps_probed_on_live_binary`: `--context` и
    `--dump-capabilities` убираются из списка отсутствующих команд (проверка
    новых команд — в `e2e_stage48`);
  - `e2e_stage47`: в `capabilities` `context`/`dump_capabilities` = `true`,
    `unsupported.ai_commands` содержит `--verify`/`--explain` и не содержит
    `--context`/`--dump-capabilities`; остальные ожидания (включая
    sha256/схему 3 и детерминизм) не ослабляются;
  - при изменении числа тестов/файлов/строк — `scripts/status.py --write`,
    счётчики `README.md`/`docs/ci.md`.

### 7. Документация и закрытие

- `SPEC.md`: новый §10.2 «Контекстная помощь (`--context`)» (схема 1, поля и
  порядок, локальный анализ, бюджет/приоритеты усечения, коды возврата) и
  §10.3 «`--dump-capabilities`»; §10 (таблица опций и конфликты), §10.1
  (`capabilities.context/dump_capabilities` = true, `unsupported.ai_commands`
  без них; `spec_version` 3 не меняется).
- `STATUS.md`: возможности (`--context`, `--dump-capabilities`), ограничения
  (что осталось: `--verify`, `--explain`, MCP, `docs/ai/*`, лимиты
  недоверенного ввода), приоритеты (следующий — 49), facts через `--write`.
- `README.md` (CLI-таблица, примеры команд, модуль `src/context.rs`, счётчики,
  абзац этапа 48), `AGENTS.md` (команды контекста/бюджета/capabilities в
  разделах запуска и проверки, машинный цикл), `docs/ci.md` (числа/этапы),
  `docs/results.md`, `docs/plans/stage-48.md` (итог), `ROADMAP-AI.md` (этап 48
  закрыт, следующий — 49), `docs/plans/README.md`, `docs/audit-stage-46.md`
  §5.1/§10 (A46-02 закрыт, A46-09 закрыт, A46-10 — частично: новые ответы
  версионированы и валидируются, JSON Schema-артефакты остаются 49/53).

## Границы

- Не менять `--dump-spec` схемы 3 (содержимое/порядок/версию) — кроме полей
  `capabilities.context/dump_capabilities` и `unsupported.ai_commands`,
  которые отражают факт появления команд; `--dump-spec` остаётся байт-стабильным
  в рамках нового состояния (sha256 пересчитывается и фиксируется в results).
- Не менять отчёт `--llm` схемы 2, диагностики, оптимизации, кодоген, ABI,
  семантику языка; не добавлять `--verify`/`--explain` (этапы 50/51), MCP (52),
  `docs/ai/*` (53), JSON Schema-артефакты и валидатор (49/53).
- Не добавлять внешние крейты; не читать скрытые файлы и не исполнять
  программы из контекста; контекст не утверждает корректность программы.
- Не ослаблять существующие тесты; обновления `e2e_stage46`/`e2e_stage47` —
  явные, с сохранением остальных проверок.

## Риски и решения

- **Дрейф контекста и манифеста** — контекст собирается из тех же построителей
  `spec.rs` и перечислений/констант компилятора; тесты сверяют совпадение
  `target`/`limits`/`memory`/`types`/`rules`/`operations`/`unsupported` и
  `capabilities` с `--dump-spec`, а `operations`/`types` — с `BUILTIN_OPS`/
  `Ty`; встроенные примеры компилируются и исполняются в тестах.
- **Бюджет токенов и детерминизм** — фиксированная формула `ceil(bytes/4)`,
  фиксированный порядок приоритетов и усечения, два прогона равны; тесты
  проверяют границы (256/200000), монотонность и `estimated_tokens <= budget`.
- **Ошибки во входном файле** — контекст не падает: лекс/парс → `status:
  error`, `source: null`; sema → `status: error` + `source` по AST; коды
  возврата 0/1/2 как у остального CLI; stderr пуст в машинном режиме.
- **Производительность** — все AI-команды opt-in и не запускают codegen/
  `nasm`/`ld`; обычная компиляция не замедляется (`.asm` 27 исходников
  совпадает с baseline `96772997…`).
- **Непреднамеренные обещания** — `unsupported`/`capabilities` отражают
  только реально реализованное; тесты сверяют значения `capabilities` с
  живыми командами (`--context`/`--dump-capabilities` работают, `--verify` и
  др. дают `E_CLI_USAGE`).

## Критерии приёмки

- `sandyc --llm --context [<файл.sl>] [--token-budget N]` возвращает
  детерминированный, ограниченный по размеру, машинно-читаемый контекст
  (схема 1) для написания/исправления программы; глобальный и локальный
  срезы согласованы со спецификацией схемы 3 и компилятором; примеры
  исполняемы; обычная компиляция не затронута.
- `sandyc --llm --dump-capabilities` (и без `--llm`) возвращает машинный
  `capabilities`-ответ схемы 1, совпадающий с `--dump-spec.capabilities`.
- Тесты (`tests/e2e_stage48.rs` и обновлённые старые) покрывают схему,
  детерминизм, усечение бюджета, локальный контекст на `examples/`/`projects/`,
  malformed-файлы, конфликты CLI, исполняемость примеров и отсутствие
  человекочитаемого текста в JSON stdout; существующие проверки не ослаблены.
- `cargo fmt --check`, `cargo build --release`, `env -u DISPLAY cargo test`
  (все зелёные; счётчики синхронизированы), `env -u DISPLAY ./scripts/ci.sh` —
  `CI OK` (40/40 сборок, ELF/ISA 0, детерминизм, `sldiff` L1–L6, `status.py
  --check`), sha256 27 `.asm` = `96772997…` (кодоген не менялся).
- Документация (`SPEC.md` §10.2/§10.3/§10.1/§10, `STATUS.md`, `README.md`,
  `AGENTS.md`, `docs/ci.md`, `docs/results.md`, `docs/audit-stage-46.md`
  §5.1/§10, `ROADMAP-AI.md`, `docs/plans/README.md`, `stage-48.md`) обновлена;
  этап закоммичен и запушен, GitHub Actions — success.

## Результат этапа

- `src/context.rs` (новый: глобальный/локальный контекст, 5 встроенных
  исполняемых примеров, бюджет токенов `ceil(len/4)` и детерминированное
  усечение по 13 приоритетам, `--dump-capabilities`), `pub(crate)`-построители
  секций в `src/spec.rs`, `pub mod context` в `src/lib.rs`, `render_diagnostics`
  в `src/diagnostic.rs`, новые опции и конфликты в `src/main.rs`/`USAGE_TEXT`.
- `--llm --context [<файл.sl>] [--token-budget N]` и
  `--dump-capabilities` схемы 1; `--dump-spec` схемы 3 сохранил 12 ключей и
  порядок: изменились только `capabilities.context`/`dump_capabilities`
  (`true`) и `unsupported.ai_commands` (убраны реализованные команды) —
  37 145 Б, sha256 `45e5d93b3be3c4abac17bdf840db927f53ca158e3c9501ce024f065c8a9d3ce3`.
- `tests/e2e_stage48.rs` (7 тестов) + обновлённые `e2e_stage46`/`e2e_stage47`
  без ослабления проверок; всего **384 теста, 60 suites**; `scripts/ci.sh` —
  `CI OK`, `.asm` 27 исходников — sha256 `96772997…` (кодоген не менялся).
- Обновлённые `SPEC.md` (§10, §10.1, §10.2, §10.3), `STATUS.md`, `README.md`,
  `AGENTS.md`, `docs/ci.md`, `docs/results.md`, `docs/audit-stage-46.md`
  (§5.1/§10), `ROADMAP-AI.md`, `docs/plans/README.md`, `docs/plans/stage-48.md`.
- Закрыты `A46-02`, `A46-09`; `A46-10` — частично (новые ответы
  версионированы, детерминированы и валидируются тестами; формальные JSON
  Schema-артефакты и валидатор остаются этапам 49/53).
