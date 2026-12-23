# Этап 49. Расширенные диагностики и структурированные исправления

Статус: **завершён 23.12.2026**. Основание:
[`ROADMAP-AI.md`](ROADMAP-AI.md), этап 49; [`ARCH.md`](../../ARCH.md) §7;
аудит этапа 46 — [`audit-stage-46.md`](../audit-stage-46.md) (пробел `A46-05`,
частично `A46-10`); политика схем — §7 отчёта; этап 44 (схема отчёта v2),
этап 47 (`--dump-spec` схема 3), этап 48 (`--context`/`--dump-capabilities`
схема 1). Кодоген, автовекторизация, ABI, оптимизации и грамматика языка не
меняются; `--dump-spec` меняется только значением `report_schema_version`
(2 → 3) — `spec_version` остаётся 3.

## Цель

Расширить машинную диагностику до схемы отчёта 3: у каждой диагностики
появляется массив структурированных `suggestions` (`kind`, `description`,
`safe`, `certainty`, `example`), все 23 кода получают осмысленные машинные
`details`, а каскадные диагностики из одной первопричины устраняются без
сокрытия реальных ошибок. Агент должен определять по JSON ошибку, место,
причину и следующее безопасное исправление, не разбирая `message`.
Исправления носят рекомендательный характер: компилятор никогда не изменяет
исходник и не применяет небезопасные правки.

## Исходное состояние (проверено 23.12.2026, `HEAD 984b65e`, дерево чистое)

* Тесты/CI: **384 passed, 0 failed, 60 suites** (379 интеграционных + 5 unit,
  54 файла тестов); `src` — 19 файлов, 18 738 строк; `scripts/ci.sh` —
  `CI OK` (40/40 сборок, ELF/ISA 0, детерминизм, `sldiff` L1–L6 `ok=4 fail=0`,
  `status.py --check`); sha256 27 `.asm` —
  `967729971a4a5e70f9ab06ad834ada22704cd6a0fe97f9ce8b0b205bfd36edef`.
* `--dump-spec`: `spec_version: 3`, `report_schema_version: 2`, 37 145 Б,
  sha256 `45e5d93b3be3c4abac17bdf840db927f53ca158e3c9501ce024f065c8a9d3ce3`;
  12 ключей схемы 2 + `grammar`/`semantics`/`memory`/`limits`/`vectorization`/
  `unsupported`/`capabilities`; `operations` 171, `diagnostic_catalog` 23;
  `capabilities.report_schema_version` = 2.
* Отчёт `--llm`/`--diagnostics=json` (схема 2): верхний уровень
  `schema_version`, `status`, `file`, `artifact`, `diagnostics`,
  `optimizations`; диагностика — `code`, `kind`, `severity`, `stage`,
  `message`, `span`, `details`, `recommendation`. `details` — `BTreeMap`
  строк; `recommendation` вычисляется `diagnostic::recommendation_for(code,
  details)` без чтения `message`. Полей `suggestions` нет ни в `src/`, ни в
  `tests/` (`src/diagnostic.rs`: `render_diagnostic`, `render_report`,
  `render_diagnostics`; `--context` переиспользует `render_diagnostics`).
* Живыми пробами 23.12.2026 подтверждены пустые `details` (`{}`) у кодов:
  `E_CLI_USAGE`, `E_CLI_CONFLICT`, `E_IO`, `E_LEX_UNTERMINATED_STRING`,
  `E_PARSE_UNEXPECTED_TOKEN`, `E_SEMA_INVALID_CONTROL_FLOW`,
  `E_SEMA_INVALID_INLINE`, `E_SEMA_INVALID_DECLARATION`, `E_CODEGEN`.
  `E_TOOL_NOT_FOUND`/`E_TOOL_FAILED` несут `tool` (и `exit_code` при
  ненулевом коде); `E_PARSE_INVALID_FORM` — `depth`/`max_depth` (единственное
  место вызова — предел вложенности в `parser.rs`). Остальные коды уже имеют
  ключи из `SPEC.md` §9.2.
* Подтверждённые каскады (одна первопричина → лишние диагностики):
  - `(fn _start () void (unknown.op 1 2) (ret))` →
    `E_SEMA_UNKNOWN_OPERATION` + **ложная** `E_SEMA_INVALID_CONTROL_FLOW`
    («недостижимый код»): `call_ty` возвращает `Ty::Never` при неизвестной
    операции, а `check_stmt` (`Stmt::Expr(e) => expr_ty(e) == Ty::Never`)
    считает оператор завершающим поток. То же для `(call missing 1)` и для
    неизвестной операции/функции как аргумента формы (`(as 1 2)`, `(store p 1)`
    и т.п. — до 2 диагностик на одну ошибку);
  - `(fn _start () void (let (x void) 1) (ret))` → `E_SEMA_INVALID_DECLARATION`
    + `E_SEMA_TYPE_MISMATCH` (`let x: void`): после недопустимого объявления
    переменная всё равно объявляется/сравнивается по типу;
  - ошибки парсера: `(fn _start () void (inline fn g () void (ret)) (ret))` →
    3 × `E_PARSE_UNEXPECTED_TOKEN`; `(fn _start () badtype (ret))` →
    `E_PARSE_UNKNOWN_TYPE` + лишняя `E_PARSE_UNEXPECTED_TOKEN` (`)`):
    `recover_to_next_form` останавливается на первом `)` с балансом 0, не
    учитывая открытую форму, и хвост функции разбирается как новые формы.
