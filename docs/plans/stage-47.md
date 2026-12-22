# Этап 47. Полная машиночитаемая спецификация языка

Статус: **завершён 22.12.2026**. Основание:
[`ROADMAP-AI.md`](ROADMAP-AI.md), этап 47; [`ARCH.md`](../../ARCH.md) §5;
аудит этапа 46 — [`audit-stage-46.md`](../audit-stage-46.md) (пробелы
`A46-01`, `A46-11`, частично `A46-09` и `A46-10`); предыдущий этап
[`stage-46.md`](stage-46.md) + хотфикс парсера `6d184b8`. Кодоген,
автовекторизация, ABI и формат JSON-отчёта `--llm` (схема 2) не меняются.

## Цель

Довести `sandyc --dump-spec` (схема 2) до полного машинно-читаемого контракта
языка (`spec_version` 3): грамматика, правила sema и ABI-лимиты, модель памяти
и гарантии `--bounds-check`, условия и причины автовекторизации, платформа,
явный список неподдерживаемого, `capabilities`. Единственный источник истины —
Rust-структуры/перечисления компилятора; экспорт не дублирует таблицы и
проверяется тестами на согласованность с компилятором и `SPEC.md`. Заодно
решается `A46-11` (`--llm --dump-spec`).

## Исходное состояние (проверено 22.12.2026, `HEAD 6d184b8`, дерево чистое)

* Тесты/CI: **372 passed, 0 failed, 58 suites** (367 интеграционных + 5 unit,
  52 файла), `scripts/ci.sh` — `CI OK` (40/40 сборок, ELF/ISA 0, детерминизм,
  `sldiff` L1–L6 `ok=4 fail=0`, `status.py --check`); sha256 27 `.asm` —
  `967729971a4a5e70f9ab06ad834ada22704cd6a0fe97f9ce8b0b205bfd36edef`.
* `--dump-spec`: `spec_version: 2`, `report_schema_version: 2`, 12 ключей
  верхнего уровня в фиксированном порядке (`spec_version`,
  `report_schema_version`, `language`, `compiler_version`, `target`, `types`,
  `operations`, `diagnostic_codes`, `diagnostic_catalog`,
  `optimization_categories`, `optimization_reasons`, `optimization_catalog`);
  20 643 Б, sha256 `2661a75650ee70888f3cc583208cadbf7998ab722a8c8c08cb847da15a585729`;
  `types` 11, `operations` 171 (`name`/`params`/`result`),
  `diagnostic_codes`/`diagnostic_catalog` 23, `optimization_categories` 4,
  `optimization_reasons`/`optimization_catalog` 12.
* Код экспорта: `src/spec.rs` (119 строк) — `dump()` собирает строку из
  `BUILTIN_OPS` (`src/sema.rs`), `DiagnosticCode::ALL`/`DiagnosticKind`
  (`src/diagnostic.rs`), `OptimizationReason::ALL`/`OptimizationCategory::ALL`
  (`src/vectorize.rs`); списки операций/кодов/причин не дублируются.
* Лимиты сейчас не экспортируются и частично зашиты в коде: предел вложенности
  `parser::MAX_NESTING = 256` (`src/parser.rs`, хотфикс 22.12.2026), ABI-лимиты
  `ints > 6` / `vecs > 8` в `src/sema.rs:1517,1528` (констант нет).
* `main.rs:211`: `--dump-spec` + `--llm` → `E_CLI_CONFLICT` (код 2);
  справка `-h` (2 389 Б) перечисляет этот конфликт.
* Тесты, жёстко фиксирующие схему 2 (обновляются осознанно, без ослабления):
  - `tests/e2e_stage35.rs::dump_spec_is_complete_sorted_and_deterministic`
    (`spec_version == 2`, порядок/состав 12 ключей, 171 операция);
  - `tests/e2e_stage43_diag.rs::json_report_shape_and_dump_spec_v2`
    (`starts_with("{\"spec_version\":2,\"report_schema_version\":2,")`);
  - `tests/e2e_stage44.rs::dump_spec_v2_catalog` (порядок ключей, точная
    подстрока `diagnostic_catalog`, конфликт `--dump-spec --llm`);
  - `tests/e2e_stage45.rs::status_facts_match_live_truth` (`field facts
    spec_version == "2"`);
  - `tests/e2e_stage46.rs::dump_spec_baseline_is_schema_2_and_complete`
    (версия 2, 12 ключей, счётчики, отсутствие `grammar`/`semantics`/`limits`/
    `description`/`rules`) и `ai_cli_gaps_probed_on_live_binary` (ожидает
    `E_CLI_CONFLICT` для `--llm --dump-spec`);
  - `scripts/status.py:95–107` — список обязательных ключей манифеста.
