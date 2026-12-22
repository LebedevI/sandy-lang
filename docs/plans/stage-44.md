# Этап 44. Стабилизация интерфейса для LLM

Статус: **завершён 22.12.2026**. Части 1–4 реализованы: диагностика и
JSON-рендер схемы 2 (`kind`/`severity`/`details`/`recommendation`), режим
`--llm` и справка в stdout с кодом 0, манифест `--dump-spec` версии 2 с
каталогами, `tests/e2e_stage44.rs` (6 тестов) и обновлённые ожидания v2 в
`e2e_stage35`/`e2e_stage43_diag`. Итог: 363 теста, 56 suites, `scripts/ci.sh`
— `CI OK`, `.asm` 27 исходников побайтово совпал с `726a2c7`.
Основание: [`ROADMAP.md`](ROADMAP.md), этап 44; [`PLANS.txt`](PLANS.txt) §7;
предыдущие этапы 34–35 и [`stage-43.md`](stage-43.md). План не меняет
кодогенератор, автовекторизацию и ABI.

## Цель

Зафиксировать машинный интерфейс SandyLang для LLM: один предсказуемый
JSON-отчёт компиляции с версионированной схемой, полными диагностическими
полями (тип, severity, позиция, контекст, рекомендация), явным режимом
`--llm` и полным машинным манифестом возможностей и ограничений Sandy Bridge.
LLM должен по одному машинному выводу понимать, что произошло, где ошибка и
что исправить, не разбирая русский текст сообщения.

## Исходное состояние (проверено 21.12.2026, HEAD `c921784`)

* Дерево чистое; `cargo test` — **354 passed**, 0 failed, 55 suites;
  `scripts/ci.sh` — `CI OK`; стенд `bench/vs_c/check.py` — все 7 бенчмарков в
  допуске; GitHub Actions run 50867188713 — success.
* `--llm` **отсутствует**: `sandyc --llm <файл>` завершается кодом 2 с
  сообщением `неизвестная опция --llm`. `--explain-vectorization` также
  отсутствует (код 2). Упоминания в `PLANS.txt` §7 и `ROADMAP.md` — это
  требование, а не существующая возможность.
* `--diagnostics=json` работает (этап 35, расширен этапами 43): один
  JSON-объект в stdout плюс `\n`, stderr пуст, коды 0/1/2; `--check` выходит
  после sema, обычная сборка проходит `inline → vectorize → codegen → nasm →
  ld`; `-v` в JSON-режиме подавляется.
* Отчёт имеет `schema_version: 1` и поля в порядке `schema_version`, `status`,
  `file`, `artifact`, `diagnostics`, `optimizations`. Диагностика:
  `{"code","severity","stage","message","span","details"}`; `severity` всегда
  строка `"error"`; `span` — `null` или `{"line","column"}`; `details` —
  `BTreeMap` строк.
* `optimizations`: поля заметки `function`, `span`, `loop_span`, `pass`,
  `status`, `reason`, `category`; `status` — `applied`/`rejected`; 12
  стабильных `reason` и 4 категории (`applied`, `unsafe`, `unsupported`,
  `not_implemented`); точный `span` операции и `span` цикла `loop_span`; при
  `--check`, `--no-vec`, `--bounds-check` массив пуст. Побайтовая
  детерминированность и порядок заметок проверяются `tests/e2e_stage35.rs`,
  `tests/e2e_stage43_diag.rs`.
* `--dump-spec` печатает `spec_version: 1` и поля `language`,
  `compiler_version`, `target`, `types` (11), `operations` (171, сортированы и
  уникальны), `diagnostic_codes` (23), `optimization_categories` (4),
  `optimization_reasons` (12). Манифест детерминирован, ничего не создаёт,
  несовместимые флаги дают `E_CLI_CONFLICT` и код 2.
* `--help`/`-h` печатает текст в **stderr** и завершается кодом **2**; с
  `--diagnostics=json -h` stdout пуст (0 байт), то есть режим помощи нарушает
  контракт «JSON-режим — один объект в stdout».

## Подтверждённые пробелы (факты, не гипотезы)