* Реальные независимые ошибки сохраняются и не считаются каскадом:
  несколько необъявленных имён, две ошибки типов в разных операторах,
  ошибки в разных формах верхнего уровня; `(sys.exit 1.5) (ret)` даёт
  `E_SEMA_TYPE_MISMATCH` + `E_SEMA_INVALID_CONTROL_FLOW` (код после
  `sys.exit` действительно недостижим — это отдельная ошибка автора).
* Тесты, пиннящие схему 2 / старые ожидания (обновляются в этапе 49 явно,
  без ослабления остальных проверок):
  - `tests/e2e_stage44.rs`: `diagnostic_schema_v2_fields` (порядок полей
    диагностики заканчивается `recommendation`), `llm_mode_is_json_contract`,
    `report_v2_optimizations_and_determinism`, `dump_spec_v2_catalog`
    (`report_schema_version` 2 и префикс манифеста),
    `recommendations_use_details_not_message`;
  - `tests/e2e_stage35.rs`: точная строка успешного отчёта
    `{"schema_version":2,...}` и `report_schema_version` 2 в манифесте;
  - `tests/e2e_stage43_diag.rs`: префиксы `{"schema_version":2,` и
    `{"spec_version":3,"report_schema_version":2,`;
  - `tests/e2e_stage45.rs`: `facts` `report_schema_version` = `2`;
  - `tests/e2e_stage46.rs`: префикс манифеста и подсчёт
    `"schema_version":2` в `--llm`-выводе;
  - `tests/e2e_stage47.rs`: `report_schema_version` 2 в манифесте и
    `capabilities`;
  - `tests/e2e_stage48.rs`: подсчёт `"schema_version":2` в CLI-ошибках
    контекста/capabilities, `capabilities.report_schema_version` 2,
    `diagnostics` в `--context`.
  `scripts/status.py` читает `report_schema_version` из `--dump-spec`
  (жёсткого ожидания нет, кроме теста `e2e_stage45`).

## Подтверждённые пробелы (подлежат закрытию)

1. **`A46-05` (P2)**: нет структурированных `suggestions`; пустые `details`
   у перечисленных выше кодов; каскады 2–3 диагностики; `recommendation` —
   одна строка без вида правки/безопасности/уверенности/примера.
2. **`A46-10` (частично)**: в этапе 49 схема отчёта v3 получает
   фиксированный контракт `suggestions`/`details`, валидируемый тестами для
   всех 23 кодов; формальные файлы JSON Schema и единый валидатор всех
   публичных ответов остаются этапу 53.

## Объём и порядок работ

### 1. Схема отчёта v3: `suggestions` (`src/diagnostic.rs`, новый `src/suggestions.rs`)

- `REPORT_SCHEMA_VERSION` в `src/spec.rs`: `2 → 3`. Верхний уровень отчёта
  не меняется (поля и порядок): `schema_version` (3), `status`, `file`,
  `artifact`, `diagnostics`, `optimizations`.
- Объект диагностики: существующие поля и порядок сохраняются, в конец
  добавляется `suggestions` (всегда массив, возможно пустой; в v3 — непустой
  для всех 23 кодов):
  `code`, `kind`, `severity`, `stage`, `message`, `span`, `details`,
  `recommendation`, `suggestions`.