* `SPEC.md` §10.1 описывает схему 2 и прямо откладывает формальную грамматику
  и правила областей видимости; §4 (грамматика), §4.1 (требования, включая
  п.9 о вложенности 256), §6 (171 операция), §7.1–7.2 (память и
  `--bounds-check`), §8 (ABI), §8.1 (автовекторизация), §9.2 (коды/`details`).
* `AGENTS.md` и `README.md` упоминают «схему 2»/`--dump-spec` v2 в нескольких
  местах; `docs/audit-stage-46.md` §5.1 фиксирует `A46-01`, `A46-09`,
  `A46-11`, а тесты `e2e_stage46` намеренно пиннят пробелы.

## Подтверждённые разрывы (подлежат закрытию)

1. **`A46-01`**: в манифесте нет грамматики (форм `fn`/`inline fn`/`let`/
   `set`/`ret`/`if`/`else`/`while`/вызов операции, выражения, лексика),
   правил sema и ABI-лимитов, модели памяти и гарантий/исключений
   `--bounds-check`, условий автовекторизации и семантики 12 причин,
   явного списка неподдерживаемых возможностей, описаний/категорий операций;
   `diagnostic_catalog.stage` — одна стадия на код, тогда как
   `E_TOOL_NOT_FOUND`/`E_TOOL_FAILED` во время работы получают и `assemble`
   (`nasm`), и `link` (`ld`).
2. **`A46-11`**: `--llm --dump-spec` → `E_CLI_CONFLICT`, хотя ARCH §4
   предлагает эту команду.
3. **`A46-09` (частично)**: нет машинного `capabilities`; отдельный
   `--dump-capabilities` — этап 48, но секция `capabilities` в спецификации
   должна появиться здесь (единый источник).

## Объём и порядок работ

1. **Единый источник и константы.**
   - Вынести ABI-лимиты в `src/sema.rs` (`pub const MAX_INT_PARAMS = 6`,
     `pub const MAX_VEC_PARAMS = 8`) и использовать их в `check_fn` и в
     экспорте; `parser::MAX_NESTING` уже `pub const`.
   - Расширить `src/spec.rs` до `spec_version: 3` из статических Rust-таблиц и
     существующих перечислений; никаких копий `BUILTIN_OPS`/`DiagnosticCode`/
     `OptimizationReason` в новых списках.