1. **Нет режима `--llm`.** Его нужно определить как стабильный машинный
   режим; псевдоним только `--diagnostics=json` без явных правил конфликтов и
   JSON-ошибок CLI недостаточен.
2. **Нет типа ошибки и рекомендации.** В JSON есть `code` и `stage`, но нет
   стабильного `kind` (семантический тип: `type_mismatch`, `unknown_name`,
   `unsupported_instruction`, …) и нет `recommendation`. Поле `severity` есть,
   но всегда захардкожено как `"error"` и не описано как перечисление.
3. **`details` почти всегда пуст.** Структурированные данные есть только в
   одном месте (`src/sema.rs`, несовпадение типа аргумента builtin:
   `operation`, `argument`, `expected`, `actual`). Проверено на живом
   компиляторе: несовпадение типа в пользовательском вызове, неверная
   арность, неизвестное имя, запрещённая инструкция, лексическая и
   синтаксическая ошибки дают `"details":{}`. Рекомендации (`hint` в
   `hint_unsupported` и текст сообщений) не машиночитаемы.
4. **`--dump-spec` неполон для LLM.** `diagnostic_codes` и
   `optimization_reasons` — только массивы строк: нет `kind`/`severity`/
   `stage`/рекомендации по коду, нет связи `reason → category` (её приходится
   восстанавливать по префиксам или вручную из SPEC), нет поля с версией
   схемы отчёта. Каталоги не проверяются как единый источник с
   `DiagnosticCode::ALL`/`OptimizationReason::ALL`.
5. **Поведение справки и CLI-ошибок не согласовано с машинным режимом.**
   `-h` идёт в stderr с кодом 2; JSON-ошибка CLI сейчас включается только при
   точном наличии аргумента `--diagnostics=json` в командной строке — новый
   `--llm` должен учитываться до разбора остальных опций.
6. **Существующие тесты фиксируют v1.** `tests/e2e_stage35.rs` проверяет
   точную строку успешного `--check` и `spec_version = 1`;
   `tests/e2e_stage43_diag.rs` проверяет `schema_version: 1`,
   `spec_version: 1` и порядок полей заметки. Переход на v2 обязан обновить
   эти ожидания осознанно, не удаляя проверки инвариантов.

## Решения по scope

1. **`--llm`** — новый флаг машинного режима: выбирает JSON-отчёт
   (`--diagnostics=json`) для компиляции, не меняя этапы пайплайна.
   `sandyc --llm prog.sl` выполняет полную сборку и возвращает `artifact`,
   `sandyc --llm --check prog.sl` — только фронтенд без артефактов и без
   оптимизаций. `--llm` с `--diagnostics=text` — `E_CLI_CONFLICT` (код 2);
   `--llm` с `--diagnostics=json` допустим (идемпотентен); `--llm` с
   `--dump-spec` — `E_CLI_CONFLICT`; `-h`/`--help` имеет приоритет и печатает
   текст справки в stdout с кодом 0 (не JSON) в любом режиме. В JSON/`--llm`
   режиме ошибки CLI (неизвестная опция, отсутствующий вход, конфликт) тоже
   печатают один JSON-объект в stdout и код 2, stderr пуст.
2. **Версия схемы отчёта — 2.** `schema_version` становится `2`; это
   осознанное несовместимое расширение контракта, а не тихое изменение v1.
   Верхние поля и их порядок: `schema_version`, `status`, `file`, `artifact`,
   `diagnostics`, `optimizations`. Поля заметки `optimizations` не меняются
   (`function`, `span`, `loop_span`, `pass`, `status`, `reason`, `category`).
3. **Диагностика v2** получает поля в фиксированном порядке:
   `code`, `kind`, `severity`, `stage`, `message`, `span`, `details`,
   `recommendation`.
   * `kind` — стабильный семантический тип из закрытого перечисления
     `DiagnosticKind`; отображение каждый `DiagnosticCode` → ровно один
     `kind` (таблица в SPEC §9; см. ниже).
   * `severity` — `"error"` для всех 23 существующих кодов; вводится
     перечисление `Severity` с единственным пока значением `Error`, чтобы
     контракт был явным. Warnings и новые коды в этап не входят.
   * `details` остаётся объектом машинного контекста (имя `details`
     сохраняется для совместимости с этапом 35); его ключи расширяются там,
     где анализатор уже располагает данными, без разбора `message`.
   * `recommendation` — непустая детерминированная строка для каждого
     `DiagnosticCode`, вычисляемая из кода и структурированных `details`
     (функция `recommendation_for(code, &details)`), а не из текста
     сообщения. Для кодов без дополнительных данных это стабильная общая
     рекомендация; для `E_SEMA_TYPE_MISMATCH` — конкретные `operation`/
     `function`, `argument`, `expected`, `actual`.