- Объект предложения (фиксированный порядок полей): `kind`, `description`,
  `safe`, `certainty`, `example`.
  - `kind` — стабильный идентификатор из закрытого перечня `SuggestionKind`
    (snake_case, `SuggestionKind::ALL` в `src/suggestions.rs`, документация —
    `SPEC.md` §9.1). Набор v3 (21 значение): `check_cli_arguments`,
    `check_path`, `remove_invalid_char`, `fix_number_literal`,
    `close_string_literal`, `use_valid_escape`, `fix_syntax`,
    `use_known_type`, `declare_name`, `rename_name`, `rename_duplicate`,
    `fix_type_mismatch`, `adjust_arguments`, `use_known_operation`,
    `use_supported_operation`, `fix_control_flow`, `fix_inline_function`,
    `fix_declaration`, `fix_argument`, `inspect_internal_error`,
    `check_toolchain`.
  - `description` — непустая детерминированная строка, вычисляемая только из
    `code` и `details` (`suggestions_for(code, details)`); `message`, `span`
    и текст сообщения не читаются и не разбираются. Длина ограничена
    разумным размером (≤ 300 байт, проверяется тестом).
  - `safe` — `true` только для правки, не меняющей наблюдаемую семантику и
    однозначно определяемой `code` + `details`: в v3 это
    `fix_inline_function` для `reason` ∈ {`start_inline`, `worker_inline`,
    `multiple_returns`, `uses_alloc_aligned`, `recursive`} (снятие `inline`
    меняет только кодоген, не результат). Все остальные — `false`.
  - `certainty` — `"certain"` | `"speculative"`: «определённое» действие
    однозначно следует из `code` + `details` (`check_cli_arguments`,
    `check_path`, `close_string_literal`, `declare_name`, `adjust_arguments`,
    `fix_control_flow`, `fix_argument`, `check_toolchain`, а также
    `fix_inline_function` для перечисленных выше `safe`-причин), иначе —
    выбор/эвристика (`speculative`, в т.ч. `fix_inline_function` для
    `while_condition`).
  - `example` — строка-подсказка (≤ 120 байт) или `null`; не обязана
    компилироваться целиком, но упомянутые в ней операции/типы обязаны
    существовать (`BUILTIN_OPS`/`Ty`, проверяется тестом). Конкретные
    правила: `fix_type_mismatch` — `(<conv> x)`, если для пары
    `expected`/`actual` есть операция конверсии из `BUILTIN_OPS`
    (`f32.to_f64`, `f32.to_i64`, `f64.to_f32`, `f64.to_i64`, `i64.to_f32`,
    `i64.to_f64`), иначе `null`; `rename_name`/`use_known_operation`/
    `use_known_type` — значение `details.did_you_mean` или `null`;
    `declare_name` с `namespace=function` и `name=_start` —
    `(fn _start () void (sys.exit 0))`; остальные — `null`.
- Отображение `code → suggestions` (порядок и число фиксированы, максимум 3):
  | Код | `suggestions` (kind, …) |
  |---|---|
  | `E_CLI_USAGE` | `check_cli_arguments` (description по `reason`/`option`) |
  | `E_CLI_CONFLICT` | `check_cli_arguments` (`flag`/`conflicts_with`) |
  | `E_IO` | `check_path` (`operation`/`path`) |
  | `E_LEX_INVALID_CHAR` | `remove_invalid_char` (`character`) |
  | `E_LEX_INVALID_NUMBER` | `fix_number_literal` (`literal`) |
  | `E_LEX_UNTERMINATED_STRING` | `close_string_literal` (`prefix`) |
  | `E_LEX_INVALID_ESCAPE` | `use_valid_escape` (`escape`) |
  | `E_PARSE_UNEXPECTED_TOKEN` | `fix_syntax` (`expected`/`found_kind`/`found`) |
  | `E_PARSE_UNKNOWN_TYPE` | `use_known_type` (`type`, `did_you_mean`) |
  | `E_PARSE_INVALID_FORM` | `fix_syntax` (`depth`/`max_depth`) |
  | `E_SEMA_UNKNOWN_NAME` | `rename_name` при `did_you_mean`, иначе `declare_name` (`name`/`namespace`) |
  | `E_SEMA_DUPLICATE_NAME` | `rename_duplicate` (`name`/`namespace`/`first_line`/`first_column`) |
  | `E_SEMA_TYPE_MISMATCH` | `fix_type_mismatch` (ключи контекста `details`) |
  | `E_SEMA_ARITY_MISMATCH` | `adjust_arguments` (`operation`/`function`, `expected`, `actual`) |
  | `E_SEMA_UNKNOWN_OPERATION` | `use_known_operation` (`operation`, `did_you_mean`) |
  | `E_SEMA_UNSUPPORTED_INSTRUCTION` | `use_supported_operation` (`operation`, `feature`) |
  | `E_SEMA_INVALID_CONTROL_FLOW` | `fix_control_flow` (`reason`, `after_line`, `after_column`) |
  | `E_SEMA_INVALID_INLINE` | `fix_inline_function` (`function`, `reason`), кроме `reason=reserved_function_name` → `rename_name` (`function`) |
  | `E_SEMA_INVALID_DECLARATION` | `fix_declaration` (`reason` + субъект) |
  | `E_SEMA_INVALID_ARGUMENT` | `fix_argument` (`operation`, `argument`, `expected`) |
  | `E_CODEGEN` | `inspect_internal_error` (`reason`) |
  | `E_TOOL_NOT_FOUND` | `check_toolchain` (`tool`, `env`) |
  | `E_TOOL_FAILED` | `check_toolchain` (`tool`, `reason`, `exit_code`, `env`) |
- Правила: `suggestions_for` — чистая детерминированная функция (порядок
  элементов фиксирован, два прогона побайтово равны); исходник и артефакты
  не изменяются; новых флагов (в т.ч. `--fix`) нет; небезопасные правки
  никогда не применяются автоматически; `suggestions` не утверждают
  корректность программы.

### 2. Полные `details` для всех 23 кодов (схема v3)

Существующие ключи и их значения не переименовываются и не удаляются;
добавляются только новые ключи (значения — строки, порядок ключей —
`BTreeMap`). Минимальный контракт v3:

| Код | `details` v2 | Добавить в v3 | Где строится |
|---|---|---|---|
| `E_CLI_USAGE` | `{}` | `reason` (закрытый список: `unknown_option`, `missing_value`, `invalid_value`, `missing_input`, `extra_argument`, `missing_context`), `option` или `argument`, `value` (при `invalid_value`) | `src/main.rs::parse_args` |
| `E_CLI_CONFLICT` | `{}` | `flag`, `conflicts_with` (первый конфликтующий флаг в фиксированном порядке проверок) | `src/main.rs::parse_args` |
| `E_IO` | `{}` | `operation` (`read`/`write`), `path` | `src/main.rs`, `src/context.rs` |
| `E_LEX_INVALID_CHAR` | `character` | — | `src/lexer.rs` |
| `E_LEX_INVALID_NUMBER` | `literal` | — | `src/lexer.rs` |
| `E_LEX_UNTERMINATED_STRING` | `{}` | `prefix` (первые ≤ 24 символа содержимого литерала, UTF-8-безопасно) | `src/lexer.rs` |
| `E_LEX_INVALID_ESCAPE` | `escape` | — | `src/lexer.rs` |
| `E_PARSE_UNEXPECTED_TOKEN` | `{}` | `expected` (тег ожидаемой конструкции: `fn_form`, `fn_keyword`, `fn_name`, `lparen`, `rparen`, `param`, `param_name`, `type`, `name`, `statement`, `form_head`, `expression`, `body_end`), `found_kind` (`lparen`/`rparen`/`ident`/`int`/`float`/`str`/`eof`), `found` (лексема или `eof`) | `src/parser.rs` (хелпер `unexpected`) |
| `E_PARSE_UNKNOWN_TYPE` | `type` | `did_you_mean` (если есть единственный кандидат из 10 типов по расстоянию ≤ 2) | `src/parser.rs::expect_type` |
| `E_PARSE_INVALID_FORM` | `depth`, `max_depth` | — | `src/parser.rs::too_deep` |
| `E_SEMA_UNKNOWN_NAME` | `name`, `namespace` | `did_you_mean` (для `variable` — видимые в области имена, для `function` — имена функций; единственный кандидат с расстоянием ≤ 2; ничьи/отсутствие — ключа нет) | `src/sema.rs::lookup`, `user_call_ty` |
| `E_SEMA_DUPLICATE_NAME` | `name`, `namespace` | `first_line`, `first_column` (span первого объявления) | `src/sema.rs` (`declare`, проверка функций) |
| `E_SEMA_TYPE_MISMATCH` | `operation`/`argument`/`expected`/`actual`, `function`/`parameter`/`argument`/`expected`/`actual`, `context`/`name`/`function`/`expected`/`actual` | — (проверить полноту: `expected` и `actual` у всех контекстов, включая `if_condition`/`while_condition`/`return_type`) | `src/sema.rs` |
| `E_SEMA_ARITY_MISMATCH` | `operation` или `function`, `expected`, `actual` | — (проверить полноту у `call`, `thread.spawn`, builtin) | `src/sema.rs` |
| `E_SEMA_UNKNOWN_OPERATION` | `operation` | `did_you_mean` (единственный кандидат из `BUILTIN_OPS` с расстоянием ≤ 2) | `src/sema.rs::call_ty` |
| `E_SEMA_UNSUPPORTED_INSTRUCTION` | `operation`, `feature` | — | `src/sema.rs::call_ty` |
| `E_SEMA_INVALID_CONTROL_FLOW` | `{}` | `reason` (`unreachable_code`), `after_line`, `after_column` (позиция оператора, завершившего поток) | `src/sema.rs::check_block` |
| `E_SEMA_INVALID_INLINE` | `{}` | `function` (имя функции/воркера), `reason` (`start_inline`, `reserved_function_name`, `worker_inline`, `while_condition`, `multiple_returns`, `uses_alloc_aligned`, `recursive`) | `src/sema.rs` (все 7 мест) |
| `E_SEMA_INVALID_DECLARATION` | `{}` | `reason` (`start_params`, `void_variable`, `reserved_variable_name`, `param_void_type`, `too_many_params`, `empty_function_body`, `missing_return`, `empty_if`, `empty_while`, `call_without_name`, `spawn_without_name`, `spawn_bad_worker`), `function`/`name` (субъект), `expected`/`actual` или `limit` (где применимо) | `src/sema.rs` (все места `self.error`, `error_code`, `sema_error`) |
| `E_SEMA_INVALID_ARGUMENT` | `operation`, `argument`, `expected` (± `value`) | — (проверить наличие `expected` у всех мест `check_alloc`/строковых операций) | `src/sema.rs` |
| `E_CODEGEN` | `{}` | `reason` (`scratch_exhausted`, `no_slot`, `string_literal_required`, `unsupported_operation`, `unknown_float_op`, `unknown_vector_op`, `unknown_aes_op`, `spawn_requires_function_name`, `alloc_requires_constants`, `alloc_invalid_constants`, `call_requires_function_name`, `function_not_found`, `too_many_int_args`, `too_many_vec_args`), `operation`/`name` (при наличии) | `src/codegen.rs` (все 16 мест вызова `codegen_error`) |
| `E_TOOL_NOT_FOUND` | `tool` | `env` (`SANDY_NASM`/`SANDY_LD`) | `src/main.rs` |
| `E_TOOL_FAILED` | `tool`, `exit_code` (опц.) | `env`, `reason` (`nonzero_exit`/`spawn_failed`) | `src/main.rs` |