2. **Схема 3 (`--dump-spec`).**
   - Сохранить 12 существующих ключей и их порядок **без изменений**;
     все новые ключи добавить **после** `optimization_catalog` в фиксированном
     порядке:
     1. `grammar` — формы (`fn`, `inline fn`, `let`, `set`, `ret`, `if`/`else`,
        `while`, вызов операции/`call`), выражения (`int`/`float`/`str`/
        `ident`/вызов), лексические правила (комментарий `;`, литералы,
        строки/escape), зарезервированные имена/префиксы (`__inl_`, `__vec_`),
        обязательная точка входа `_start`.
     2. `semantics` — правила §4.1 в машинном виде (уникальность имён,
        запрет затенения, типы условий, обязательный `ret`/расходящийся хвост,
        недостижимый код, `inline fn`-ограничения, `_start`, запрет
        рекурсии, ABI-лимиты, отсутствие неявных приведений, правило
        `Int >= 0` для `u64`/`ptr`, литерал float = `f64`).
     3. `memory` — модель памяти и `--bounds-check` (§7.1–7.2): объекты/
        регионы, `alloc_aligned` (степень двойки, размер ≥ выравнивания),
        что проверяется и что не проверяется (кадры стека, C-строки в
        `sys.open`, объектная идентичность отсутствует, таблица `mmap` 64
        записи и её снятие), PANIC 101; явные гарантии/исключения, без
        заявлений о полной memory safety.
     4. `limits` — действующие пределы: `nesting_depth: 256` (из
        `parser::MAX_NESTING`), ABI-параметры 6/8 (из `sema`), `mmap`-таблица
        64, дефолты инструментов модели (`slref --max-steps` 50 000 000,
        `sldiff --max-steps` 5 000 000, `sldiff --timeout-ms` 5000) с явной
        пометкой, что это дефолты CLI, а не лимит компилятора.
     5. `vectorization` — условия применимости (`f64`/`f32`-циклы,
        element-wise/masked/reduction, `--no-vec`/`--bounds-check` отключают),
        отображение 12 причин в семантику (стабильные коды не менять) и
        запрет новых видов (целочисленные циклы и float→int не векторизуются).
     6. `unsupported` — явный список неподдерживаемого: AVX2/FMA/BMI1/BMI2/
        AVX-512/VAES, 256-битные целочисленные векторы, closures/структуры/
        массивы/generics/GC/модули/libc, рекурсия и `alloc_aligned` в
        `inline fn`, `inline fn` в `thread.spawn`, неявные приведения,
        warnings, отсутствующие `--verify`/`--explain`/`--context`/MCP
        (со ссылкой на этапы 48–52/53); формулировки сверять с `sema`/SPEC,
        не выдумывать.
     7. `capabilities` — машинный перечень возможностей/ограничений
        (`compile`, `check`, `llm_json`, `dump_spec`, `context`/`verify`/
        `explain`/`mcp` = `false` до этапов 48/50/51/52, `bounds_check`,
        `auto_vectorization`, `model_levels` L1–L5, `generator_levels` L1–L6)
        — единый источник для этапов 48/53.
   - Аддитивные поля существующих объектов — только в конец и без изменения
     уже существующих полей/порядка: `operations[]` получает `category`
     (фиксированный словарь: `int`, `float`, `vector`, `memory`, `atomic`,
     `sync`, `syscall`, `string`, `io`, `time`, `thread`, `aes`, `crc`,
     `runtime` — итоговый набор зафиксировать тестом), `diagnostic_catalog[]`
     получает `stages` (все возможные стадии; для `E_TOOL_*` —
     `assemble`+`link`); `optimization_catalog[]` можно оставить как есть.
   - `spec_version: 3`; `report_schema_version` остаётся `2`;
     `compiler_version` не меняется (релиз — этап 53).
   - Вывод байт-детерминирован (два прогона совпадают), файлов не создаёт,
     stderr пуст, код 0.
3. **`A46-11`: `--llm --dump-spec`.** Разрешить комбинацию: `--dump-spec`
   печатает тот же манифест v3 (флаг `--llm` для него избыточен и ни на что не
   влияет); обновить `src/main.rs` (проверка конфликта, `USAGE_TEXT`), SPEC
   §10/§10.1, тесты конфликтов (`e2e_stage44`, `e2e_stage46`) явно.
   Остальные конфликты (`--check`/`-S`/`-o`/файл/`--no-vec` и т. п.)
   сохранить как есть.
4. **Валидация в тестах (новый `tests/e2e_stage47.rs` + обновления старых).**
   - Схема: верхнеуровневые ключи и порядок (12 старых + 7 новых), размеры
     счётчиков, `operations` отсортированы и уникальны, каждый `category` из
     словаря, `diagnostic_catalog[].stages` содержит статический `stage`.
   - Согласованность с компилятором: набор операций = `BUILTIN_OPS` (171),
     коды = `DiagnosticCode::ALL` (23), `kind` = 19, причины = 12, категории =
     4; ABI-лимиты в манифесте совпадают с реальной проверкой (функция с 7
     i64-параметрами и с 9 vec-параметрами отвергается `sema`, а с 6/8 —
     компилируется); `limits.nesting_depth == 256` совпадает с поведением
     (256 уровней — ок, 257 — `E_PARSE_INVALID_FORM`, 50 000 — код 1 без
     падения); таблица `mmap` 64 записи — по коду/SPEC.
   - Согласованность с `SPEC.md`: типы/171 операция/23 кода/12 причин/6+8
     параметров/256 вложений/64 mmap-записи/список запрещённых наборов
     Instruction — тесты читают `SPEC.md` и сверяют с манифестом (без
     ослабления: при расхождении тест падает).
   - Грамматика: каждая форма из `grammar.forms` принимается компилятором
     (минимальная программа с `--check`), зарезервированные слова/префиксы
     отвергаются sema/парсером; `--dump-spec` не создаёт файлов; два прогона
     побайтово равны; `--llm --dump-spec` == `--dump-spec`, код 0,
     stderr пуст.
   - Обновления существующих тестов (осознанно, без удаления проверок):
     `e2e_stage35` (версия 3), `e2e_stage43_diag` (версия 3),
     `e2e_stage44` (порядок 12+7, точная подстрока каталога с `stages`,
     `--llm --dump-spec` теперь успех), `e2e_stage45`
     (`facts.spec_version == "3"`), `e2e_stage46` (переписать baseline-тест на
     схему 3: новые ключи, отсутствие старого «нет пробела», хотфикс-тест
     вложенности сохранить; `ai_cli_gaps_probed` — `--llm --dump-spec` успех).
   - `scripts/status.py`: расширить список обязательных ключей манифеста
     новыми 7; блок `facts` в `STATUS.md` обновить `--write` (`spec_version`
     3), при необходимости добавить счётчик форм/разделов (решение
     зафиксировать в плане и тестах).