4. **Манифест `--dump-spec` — версия 2.** `spec_version: 2`; добавляется
   `report_schema_version: 2`, сохраняются существующие поля и добавляются:
   * `diagnostic_catalog` — массив объектов в порядке `DiagnosticCode::ALL`:
     `{"code","kind","severity","stage","recommendation"}` (23 элемента;
     recommendation — базовая строка для пустых `details`, совпадающая с
     `recommendation_for(code, {})`);
   * `optimization_catalog` — массив объектов в порядке
     `OptimizationReason::ALL`: `{"reason","category"}` (12 элементов).
   Существующие `diagnostic_codes`/`optimization_categories`/
   `optimization_reasons` остаются массивами строк для обратной
   читаемости и проверяются на согласованность с каталогами. Порядок полей
   манифеста фиксирован: `spec_version`, `report_schema_version`, `language`,
   `compiler_version`, `target`, `types`, `operations`, `diagnostic_codes`,
   `diagnostic_catalog`, `optimization_categories`, `optimization_reasons`,
   `optimization_catalog`. Манифест по-прежнему ничего не создаёт, детерминирован
   и несовместим с входным файлом, `-o`, `-S`, `--check`, флагами оптимизаций
   и `--llm`.
5. **`--explain-vectorization` не добавляется.** Существующие
   `optimizations` (категория, точный `span`, `loop_span`, причина) и
   `optimization_catalog` уже дают LLM машинное объяснение; отдельный
   человекочитаемый режим отложен до этапа 45/отдельного решения, чтобы не
   плодить второй формат. MCP-сервер, предупреждения (warning) и формальная
   грамматика в JSON в этап не входят.
6. **Новых crate нет.** Собственный JSON-рендер сохраняется; `[dependencies]`
   остаётся пустым.

### Отображение `code → kind` (проект контракта)

| `DiagnosticCode` | `kind` |
|---|---|
| `E_CLI_USAGE` | `cli_usage` |
| `E_CLI_CONFLICT` | `cli_conflict` |
| `E_IO` | `io` |
| `E_LEX_INVALID_CHAR`, `E_LEX_INVALID_NUMBER`, `E_LEX_UNTERMINATED_STRING`, `E_LEX_INVALID_ESCAPE` | `lexical` |
| `E_PARSE_UNKNOWN_TYPE` | `unknown_type` |
| `E_PARSE_UNEXPECTED_TOKEN`, `E_PARSE_INVALID_FORM` | `syntax` |
| `E_SEMA_UNKNOWN_NAME` | `unknown_name` |
| `E_SEMA_DUPLICATE_NAME` | `duplicate_name` |
| `E_SEMA_TYPE_MISMATCH` | `type_mismatch` |
| `E_SEMA_ARITY_MISMATCH` | `arity_mismatch` |
| `E_SEMA_UNKNOWN_OPERATION` | `unknown_operation` |
| `E_SEMA_UNSUPPORTED_INSTRUCTION` | `unsupported_instruction` |
| `E_SEMA_INVALID_CONTROL_FLOW` | `invalid_control_flow` |
| `E_SEMA_INVALID_INLINE` | `invalid_inline` |
| `E_SEMA_INVALID_DECLARATION` | `invalid_declaration` |
| `E_SEMA_INVALID_ARGUMENT` | `invalid_argument` |
| `E_CODEGEN` | `codegen` |
| `E_TOOL_NOT_FOUND` | `tool_not_found` |
| `E_TOOL_FAILED` | `tool_failed` |

### Минимальный структурированный контекст `details`

Заполняется в точке возникновения диагностики; ключи сортируются `BTreeMap`.