- `did_you_mean` — детерминированная эвристика: расстояние Левенштейна
  (символы UTF-8, не байты) ≤ 2, кандидаты отсортированы, берётся
  единственный ближайший; при равенстве минимума или отсутствии кандидата
  ключ не добавляется. `message` не используется.
- Значения `details` остаются строками; числовые/булевы — десятичные/`true`/
  `false` (как в v2). `recommendation_for` расширяется текстом под новые
  ключи (детерминированно, без чтения `message`), прежние строки для пустых
  `details` не обязаны сохраняться дословно, но остаются непустыми; тесты
  `recommendations_use_details_not_message` обновляются явно.

### 3. Устранение каскадных диагностик

- **Sema, ложное завершение потока:** `Stmt::Expr(e) => expr_ty(e) ==
  Ty::Never` заменяется структурной проверкой реально расходящихся форм
  (`sys.exit` и других операций с `Never`-сигнатурой; список — из
  `BUILTIN_OPS`), а ошибки типизации (неизвестная операция/функция/имя,
  неверные аргументы) больше не возвращают `Ty::Never` как признак
  завершения потока: результат ошибочного выражения помечается внутренним
  маркером ошибки (например, `FnCtx`/приватный `ValueTy::Error`), который
  подавляет вторичные проверки совместимости, но не делает оператор
  расходящимся. `Ty::Never` остаётся только у настоящих расходящихся
  конструкций.
- **Sema, недопустимые объявления:** при `void`/`Never`-типе переменной или
  параметра, зарезервированном имени и т.п. диагностика с `reason`
  выдаётся, но сущность не объявляется/не сравнивается по типу, чтобы не
  порождать вторичный `E_SEMA_TYPE_MISMATCH`; инициализатор при этом всё
  равно проверяется на собственные независимые ошибки.
- **Parser, восстановление:** после ошибки в форме верхнего уровня
  пропуск идёт до конца **этой** формы с учётом её баланса скобок (глубина
  фиксируется на входе в форму), а не до первого `)` с балансом 0; на одну
  ошибочную форму верхнего уровня — ровно одна синтаксическая диагностика,
  следующие формы разбираются и проверяются как обычно. Вложенные ошибки
  внутри уже сломанной формы не перечисляются до исправления первой
  (стандартное ограничение восстановления, фиксируется в `SPEC.md` §9.1).
- **Не скрывать реальные ошибки:** сохраняются несколько независимых ошибок
  в разных операторах/формах, несколько неизвестных имён, `_start` +
  отдельная ошибка типа, `(sys.exit 1.5) (ret)` (ошибка аргумента и
  действительно недостижимый `ret` — две независимые причины). Набор
  «до/после» из Исходного состояния закрепляется тестами.

### 4. Единый источник истины и версии

- Новый модуль `src/suggestions.rs` (`pub mod suggestions;` в `src/lib.rs`):
  `SuggestionKind` (`ALL`, `as_str`), `Suggestion` (`kind`, `description`,
  `safe`, `certainty`, `example`), `suggestions_for(code, details) ->
  Vec<Suggestion>`, таблицы конверсий и кандидатов `did_you_mean` — из
  `sema::BUILTIN_OPS`/`ast::Ty`, без дублирования списков операций/типов.
  `src/diagnostic.rs::render_diagnostic` добавляет `suggestions` в конец,
  `render_report` печатает `"schema_version":3`; `render_diagnostics`
  (используется отчётом и `--context`) сохраняет сигнатуру.
- `src/spec.rs`: `REPORT_SCHEMA_VERSION = 3` (меняет значение в манифесте и в
  `capabilities.report_schema_version`); `spec_version` остаётся 3, новых
  ключей/разделов манифеста нет. Ожидаемый A/B-дифф `--dump-spec` со старым
  бинарником — только два вхождения `"report_schema_version":2` → `:3`;
  новый размер/sha256 фиксируются в `docs/results.md`. Машинный каталог
  видов `suggestions` в манифест не добавляется (это изменило бы схему 3);
  перечень `SuggestionKind` документируется в `SPEC.md` §9.1 и будет
  экспортирован в `docs/ai/*` этапом 53.
- `--context` (схема 1) не поднимает свою версию: его массив `diagnostics`
  по определению содержит объекты диагностики текущей схемы отчёта
  (`SPEC.md` §10.2), добавление `suggestions` аддитивно и не меняет
  заголовок/поля `context`; это явно фиксируется в `SPEC.md` §10.2.
- Внешних зависимостей не добавлять; `codegen`/`vectorize`/`inline`/`interp`
  и грамматика не меняются (правки sema/parser касаются только ошибочных
  программ; валидные программы дают прежний `.asm`).