5. **Документация и закрытие.**
   - `SPEC.md`: §10.1 — схема 3 (полный состав/порядок/семантика разделов,
     сохранение 10.1-совместимости схемы 2), §9.2 — `stages` у
     диагностического каталога, §10 — `--llm --dump-spec`; при необходимости
     уточнить §4/§7/§8 ссылками на машинный экспорт (без изменения самих
     правил).
   - `STATUS.md` (facts через `--write`, рукописные ограничения: «полной
     грамматики в --dump-spec нет» убрать, т.к. появилась; остаётся отсутствие
     JSON Schema-артефактов/валидации (A46-10, этапы 49/53)), `README.md`
     (описание `--dump-spec` v3, счётчики тестов), `AGENTS.md` (схема 3,
     новые разделы как источники контекста), `docs/ci.md` (если меняются
     шаги/числа), `docs/results.md`.
   - `docs/audit-stage-46.md` §10: `A46-01` — закрыт в этапе 47, `A46-11` —
     закрыт, `A46-09` — частично (capabilities в spec, CLI в этапе 48),
     `A46-10` — частично (описание в манифесте, JSON Schema-артефакты
     в 49/53); `ROADMAP-AI.md` этап 47 закрыт (пункты `[x]`, итог),
     следующий — 48; `docs/plans/README.md`.

## Границы

- Не менять `--llm`-отчёт (схема 2), `diagnostics`, `optimizations`, кодоген,
  автовекторизацию, ABI, семантику языка и уже существующие поля `--dump-spec`.
- Не добавлять `--context`/`--verify`/`--explain`/`--dump-capabilities`
  (этапы 48/50/51) и JSON Schema-файлы/валидатор (49/53); секция
  `capabilities` в манифесте — только описание фактического состояния.
- Не добавлять внешние Rust-крейты; не менять `nasm`/`ld`-путь и CI-шаги без
  крайней необходимости.
- Не ослаблять существующие тесты; обновление ожиданий схемы — явное,
  с сохранением всех проверок и отдельной записью в отчёте этапа.
- Не заявлять в `unsupported`/`memory` недоказанного: каждая строка
  машинной спецификации подтверждается тестом или кодом компилятора.

## Риски и решения

- **Дрейф машинной спецификации и кода** — константы и таблицы только в
  Rust-коде компилятора (`sema`/`parser`/`vectorize`/`diagnostic`), `spec.rs`
  их экспортирует; тесты сверяют экспорт с поведением и с `SPEC.md`.
- **Ломание схемы 2 для потребителей** — старые 12 ключей и их порядок
  сохраняются; новые поля только в конец объектов; версия явно 3; старые
  поля читаются теми же потребителями (тесты обратной совместимости полей
  сохраняются, ожидания версии обновляются явно).
- **Рост размера манифеста** — допустим (opt-in); на обычную компиляцию не
  влияет (тесты/замеры времени: `--check`/полная сборка без изменений,
  `.asm` 27 исходников совпадает с baseline `96772997…`).
- **Ложные утверждения в `unsupported`/`memory`** — включённые факты
  проверяются тестами на живом компиляторе (`E_SEMA_UNSUPPORTED_INSTRUCTION`,
  PANIC 101 под `--bounds-check`, отказ 7-го параметра и т. п.).