* `E_SEMA_TYPE_MISMATCH`:
  * builtin — `operation`, `argument` (1-based), `expected`, `actual`
    (сохранить существующие ключи этапа 35);
  * пользовательский вызов — `function`, `parameter`, `argument`, `expected`,
    `actual`;
  * `let`/`set`/`ret`/условие — `expected`, `actual` и, где применимо,
    `name`/`function`/`context` (`let`, `set`, `ret`, `if_condition`,
    `while_condition`).
* `E_SEMA_ARITY_MISMATCH`: builtin — `operation`, `expected`, `actual`;
  пользовательский вызов — `function`, `expected`, `actual`;
  `thread.spawn` — `operation`, `expected`, `actual`.
* `E_SEMA_UNKNOWN_NAME`: `name`, `namespace` (`variable`/`function`).
* `E_SEMA_DUPLICATE_NAME`: `name`, `namespace`.
* `E_SEMA_UNKNOWN_OPERATION`: `operation`.
* `E_SEMA_UNSUPPORTED_INSTRUCTION`: `operation`, `feature`
  (`avx2`/`fma`/`bmi`/`avx512`/`unknown`); `hint_unsupported` возвращает
  структурированную пару `(feature, recommendation)`, а не только текст.
* `E_SEMA_INVALID_ARGUMENT`: `operation`, `argument` (1-based), где применимо
  `value`/`expected`.
* `E_PARSE_UNKNOWN_TYPE`: `type`.
* `E_LEX_INVALID_CHAR`: `character`.
* `E_TOOL_NOT_FOUND`: `tool` (`nasm`/`ld`); `E_TOOL_FAILED`: `tool` и
  `exit_code` при ненулевом коде инструмента.
* Остальные коды могут иметь `{}`, если структурированных данных нет;
  выдумывать или извлекать их из `message` запрещено.

## Часть 1. Модель диагностики и JSON-рендер v2

Файлы: `src/diagnostic.rs`, места создания ошибок в `src/sema.rs`,
`src/parser.rs`, `src/lexer.rs`, `src/main.rs`.

1. Добавить `DiagnosticKind` (19 значений из таблицы выше), `Severity::Error`
   и метод `Diagnostic::kind()`/`severity()`; `Diagnostic` остаётся общим
   типом для lexer/parser/sema/codegen/CLI/IO/tool.
2. Добавить `recommendation_for(code, details)` с детерминированной
   таблицей/шаблонами; `Diagnostic` получает `recommendation: String` либо
   вычисляет его при рендере из `code`/`details`. Запрещено читать
   `message` или парсить текст сообщения. Для каждого из 23 кодов обеспечить
   непустую рекомендацию; для `E_SEMA_TYPE_MISMATCH` она обязана включать
   конкретные значения из `details` (operation/function, argument, expected,
   actual).
3. Расширить `details` в местах создания ошибок согласно таблице выше; не
   менять `Diagnostic::new/source/with_detail` так, чтобы существующие
   вызовы компилировались без лишнего шума. Добавить unit-тесты на
   покрытие всех `DiagnosticCode` (kind, severity, непустая рекомендация) и
   на совпадение `recommendation_for(code, {})` с `--dump-spec`.
4. JSON-рендер: `render_report` печатает `schema_version: 2`; диагностика —
   `{"code":"...","kind":"...","severity":"error","stage":"...","message":"...","span":...,"details":{...},"recommendation":"..."}` в этом порядке;
   `details` и `diagnostics` сохраняют порядок (BTreeMap / порядок
   обнаружения), `optimizations` — прежний порядок и поля. JSON escaping
   сохраняется для всех строк, включая `recommendation` и значения
   `details`.
5. Проверить, что `status`, `artifact`, `file`, `optimizations` и текстовый
   режим не меняют поведение; в `--diagnostics=json` и `--llm` stderr пуст.

## Часть 2. CLI `--llm`, помощь и коды выхода

Файл: `src/main.rs`.

1. Добавить `llm` в `Options` и `parse_args`; `--llm` выбирает JSON-режим,
   учитывается в `requested_json` до разбора остальных аргументов, чтобы
   ошибки CLI (`E_CLI_USAGE`, `E_CLI_CONFLICT`) печатались как один
   JSON-объект с кодом 2.