### 5. Тесты (`tests/e2e_stage49.rs`, 7–8 тестов + обновления старых)

- `report_schema_v3_shape_and_determinism`: успешный отчёт — точная строка
  `{"schema_version":3,"status":"ok",...}`; у ошибки порядок полей
  диагностики заканчивается `"recommendation":...,"suggestions":[...]`;
  `--check`, `--llm`, полная сборка, `--llm --check` и CLI-ошибка дают
  `schema_version: 3`; два прогона побайтово равны; stderr пуст; JSON
  escaping прежний; `--context` с ошибкой содержит `suggestions` в
  `diagnostics`; `--dump-spec` начинается с `spec_version: 3,
  report_schema_version: 3` и `capabilities.report_schema_version` = 3.
- `suggestions_schema_for_all_23_codes`: для каждого из 23 кодов (через
  библиотечные `Diagnostic`/`render_report` с каноническими `details`)
  `suggestions` непуст, 1–3 элемента, поля в порядке `kind`, `description`,
  `safe`, `certainty`, `example`, `kind` ∈ `SuggestionKind::ALL`, `description`
  непуст и ≤ 300 байт, `example` — `null` или строка ≤ 120 байт с реальными
  именами; плюс живые пробы бинарника для достижимых кодов.
- `details_completeness_live`: по одному входу на код (CLI: неизвестная
  опция, нет входа, конфликт `--check -S`, `--token-budget` без `--context`;
  IO: отсутствующий файл; LEX: `@`, плохое число, `\q`, незакрытая строка;
  PARSE: лишний токен, неизвестный тип, вложенность 257; SEMA: все 9
  кодов, включая `did_you_mean`, `first_line/first_column`,
  `after_line/after_column`, причины `_inline`/`_declaration`; TOOL: пустой
  `PATH` и `fake-nasm exit 3`) — проверяются новые ключи `details` и
  значения из таблицы §2.
- `suggestions_semantics_and_determinism`: два разных `message` при одних
  `details` дают одинаковый `suggestions`/`description`; `safe: true` только
  у разрешённых `fix_inline_function`-причин, остальные `false`; `certainty`
  из `{"certain","speculative"}` по таблице; `fix_type_mismatch` для
  `f64`→`i64` даёт пример с `f64.to_i64`, для пары без конверсии — `null`;
  `use_known_operation` для `i64.ad` — `did_you_mean: "i64.add"` и пример;
  ничья кандидатов/отсутствие — примера и ключа нет; `declare_name` для
  отсутствующего `_start` даёт компилируемый пример (`--llm --check` код 0).
- `cascades_are_eliminated`: входы из Исходного состояния: неизвестная
  операция/функция как оператор → ровно 1 диагностика (без
  `E_SEMA_INVALID_CONTROL_FLOW`); `void`-переменная → 1
  (`E_SEMA_INVALID_DECLARATION` с `reason: void_variable`); битый `inline fn`
  в теле → 1 `E_PARSE_UNEXPECTED_TOKEN` на форму; неизвестный тип в
  сигнатуре → 1; две независимые ошибки в разных операторах → 2; две битые
  формы верхнего уровня → по 1 на форму; `(sys.exit 1.5) (ret)` — 2
  (сохранено осознанно).
- `schema_v3_backward_compat_and_registry`: старые поля диагностики и
  верхнего уровня не переименованы/не переставлены; `--dump-spec`:
  12 + 7 ключей в прежнем порядке, `spec_version` 3, `report_schema_version`
  3, `operations` 171, `diagnostic_catalog` 23, `diagnostic_codes` 23,
  детерминизм, файлов не создаёт; `--dump-capabilities` совпадает с
  манифестом.
- `stage49_docs_and_registry_closed`: статус `stage-49.md` «завершён»,
  чекбоксы `ROADMAP-AI.md` отмечены, строка в `docs/plans/README.md`,
  раздел этапа 49 в `docs/results.md`, §5.1/§10 `audit-stage-46.md`.
- Обновления существующих тестов (явно, без ослабления):
  - перечисленные в Исходном состоянии тесты `e2e_stage35`, `e2e_stage43_diag`,
    `e2e_stage44`, `e2e_stage45`, `e2e_stage46`, `e2e_stage47`, `e2e_stage48`:
    ожидания `schema_version`/`report_schema_version` 2 → 3, в порядке полей
    диагностики добавляется хвост `suggestions`; остальные проверки (коды,
    `kind`, `details`, `span`, `recommendation`, `optimizations`, тексты
    ожиданий, sha/размеры манифеста в stage-47/48 — по новому значению)
    сохраняются;
  - тест `e2e_stage44::recommendations_use_details_not_message` дополняется
    проверкой `suggestions_for` (message не влияет);
  - после изменения числа тестов/строк — `scripts/status.py --write`, счётчики
    `README.md`/`docs/ci.md`/`docs/plans/README.md`.

### 6. Документация и закрытие