## Критерии приёмки

- `sandyc --dump-spec` (схема 3) описывает язык и ограничения полностью и
  машинно-читаемо: старые 12 ключей и порядок сохранены, добавлены
  `grammar`/`semantics`/`memory`/`limits`/`vectorization`/`unsupported`/
  `capabilities` в фиксированном порядке; вывод детерминирован, файлов не
  создаёт, код 0, stderr пуст; `--llm --dump-spec` разрешён и совпадает.
- Тесты (`tests/e2e_stage47.rs` + обновлённые старые) валидируют схему,
  согласованность с `BUILTIN_OPS`, кодами, причинами, ABI-лимитами, пределом
  вложенности, `SPEC.md` и поведением компилятора; существующие проверки не
  ослаблены.
- `cargo fmt --check`, `cargo build --release`, `env -u DISPLAY cargo test`
  (все зелёные; счётчики синхронизированы в `README.md`/`STATUS.md`),
  `env -u DISPLAY ./scripts/ci.sh` — `CI OK` (40/40 сборок, ELF/ISA 0,
  детерминизм, `sldiff` L1–L6 `ok=4 fail=0`, `status.py --check`); `.asm` 27
  исходников побайтово совпадает с baseline `96772997…` (кодоген не менялся).
- Документация (`SPEC.md` §10.1/§9.2/§10, `STATUS.md`, `README.md`,
  `AGENTS.md`, `docs/ci.md`, `docs/results.md`, `docs/audit-stage-46.md` §10,
  `ROADMAP-AI.md`, `docs/plans/README.md`) соответствует новому состоянию;
  этап закоммичен и запушен, GitHub Actions — success.

## Результат этапа

- `src/spec.rs` (схема 3), константы ABI в `src/sema.rs`, разрешение
  `--llm --dump-spec` в `src/main.rs`/справке.
- `tests/e2e_stage47.rs` + обновлённые `e2e_stage35/43_diag/44/45/46`,
  `scripts/status.py`.
- Обновлённые `SPEC.md`, `STATUS.md`, `README.md`, `AGENTS.md`, `docs/ci.md`,
  `docs/results.md`, `docs/audit-stage-46.md` §10, `ROADMAP-AI.md`,
  `docs/plans/README.md`.

## Итог

Этап выполнен 22.12.2026. `--dump-spec` переведён на схему 3 (`spec_version`
3, `report_schema_version` 2; 37 209 Б, sha256
`39a71c772ad24d6352c07d37dc6a828bb6ee98ea1bd045ba779e06031e6a88ec`, два
прогона совпали): 12 ключей схемы 2 и их порядок сохранены, добавлены
`grammar` (10 форм, лексика, резерв), `semantics` (18 правил, `conversions`),
`memory` (модель, `bounds_check`, mmap 64), `limits` (вложенность 256,
ABI 6/8, дефолты `slref`/`sldiff`), `vectorization` (12 причин),
`unsupported`, `capabilities`; `operations[].category` (15 категорий),
`diagnostic_catalog[].stages` (`assemble`+`link` у `E_TOOL_*`).
`--llm --dump-spec` разрешён (A46-11). Константы лимитов вынесены в
`sema`/`interp`/`codegen`/`spec`; `scripts/status.py` требует новые 7 ключей
манифеста. Закрыты `A46-01`, `A46-11`, частично `A46-09`/`A46-10` (журнал —
`docs/audit-stage-46.md` §10). `tests/e2e_stage47.rs` — 5 тестов, всего
**377 тестов, 59 suites** (372 интеграционных + 5 unit, 53 файла);
`scripts/ci.sh` — `CI OK` (40/40 сборок, ELF/ISA 0, детерминизм, `sldiff`
L1–L6 `ok=4 fail=0`, `status.py --check`); `.asm` 27 исходников побайтово
совпал с baseline `96772997…` (кодоген, ABI и отчёт схемы 2 не менялись).
Документация обновлена: `SPEC.md` §10.1/§9.2/§10, `STATUS.md`, `README.md`,
`AGENTS.md`, `docs/ci.md`, `docs/results.md`, `ROADMAP-AI.md`,
`docs/plans/README.md`, `docs/audit-stage-46.md` §10.