2. Конфликты: `--llm` + `--diagnostics=text` → `E_CLI_CONFLICT`;
   `--llm` + `--dump-spec` → `E_CLI_CONFLICT`; `--llm` +
   `--diagnostics=json` допустим; `--llm` сочетается с `--check`, `-S`, `-o`,
   `--no-inline`, `--no-vec`, `--vec-reduce`, `--bounds-check`; `-v` в
   JSON-режиме по-прежнему подавляется.
3. `usage()`/`-h`/`--help`: печатать справку в stdout и завершаться кодом 0 в
   любом режиме (включая `--diagnostics=json`/`--llm`); JSON-объект при этом
   не печатается, это документированное исключение для справки. Убедиться,
   что справка обновлена: `--llm`, `--diagnostics=json`, `--dump-spec`,
   версии схем.
4. Сохранить коды 0/1/2 и текстовый вывод по умолчанию (кроме исправленной
   справки); проверить, что `--llm` без `--check` создаёт ELF и возвращает
   `artifact`, а `--llm --check` не создаёт артефактов.

## Часть 3. Манифест `--dump-spec`, версия 2

Файл: `src/spec.rs`.

1. `spec_version` → 2; добавить `report_schema_version: 2`.
2. Добавить `diagnostic_catalog` (23 объекта, порядок `DiagnosticCode::ALL`,
   поля `code`, `kind`, `severity`, `stage`, `recommendation` из общей
   таблицы диагностики) и `optimization_catalog` (12 объектов, порядок
   `OptimizationReason::ALL`, поля `reason`, `category`).
3. Сохранить существующие поля и их содержимое; порядок полей манифеста
   зафиксирован в §9/§10.1 SPEC. Убедиться, что `diagnostic_codes` и
   `diagnostic_catalog[].code` совпадают по составу и длине, а
   `optimization_reasons` и `optimization_catalog[].reason` — по составу и
   длине; `types` — 11, `operations` — 171 (сортировка/уникальность),
   `diagnostic_codes` — 23, `optimization_categories` — 4,
   `optimization_reasons` — 12.
4. Выход по-прежнему один JSON-объект в stdout плюс `\n`, stderr пуст,
   код 0, никаких файлов; `--dump-spec` с `--llm` и другие запрещённые
   комбинации — `E_CLI_CONFLICT`, код 2 (JSON при наличии `--llm`/
   `--diagnostics=json`).
5. Каталоги должны строиться из тех же перечислений/функций, что и
   диагностика (`DiagnosticCode::ALL`, `OptimizationReason::ALL`,
   `kind()`/`recommendation_for`), без дублирующих ручных списков.

## Часть 4. Тесты и обновление существующих проверок

Новый файл `tests/e2e_stage44.rs` (ориентир — 6 тестов; точное число
зафиксировать после прогона):

1. `llm_mode_is_json_contract`: `--llm --check` и `--llm` на валидной
   программе: один JSON в stdout, пустой stderr, коды 0; `artifact`
   `null`/путь; `--llm --diagnostics=json` совпадает с `--llm`;
   `--llm --diagnostics=text` и `--llm --dump-spec` — JSON `E_CLI_CONFLICT`
   и код 2; неизвестная опция/нет входа с `--llm` — JSON `E_CLI_USAGE` и код
   2; `-v` не ломает JSON.
2. `help_and_exit_codes`: `-h`/`--help` печатают справку в stdout, stderr
   пуст, код 0 (обычный режим, `--diagnostics=json`, `--llm`); текст
   справки содержит `--llm` и `--dump-spec`; коды 0/1/2 на обычных ошибках
   и конфликтах не изменились.
3. `diagnostic_schema_v2_fields`: для представителей lex/parse/sema/IO/tool
   проверить точный порядок полей и значения: `code`, `kind`, `severity`,
   `stage`, `message`, `span`, `details`, `recommendation`; `span` `null` у
   CLI/IO/tool и объект с line/column у исходника; `details` для builtin и
   пользовательского type mismatch, arity, unknown name, unsupported
   instruction, invalid argument; `recommendation` непустой для всех
   проверенных кодов.