- `SPEC.md`: §9 (заголовок и §9.1 «JSON-отчёт сборки, схема 3»): верхний
  уровень, диагностика с `suggestions` (порядок полей, 21 вид `kind`,
  правила `safe`/`certainty`/`example`, `suggestions` — рекомендации без
  изменения исходника и без `--fix`), `details` таблицы §9.2 с новыми
  ключами; политика каскадов (одна синтаксическая диагностика на форму,
  независимые ошибки сохраняются); §10.1 — `report_schema_version` 3,
  `spec_version` 3; §10.2 — `diagnostics` контекста — объекты схемы отчёта 3;
  примеры JSON приведены к v3.
- `STATUS.md`: возможности (структурированные `suggestions`, полные
  `details` 23 кодов, устранённые каскады), ограничения (правки только
  рекомендательные, `--fix` нет, `suggestions` не гарантируют корректность,
  каталог видов — только в SPEC до этапа 53), приоритеты (следующий — 50),
  `facts` через `--write` (`report_schema_version: 3`).
- `README.md` (пример отчёта v3, абзац этапа 49, модуль
  `src/suggestions.rs`, счётчики), `AGENTS.md` (схема 3, работа с
  `suggestions`/`details`, каскады), `docs/ci.md` (числа/этапы),
  `docs/results.md` (сухой раздел этапа 49), `docs/audit-stage-46.md`
  §5.1/§10 (`A46-05` закрыт; `A46-10` — частично: контракт v3 валидируется
  тестами, JSON Schema-файлы — этап 53), `ROADMAP-AI.md` (этап 49 закрыт,
  следующий — 50), `docs/plans/README.md`, `docs/plans/stage-49.md` (итог).

## Границы

- Не менять `spec_version` (3), состав/порядок ключей `--dump-spec` и
  `diagnostic_catalog`; единственное изменение манифеста —
  значение `report_schema_version` 2 → 3 (в корне и в `capabilities`).
- Не менять кодоген, автовекторизацию, ABI, компоновку, `interp`, грамматику
  языка и схему 1 (`--context`/`--dump-capabilities`, кроме вложенных
  диагностик v3); не добавлять предупреждения (`severity` — только `error`).
- Не изменять исходники пользователя молча, не добавлять `--fix` и не
  применять `safe`-правки автоматически; не выдумывать операции/типы в
  `example`; `suggestions` не читают `message`/`span`.
- Не добавлять внешние крейты, `--verify`/`--explain` (50/51), MCP (52),
  `docs/ai/*` и JSON Schema-файлы (53); не ослаблять существующие тесты —
  обновления ожиданий версии явные и с сохранением остальных проверок.

## Риски и решения

- **Дрейф `suggestions` и `details`** — единый источник: `suggestions_for`
  строится из `code` + `details`, таблицы операций/типов берутся из
  `BUILTIN_OPS`/`Ty`; тест проходит по всем 23 кодам и сверяет реальные
  имена; `details` покрыты таблицей §2 и живыми пробами.
- **Сокрытие реальных ошибок при подавлении каскадов** — правки сужают
  только вторичные эффекты (ошибочный тип не считается завершением потока;
  недопустимое объявление не участвует в сравнении типов; одна синтаксическая
  диагностика на сломанную форму); тесты фиксируют сохранение независимых
  ошибок, включая `(sys.exit 1.5) (ret)`.
- **Недетерминизм эвристик** — `did_you_mean` только при единственном
  ближайшем кандидате (расстояние ≤ 2, детерминированный порядок, ничья →
  без ключа); `suggestions` сортируются фиксированно; два прогона равны.
- **Обратная совместимость** — старые поля и их порядок не тронуты,
  `suggestions` добавлен в конец; версия схемы отчёта поднята 2 → 3; тесты
  старых этапов обновлены явно, без удаления проверок; `--dump-spec` A/B-дифф
  проверяется побайтово (только два вхождения версии).
- **Замедление компиляции** — генерация `suggestions`/`details` выполняется
  только при формировании диагностики (ошибочный путь), не при успешной
  компиляции; `did_you_mean` — короткий перебор таблиц (171 операция/локальные
  имена) только при ошибке.
- **Массовые правки sema/parser** — поведение для валидных программ не
  меняется: 27 `.asm` совпадают с `96772997…`, существующие тесты зелёные;
  каждое место правки покрыто пробой «до/после».

## Критерии приёмки

- `sandyc --llm --check` / `--llm` печатают отчёт схемы 3 с полем
  `suggestions` у каждой диагностики; все 23 кода имеют непустые осмысленные
  `details` и хотя бы одно структурированное предложение (`kind`,
  `description`, `safe`, `certainty`, `example`), вычисляемое без разбора
  `message`.
- Каскадные диагностики из одной первопричины устранены для подтверждённых
  случаев (неизвестная операция/функция, `void`-переменная, ошибки парсера в
  форме) при сохранении независимых ошибок; поведение «до/после» закреплено
  тестами.
- `--dump-spec`: `spec_version` 3, `report_schema_version` 3,
  `capabilities.report_schema_version` 3, структура/порядок/каталоги не
  изменены; A/B-дифф со старым бинарником — только два вхождения версии;
  новый размер/sha256 зафиксированы в `docs/results.md`.
- Новый `tests/e2e_stage49.rs` (7–8 тестов) и обновлённые старые тесты
  проходят; существующие проверки не ослаблены; исходник и артефакты
  компилятор не изменяет; новых CLI-флагов нет.
- `cargo fmt --check`, `cargo build --release`, `env -u DISPLAY cargo test`
  (все зелёные, счётчики синхронизированы), `env -u DISPLAY ./scripts/ci.sh`
  — `CI OK` (40/40 сборок, ELF/ISA 0, детерминизм, `sldiff` L1–L6,
  `status.py --check`), sha256 27 `.asm` = `96772997…`.
- Документация (`SPEC.md` §9/§9.1/§9.2/§10.1/§10.2, `STATUS.md`, `README.md`,
  `AGENTS.md`, `docs/ci.md`, `docs/results.md`, `docs/audit-stage-46.md`
  §5.1/§10, `ROADMAP-AI.md`, `docs/plans/README.md`, `stage-49.md`)
  обновлена; этап закоммичен и запушен, GitHub Actions — success.

## Результат этапа

- Схема отчёта **3** (`report_schema_version: 3`, `REPORT_SCHEMA_VERSION`
  в `src/spec.rs`): в диагностику в конец добавлен `suggestions` (1–3 элемента,
  поля `kind`, `description`, `safe`, `certainty`, `example`), верхний уровень
  и старые поля/порядок не менялись. Новый `src/suggestions.rs` (21 вид
  `SuggestionKind`, `suggestions_for(code, details)`, `nearest`/
  `nearest_operation`/`conversion_op` из `BUILTIN_OPS`/`Ty`), рендер в
  `src/diagnostic.rs`; описание (`description`) и пример (`example`) не читают
  `message`/`span`, исходник не изменяется, флага `--fix` нет.
- Полные `details` для всех 23 кодов: `reason`-теги CLI/SEMA/CODEGEN/TOOL,
  `option`/`argument`/`value`, `flag`/`conflicts_with`, `operation`/`path`,
  `prefix` (строка), `expected`/`found_kind`/`found` (парсер), `did_you_mean`
  (типы, имена, операции; Левенштейн ≤ 2, единственный ближайший),
  `first_line`/`first_column`, `after_line`/`after_column`, `function`/
  `name`/`limit`/`expected`/`actual`, `env`; значения — строки.
- Каскады устранены: `Stmt::Expr` считает расхождением только `sys.exit` (а не
  любой `Ty::Never` от ошибки типизации); `void`/зарезервированные
  объявления не порождают вторичных несовпадений типов; парсер после ошибки
  пропускает остаток формы по балансу скобок (одна диагностика на форму).
  Независимые ошибки сохранены, `(sys.exit 1.5) (ret)` по-прежнему даёт 2
  диагностики.
- `--dump-spec`: `spec_version` 3, `report_schema_version` 3 в корне и в
  `capabilities`, структура/порядок 12 + 7 ключей и каталоги (171/23/23) не
  менялись; 37 145 Б, sha256
  `f1a68f04dd5f00ddb4459ad72e723b7416b8bf0b3108bc303ae706d57aa9d06f`
  (A/B со старым бинарником `0c387ee`: ровно две побайтовые замены `2`→`3` в
  `report_schema_version`, размер тот же). `--context` остаётся схемой 1, его
  `diagnostics` — объекты схемы 3.
- `tests/e2e_stage49.rs` (7 тестов: форма v3 и детерминизм, все 23 кода и
  21 вид `kind`, полнота `details` живыми пробами, семантика/детерминизм
  `suggestions`, каскады, обратная совместимость/отсутствие `--fix`,
  закрытие этапа) + явные обновления `e2e_stage35/43_diag/44/45/46/47/48`
  под схему 3 без ослабления проверок. Всего **394 теста, 61 suite**
  (386 интеграционных + 8 unit, 55 файлов тестов), `STATUS.md` facts
  перегенерированы (`report_schema_version: 3`, `test_files` 55,
  `src_files` 20, `src_loc` 20 012).
- Проверки: `cargo fmt --check`, `cargo build --release`,
  `env -u DISPLAY cargo test` — 394 passed, 0 failed, 61 suite;
  `env -u DISPLAY ./scripts/ci.sh` — `CI OK` (40/40 сборок, ELF/ISA 0,
  детерминизм, `sldiff` L1–L6 `ok=4 fail=0`, `status.py --check`); sha256
  27 `.asm` — `96772997…` (кодоген, ABI, автовекторизация не менялись).
- Документы: `SPEC.md` (§9, §9.1, §9.2, §9.3, §10, §10.1, §10.2), `STATUS.md`,
  `README.md`, `AGENTS.md`, `docs/ci.md`, `docs/results.md`,
  `docs/audit-stage-46.md` (§5.1/§10: `A46-05` закрыт; `A46-10` — частично),
  `ROADMAP-AI.md` (этап 49 закрыт, следующий — 50), `docs/plans/README.md`,
  `docs/plans/stage-49.md`.