4. `recommendations_use_details_not_message`: два разных `type_mismatch`
   (разные operation/expected/actual или function) дают разные рекомендации,
   содержащие структурированные значения; рекомендация для
   `E_SEMA_UNSUPPORTED_INSTRUCTION` содержит ограничение Sandy Bridge;
   `--dump-spec` рекомендация для пустых `details` совпадает с
   `recommendation_for(code,{})`; сообщения `message` не обязаны меняться.
5. `report_v2_optimizations_and_determinism`: успешная сборка v2
   (`schema_version:2`, поля `optimizations` с `category`/`span`/`loop_span`
   как в этапе 43); `--check`/`--no-vec`/`--bounds-check` — пустой массив;
   два запуска одного исходника дают побайтово одинаковый JSON; `-S`/ELF
   сохраняют `.asm` байтово от этапа 43; text-режим не изменился.
6. `dump_spec_v2_catalog`: `spec_version:2`,
   `report_schema_version:2`, `diagnostic_catalog` = 23 с корректными
   kind/severity/stage/непустой recommendation, `optimization_catalog` = 12
   с корректными парами reason→category, счётчики/сортировка/уникальность
   types/operations; два побитово одинаковых прогона, файлы не создаются,
   конфликты дают `E_CLI_CONFLICT` и код 2.

Обновить существующие ожидания схемы (не удаляя проверки):

* `tests/e2e_stage35.rs`: точная строка успешного `--check` —
  `schema_version: 2`; `spec_version = 2`, число `diagnostic_codes = 23`,
  `optimization_reasons = 12`, `optimization_categories = 4`; проверить
  наличие `diagnostic_catalog`/`optimization_catalog` и `report_schema_version`.
* `tests/e2e_stage43_diag.rs`: `schema_version: 2`, `spec_version: 2`,
  обновить ожидаемую форму JSON-заметки (добавились поля диагностики, но
  порядок/состав полей `optimizations` и точные span/loop_span/category
  сохраняются); тест `point5_no_new_vectorization_kinds` не ослаблять.
* Проверить, нет ли других точных v1-строк в `tests/`; все найденные
  обновить согласованно; `e2e_stage34`, `e2e_stage35` tool-failure,
  `e2e_stage43_semantics`, `sldiff`/модель не должны менять поведение.

## Документация

* `SPEC.md` §9.1: полная схема отчёта v2 — верхние поля, порядок, поля
  диагностики, `kind`/`severity`/`details`/`recommendation`, таблица
  `code → kind`, правила `span`/`null`, escaping, потоки/stdout/stderr и
  коды выхода; §9.2 дополнить колонкой `kind`/минимальный контекст;
  §9.3 — заметки `optimizations` без изменения полей; §10 — `--llm`,
  конфликты, поведение `-h`; §10.1 — манифест v2 с каталогами и порядком
  полей.
* `README.md`: примеры `sandyc --llm prog.sl --check`, `sandyc --llm prog.sl`
  рядом с `--diagnostics=json`; описание JSON v2 и ссылка на §9; обновить
  счётчики тестов после прогона.
* `docs/results.md`: раздел этапа 44 с фактическими числами, числом тестов,
  `scripts/ci.sh`/`check.py`, `schema_version=2`/`spec_version=2` и
  доказательством неизменности `.asm` (если кодоген не менялся).
* `docs/plans/stage-44.md`, `docs/plans/README.md`, `ROADMAP.md` — статус
  выполнения после реализации; этот план закоммичен отдельно до работы
  (`docs: план этапа 44 — стабилизация интерфейса для LLM`).

## Границы и что не входит

* Не менять AST, `vectorize`, `inline`, `codegen`, ABI, рантайм и
  бенчмарки; не добавлять новые преобразования или диагностические коды
  (23 существующих — достаточно; `ALL` и SPEC синхронизировать, если
  всё же появится крайняя необходимость).
* Не добавлять `--explain-vectorization`, MCP-сервер, формальную грамматику
  в JSON, warning/info-severity и внешние crate/JSON Schema-валидаторы.
* Не менять формат человекочитаемых сообщений и порядок диагностик без
  отдельной причины; `--diagnostics=text` остаётся совместимым (кроме
  исправленной справки); старые исторические документы (`docs/results.md`
  за этапы 35/43) не переписывать под v2.
* Не ослаблять существующие проверки: обновление v1→v2 — явное изменение
  контракта с тестами на оба режима и побайтовую детерминированность.

## Критерии приёмки

| Метрика | Ожидание |
|---|---|
| `--llm` | `--llm` и `--llm --check` дают один JSON-объект в stdout, пустой stderr, те же коды 0/1/2; конфликты и CLI-ошибки — JSON `E_CLI_CONFLICT`/`E_CLI_USAGE`, код 2 |
| Схема отчёта | `schema_version = 2`; точный порядок полей; `optimizations` сохраняет поля/порядок этапа 43 и пуст при `--check`/`--no-vec`/`--bounds-check` |
| Диагностика | 23 кода имеют `kind`, `severity="error"`, `stage`, `span`; структурированные `details` заполнены для типовых ошибок; `recommendation` непуст для каждого кода и использует `details`, а не `message` |
| Манифест | `spec_version = 2`, `report_schema_version = 2`; `types=11`, `operations=171` (сортированы), `diagnostic_catalog=23`, `optimization_catalog=12`, категории=4; каталоги согласованы с `ALL` |
| Совместимость | текстовая диагностика и коды возврата не изменились (кроме `-h`: stdout/0); старые тесты обновлены до v2 без удаления проверок; новых зависимостей нет |
| Проверки | `cargo fmt --check && cargo test` зелёные (прежние 354 + новые `e2e_stage44`); `env -u DISPLAY ./scripts/ci.sh` — `CI OK` (40/40, ELF/ISA 0, детерминизм, `sldiff` L1–L6); `bench/vs_c/check.py` — все 7 бенчмарков в допуске; `.asm` примеров/проектов/b1–b7 не изменился относительно этапа 43 |

## Итог реализации (22.12.2026)

**Код.** `src/diagnostic.rs` — `Severity`, `DiagnosticKind` (19), `kind()`,
`stage()`, `recommendation_for(code, details)`, рендер диагностики v2
(`code`, `kind`, `severity`, `stage`, `message`, `span`, `details`,
`recommendation`) и `schema_version: 2`; `Diagnostic::kind/severity/
recommendation`. `src/lexer.rs`, `src/parser.rs`, `src/sema.rs`, `src/main.rs`
— структурированные `details` в местах создания диагностик, `hint_unsupported`
возвращает `(feature, hint)`. `src/main.rs` — флаг `--llm`, приоритет
`-h`/`--help` (stdout, код 0), JSON-ошибки CLI при наличии `--llm`/
`--diagnostics=json`, обновлённая справка. `src/spec.rs` — манифест v2:
`spec_version: 2`, `report_schema_version: 2`, `diagnostic_catalog` (23),
`optimization_catalog` (12) в фиксированном порядке полей.

**Тесты.** Новый `tests/e2e_stage44.rs` — 6 тестов; 4 unit-теста в
`src/diagnostic.rs`; `tests/e2e_stage35.rs` и `tests/e2e_stage43_diag.rs`
переведены на v2 без удаления проверок. Итого **363 теста (358 интеграционных +
5 unit), 56 suites**, 0 failed.

**Приёмка** (`env -u DISPLAY ./scripts/ci.sh`, 22.12.2026): `cargo fmt
--check`, `cargo build --release`, `cargo test` — 363 passed; 40/40 сборок
`projects/`+`examples/` в default/`--bounds-check`; `check-elf.py` — 40
файлов/0 нарушений; детерминизм `fastgrep`/`mlp_engine` (`.asm`/ELF); `sldiff`
L1–L6 `seeds=4 ok=4 fail=0`; `CI OK`. `bench/vs_c/run_all.py` — 245.2 с,
выводы 42 бинарников совпали, `check.py` — 7/7 в допуске (инструкции 1.000×,
такты 1.001–1.019×). `.asm` 27 исходников (`examples/`, `projects/`,
b1–b7) побайтово совпал с `726a2c7`. GitHub Actions run 51065160532
(`b5f1c92`) — success за 1 мин 00 с.
