# Этап 52. MCP-сервер и интеграция с агентами

Статус: **завершён (E52-01…E52-04 закрыты 26.12.2026)**.
Основание: [`docs/plans/ROADMAP-AI.md`](ROADMAP-AI.md) (этап 52),
[`ARCH.md`](../../ARCH.md) §10 и §18, [`STATUS.md`](../../STATUS.md)
(техдолг «MCP-сервер — отложен»); опирается на этапы 47–51 (стабильные
CLI/JSON-контракты: `--dump-spec`, `--context`, `--llm --check`/сборка,
`--llm --verify`, `--llm --explain`).

## Цель

Дать автономному AI-агенту MCP-доступ к SandyLang как **отдельный опциональный
компонент**, не связанный с ядром компилятора: stdlib-скрипт
`mcp/sandy-mcp` (Python 3, только стандартная библиотека) поверх JSON-RPC 2.0
(stdio, по одному сообщению на строку) с шестью инструментами `dump_spec`,
`context`, `check`, `compile`, `verify`, `explain`. Каждый инструмент —
тонкая обёртка над стабильным CLI `sandyc` и возвращает его JSON **без
изменений** (`structuredContent` — разобранный объект, `content[0].text` — та же
строка), поэтому сценарий ARCH.md §18 через MCP и через CLI даёт одинаковый
результат. Политика исполнения этапа 50 сохраняется: нативный ELF в
`verify` запускается только если **сервер** запущен с `--allow-exec`;
произвольные флаги и пути вне корня workspace не принимаются.

Компилятор, `.asm`/ELF, схемы отчётов 1/3/4 и зависимости (`[dependencies]`
пуст) не меняются; в `src/spec.rs` меняются только два значения
(`capabilities.mcp: true`, строка MCP убирается из
`unsupported.ai_commands`), из-за чего меняются размер и sha256 `--dump-spec`.

## Исходное состояние (проверено 26.12.2026, HEAD `85db02e`)

* Дерево: отслеживаемые файлы чистые, неотслеживаемый `GG.md` (текст
  постороннего задания, не относится к этапу).
* Сборка/тесты: 539 тестов (484 интеграционных + 55 unit), 71 suite, 65
  тест-файлов; `src` — 46 файлов, 31 490 строк; `scripts/ci.sh` — `CI OK`
  (GitHub Actions run 51909030790).
* `--dump-spec` (схема 4): 38 099 Б, sha256
  `b235aa4b4fa15b106a5295cccc8a85434711cb8fcb456c8f7be0a065656049cc`;
  `spec_version` 4, `report_schema_version` 3; `operations` 176;
  `capabilities` — 19 полей: `context`/`verify`/`opt_report`/`explain`/
  `dump_capabilities` `true`, `mcp` и `docs_ai` `false`;
  `unsupported.ai_commands` = `["MCP-сервер (этап 52)", "docs/ai/* (этап 53)"]`.
* Компонента MCP нет: `mcp/` отсутствует, каталога `docs/ai/` нет, ни одного
  упоминания `mcp` в `src/` (кроме флага `capabilities.mcp`), `scripts/`,
  `.github/`. `python3` — только stdlib (используется `scripts/status.py`,
  `scripts/check-elf.py`, `scripts/opt_loop.py`); внешних Python-пакетов нет.
* Пинящие тесты текущего состояния (обновляются точечно, без ослабления):
  `tests/e2e_stage46.rs` (`A46-08`: `docs/ai` ещё не существует),
  `tests/e2e_stage47.rs`/`e2e_stage48.rs`/`e2e_stage50.rs`/`e2e_stage51.rs`
  (`capabilities.mcp == false`, `ai_commands` содержит `MCP-сервер (этап 52)`,
  `"mcp":false`, 19 полей `capabilities`; указатель следующего этапа в
  `ROADMAP-AI.md` — `**52**`), `e2e_stage55.rs`/`e2e_stage58.rs`
  (`SPEC_BYTES`/`SPEC_SHA256`), `e2e_stage45.rs` (счётчики README/STATUS и
  ссылки), `e2e_stage51.rs` (счётчики 539 в `docs/ci.md`/README и
  `docs/README.md` «этапы 46–51 завершены»).

## Подтверждённые пробелы (реестр)

| ID | Пробел | Где подтверждено |
|---|---|---|
| E52-01 | нет MCP-сервера и транспорта JSON-RPC 2.0 stdio; `capabilities.mcp: false`, `unsupported.ai_commands` содержит `MCP-сервер (этап 52)` | `src/spec.rs:775,793`; `mcp/` отсутствует |
| E52-02 | нет инструментов `dump_spec`/`context`/`check`/`compile`/`verify`/`explain` с явными входными/выходными контрактами поверх CLI | `src/main.rs` (CLI есть), MCP нет |
| E52-03 | нет MCP-политики безопасности: ограничение путей корнем, запрет произвольных флагов, таймаут/лимит вывода дочернего `sandyc`, политика исполнения только на уровне запуска сервера | `ARCH.md` §10, §12 |
| E52-04 | нет тестов протокола (mock-клиент, malformed-запросы, таймауты, утечки текста), сквозного сценария ARCH.md §18 через MCP и сравнения с CLI | `tests/` |
| E52-05 | нет документации интеграции агента (`docs/ai/agent-integration.md`, пример конфигурации MCP-клиента) и раздела SPEC | `docs/ai/` отсутствует; SPEC §10.7 отсутствует |

## Решения этапа

1. **Отдельный stdlib-скрипт, не Rust-бинарник.** `mcp/sandy-mcp` —
   исполняемый Python 3-скрипт (только stdlib: `json`, `os`, `pathlib`,
   `subprocess`, `sys`), без новых файлов в `src/` и без crate-зависимостей.
   Причина: «MCP — отдельный опциональный компонент, не связанный с ядром
   компилятора»; `cargo build`/`cargo test` его не собирают и не требуют,
   внешних зависимостей нет, а JSON-RPC/JSON-обработка в stdlib надёжнее и
   короче ручного JSON-парсера на Rust. Компилятор не знает о MCP.
2. **Транспорт — stdio, JSON-RPC 2.0, newline-delimited.** Один JSON-объект
   на строку в stdin/stdout, без встраиваемых переводов строк; stderr — только
   для ошибок запуска сервера (в нормальной работе пуст). Batches (JSON-массив)
   не поддерживаются (`-32600`), уведомления без `id` ответа не порождают.
3. **Только шесть инструментов из ROADMAP, порядок фиксирован**:
   `dump_spec`, `context`, `check`, `compile`, `verify`, `explain`.
   Возможности (`capabilities`) доступны в результате `dump_spec` (поле
   `capabilities`), отдельного инструмента `capabilities` нет. Каждый
   инструмент вызывает `sandyc` фиксированным массивом аргументов (никаких
   флагов из запроса) и возвращает JSON `sandyc` без изменений.
4. **Политика исполнения — на уровне запуска сервера.** `verify` передаёт
   `sandyc --allow-exec` только если сам сервер запущен с `--allow-exec`;
   параметра `allow_exec` у инструмента нет, поэтому агент не может
   саморазрешить исполнение ELF. Без флага отчёт `verify` имеет
   `policy.execute: false`, `status: "denied"` (как CLI этапа 50).
5. **Безопасность путей и ресурсов.** Все пути (`path`, `output`) —
   относительно `--root` (или абсолютные внутри корня); после `resolve`
   (симлинки раскрываются) путь обязан лежать внутри корня, иначе ошибка
   инструмента `path_outside_root`. Исходный файл обязан иметь расширение
   `.sl`. Лимиты: сообщение ≤ 1 048 576 Б (иначе `-32700`), вывод `sandyc` ≤
   8 388 608 Б (иначе `output_too_large`), таймаут дочернего процесса
   `--timeout-ms` (1..=600000, по умолчанию 60 000; иначе `timeout`),
   `stdin` ребёнка — `/dev/null`, окружение — только `PATH`, `HOME`,
   `SANDY_NASM`, `SANDY_LD`.
6. **Схемы и версии.** Новых JSON-схем нет: инструменты отдают существующие
   документы (`dump-spec` схема 4, `context`/`capabilities` схема 1, отчёт
   сборки схема 3, `verify`/`explain` схема 1). `spec_version` 4 и
   `report_schema_version` 3 не поднимаются; меняются только значения
   `capabilities.mcp: true` и `unsupported.ai_commands` =
   `["docs/ai/* (этап 53)"]`; новые размер/sha256 `--dump-spec`
   фиксируются в `docs/results.md` и `e2e_stage55`/`e2e_stage58`.
7. **Документация этапа** — `docs/ai/agent-integration.md` (создаётся в этом
   этапе по ROADMAP; полный каталог `docs/ai/*` — этап 53), раздел SPEC
   §10.7, обновления §10/§10.1/§10.3/§13.1/README/STATUS/`docs/ci.md`/
   `docs/results.md`. `capabilities.docs_ai` остаётся `false` до этапа 53;
   `e2e_stage46` проверяет, что `docs/ai/README.md` и `language-spec.json`
   ещё не созданы, а `docs/ai/agent-integration.md` уже есть.

## Объём и порядок работ

### E52-01. `mcp/sandy-mcp` — ядро протокола и инструменты — [x] закрыт 26.12.2026

* CLI сервера (stdout только у `--help`/`--version`):
  ```
  sandy-mcp [--sandyc PATH] [--root DIR] [--timeout-ms N] [--allow-exec]
  sandy-mcp -h | --help
  sandy-mcp --version
  ```
  `--sandyc`: по умолчанию env `SANDY_MCP_SANDYC` → env `SANDYC` → `sandyc`.
  `--root`: env `SANDY_MCP_ROOT` → текущий каталог; обязан существовать и быть
  каталогом (иначе stderr + код 2). `--timeout-ms`: `1..=600000`, по умолчанию
  60000. `--allow-exec`: передавать `--allow-exec` инструменту `verify`.
  `--version` печатает `sandy-mcp <версия пакета>`. Неизвестная опция/значение
  — сообщение в stderr, код 2.
* Константы: `PROTOCOL_VERSIONS = ("2025-06-18", "2025-03-26", "2024-11-05")`,
  последняя — версия по умолчанию; `MAX_MESSAGE_BYTES = 1048576`,
  `MAX_CHILD_OUTPUT_BYTES = 8388608`, `DEFAULT_TIMEOUT_MS = 60000`;
  `DEFAULT_TOKEN_BUDGET = 4000`, `MIN_TOKEN_BUDGET = 256`,
  `MAX_TOKEN_BUDGET = 200000` (как `src/context.rs`).
* Методы:
  - `initialize` → `protocolVersion` (эхо версии клиента, если она в списке,
    иначе последняя поддерживаемая), `capabilities: {"tools":{"listChanged":false}}`,
    `serverInfo: {"name":"sandy-mcp","version":"<версия пакета>"}`,
    `instructions` (порядок работы, политика, пути).
  - `notifications/initialized` и любые уведомления без `id` — без ответа.
  - `ping` → `{}`.
  - `tools/list` → `{"tools":[6 объектов в порядке ...]}`; у каждого `name`,
    `description`, `inputSchema` (`type: "object"`, `additionalProperties:
    false`).
  - `tools/call` → `{"content":[{"type":"text","text":"<json>"}],
    "structuredContent":{"error":...} | <объект sandyc>, "isError": bool}`.
    Ошибки инструмента: `isError: true`, `structuredContent = {"error":
    {"code","message"}}`, `text` — та же JSON-строка. Коды ошибок:
    `invalid_path`, `path_outside_root`, `sandyc_not_found`, `spawn_failed`,
    `timeout`, `output_too_large`, `invalid_output`.
  - До `initialize` допустимы только `initialize` и `ping`; остальное —
    ошибка `-32002`.
* Ошибки JSON-RPC (`{"code","message"}`, для `-32602` — ещё `data`):
  `-32700` (невалидный JSON/UTF-8 или сообщение > 1 МиБ, `id: null`),
  `-32600` (не объект, batch, `jsonrpc != "2.0"`, `method` не строка,
  недопустимый `id`), `-32601` (неизвестный метод), `-32602` (неизвестный
  инструмент, отсутствующий/лишний аргумент, неверный тип, значение вне
  диапазона, опции `explain` без `path`; `data: {"reason","tool","argument"}`,
  `reason` ∈ `unknown_tool`, `missing_argument`, `unexpected_argument`,
  `invalid_type`, `out_of_range`, `options_require_path`), `-32002`
  (`server not initialized`), `-32603` (внутренняя ошибка; без traceback).
* Инструменты (аргументы → вызов CLI; cwd = корень, путь передаётся
  нормализованным относительно корня):

  | Инструмент | Аргументы (JSON Schema) | CLI |
  |---|---|---|
  | `dump_spec` | нет (`properties: {}`) | `sandyc --dump-spec` |
  | `context` | `path?` string; `token_budget?` integer `256..=200000`, default 4000 | `sandyc [path] --llm --context --token-budget N` |
  | `check` | `path` string (required) | `sandyc --llm --check <path>` |
  | `compile` | `path` string (required); `output?` string | `sandyc --llm <path> [-o <output>]` |
  | `verify` | `path` string (required) | `sandyc --llm --verify <path>` (+ `--allow-exec`, если сервер запущен с ним) |
  | `explain` | `path?` string; `inline?` bool (default true); `vectorize?` bool (default true); `vec_reduce?` bool (default false) | `sandyc [path] --llm --explain [--no-inline] [--no-vec] [--vec-reduce]` |

  `explain` без `path` с не-дефолтной опцией → `-32602`
  (`reason: "options_require_path"`, `argument: "path"`).
* Валидация аргументов: `arguments` — объект; лишний ключ → `-32602`
  `unexpected_argument`; отсутствие обязательного → `missing_argument`;
  неверный тип (в т. ч. bool вместо integer, дробное вместо integer) →
  `invalid_type`; вне диапазона → `out_of_range`.
* Запуск `sandyc`: `stdin=DEVNULL`, `cwd=root`, окружение — только `PATH`,
  `HOME`, `SANDY_NASM`, `SANDY_LD` (если заданы), `stdout`/`stderr` — пайпы,
  таймаут `--timeout-ms` (kill при превышении), лимит stdout 8 МиБ. Код
  возврата `sandyc` не является ошибкой инструмента: если stdout — один
  JSON-объект, `isError: false` (диагностики/`status: error`/`denied` — внутри
  отчёта); иначе `invalid_output` (с кодом возврата в сообщении текста не
  выводится, только код ошибки). `stderr` `sandyc` не попадает в ответ.
* Файл `mcp/sandy-mcp` исполняемый (`chmod +x`, shebang
  `#!/usr/bin/env python3`), совместим с Python 3.8+ (без внешних пакетов,
  без `match`, без аннотаций нового синтаксиса).

### E52-02. `--dump-spec`/`capabilities` и обновление пинящих тестов — [x] закрыт 26.12.2026

* `src/spec.rs`: `capabilities_json` — `"mcp":true` (19 полей и порядок
  сохраняются); `unsupported_json` — `ai_commands` = `["docs/ai/* (этап 53)"]`.
  `SPEC_VERSION` 4 и `REPORT_SCHEMA_VERSION` 3 не меняются.
* Вычислить новые размер и sha256 `--dump-spec`, обновить `SPEC_BYTES` и
  `SPEC_SHA256` в `tests/e2e_stage55.rs` и `tests/e2e_stage58.rs`, записать
  в `docs/results.md`.
* Точечно обновить: `e2e_stage47` (mcp true, ai_commands без MCP),
  `e2e_stage48` (порядок `"mcp":true`, 19 полей, ai_commands, следующий этап
  — 53), `e2e_stage50`/`e2e_stage51` (ai_commands, mcp true, указатель этапа
  53), `e2e_stage46` (A46-08: `docs/ai/agent-integration.md` есть, полного
  каталога `docs/ai/*` нет), `e2e_stage51` (счётчики тестов в `docs/ci.md`/
  README и строка `docs/README.md`).

### E52-03. Тесты `tests/e2e_stage52.rs` + смоук CI — [x] закрыт 26.12.2026

Тесты (mock-клиент — `Command` с piped stdin/stdout; JSON-парсер — как в
`e2e_stage51`):

1. `mcp_initialize_and_tools_list` — согласование версий (2025-03-26 эхом,
   неизвестная → 2025-06-18), `serverInfo`/`capabilities`/`instructions`,
   `ping`, порядок и схемы 6 инструментов, `default`/`minimum`/`maximum`
   `token_budget`, обязательность `path` у `check`/`compile`/`verify`,
   `additionalProperties: false`.
2. `mcp_tools_match_cli` — для `dump_spec`, `context` (глобальный, файл,
   бюджет 500), `check` (успех и ошибка с `suggestions`), `compile`
   (артефакт исполняется, код 42), `verify` (без флага и с `--allow-exec`),
   `explain` (каталог и файл): `structuredContent` и `text` совпадают с
   выводом CLI, повтор байтово детерминирован, `isError: false`.
3. `mcp_end_to_end_scenario` — сценарий ARCH.md §18 через MCP: initialize →
   `dump_spec` (`capabilities`) → `context` (файл) → сгенерированный `.sl` →
   `check` (диагностика с `code`/`details`/`suggestions`) → исправление →
   `check` ok → `compile` (ELF, запуск) → `verify` (с `--allow-exec` сервера,
   `verified`) → `explain` (кандидаты/проходы); те же шаги через CLI дают
   те же JSON.
4. `mcp_malformed_and_protocol_errors` — невалидный JSON, невалидный UTF-8,
   batch-массив, `jsonrpc: "1.0"`, нет `method`, неизвестный метод,
   запрос до `initialize`, неизвестный инструмент, отсутствует/лишний
   аргумент, неверный тип, `token_budget` 0/200001/`"5"`/1.5,
   `explain` с опциями без `path`, уведомления без ответа, пустые строки,
   строковый/числовой `id`, строка > 1 МиБ → `-32700`; после каждой ошибки
   сервер отвечает на `ping`.
5. `mcp_path_security` — `../` и абсолютный путь вне корня, симлинк наружу,
   расширение не `.sl`, пустой путь, NUL, `output` вне корня/пустой: ошибки
   `path_outside_root`/`invalid_path` в `structuredContent.error.code`,
   `text` — валидный JSON, файлы вне корня не созданы и не изменены.
6. `mcp_timeouts_and_child_failures` — mock-`sandyc`: спящий скрипт при
   `--timeout-ms 150` → `timeout` за < 5 с; мусор в stdout → `invalid_output`;
   отсутствующий бинарник → `sandyc_not_found`; неисполняемый файл →
   `spawn_failed`; 9 МиБ stdout → `output_too_large`; скрипт с кодом 1 и
   валидным JSON → `isError: false`.
7. `mcp_exec_policy_default_deny` — сервер без `--allow-exec`: `verify` →
   `policy {execute:false, flag:"--allow-exec", default:"deny"}`,
   `status: "denied"`, `isError: false`, совпадает с CLI; сервер с
   `--allow-exec`: `policy.execute: true`, `status: "verified"`.
8. `mcp_no_human_text_and_stdout_purity` — за сессию: stderr сервера пуст,
   каждая строка stdout — JSON, число ответов равно числу запросов,
   в ответах нет `Traceback`/человекочитаемого текста вне `text`-JSON,
   `error.message` — часть структурированной ошибки.
9. `mcp_server_cli_help_version_and_config` — `-h`/`--version` (версия равна
   `CARGO_PKG_VERSION`), плохие опции/значения → код 2 и stderr, `--root`
   несуществующий → код 2, env `SANDY_MCP_SANDYC`/`SANDYC`/`SANDY_MCP_ROOT`,
   `--root` по умолчанию — cwd, относительный путь работает.
10. `mcp_spec_capabilities_and_docs` — `capabilities.mcp == true`, 19 полей,
    `ai_commands == ["docs/ai/* (этап 53)"]`, `--dump-capabilities` совпадает,
    SPEC §10.7 перечисляет инструменты/коды/лимиты, `docs/ai/agent-integration.md`
    содержит пример `mcpServers` и `sandy-mcp`, README/STATUS/`docs/ci.md`/
    `docs/results.md` упоминают MCP, в `scripts/ci.sh` есть шаг MCP.
11. `stage_closed_in_docs` — план, `docs/plans/README.md`, `ROADMAP-AI.md`
    (`Первый следующий этап: **53**`), `docs/results.md`.

`scripts/ci.sh`: шаг «MCP-сервер (`mcp/sandy-mcp`)» после `--explain`:
in-process python-клиент поднимает `mcp/sandy-mcp --sandyc $SANDYC --root
$WORK/mcp-src --allow-exec` с `TMPDIR=$WORK/mcp-tmp`, копией
`examples/exit42.sl` в `$WORK/mcp-src`; проверяет `initialize` + `tools/list`
(6 инструментов), `dump_spec`, `check` ok, `compile` (ELF создан и возвращает
42), `verify` (`status: "verified"`), `explain` (`kind: "explain"`); в
`$WORK/mcp-src` нет лишних файлов, кроме исходника и артефактов сборки, stderr
сервера пуст. Строка в `docs/ci.md`.

### E52-04. Документация и закрытие этапа — [x] закрыт 26.12.2026

* `docs/ai/agent-integration.md` — как устроен сервер, запуск, таблица
  инструментов и их контрактов, ошибки, лимиты, политика исполнения,
  примеры конфигурации MCP-клиента (stdio, `command`/`args`/`env`),
  эквивалентные команды CLI, сквозной сценарий.
* `SPEC.md`: новый §10.7 «MCP-сервер (`mcp/sandy-mcp`): JSON-RPC 2.0 stdio»;
  §10 (список команд и описание MCP-компонента), §10.1/§10.3
  (`capabilities.mcp: true`, `ai_commands`), §13.1 (MCP в списке AI-команд).
* `README.md` (раздел «Документация для LLM», каталог, счётчики, абзац
  этапа 52), `STATUS.md` (`status.py --write`; реализованные возможности,
  ограничения, снять техдолг «MCP-сервер — отложен», приоритеты),
  `docs/README.md`, `docs/ci.md`, `docs/results.md`,
  `docs/plans/README.md` (строка 52 «Завершён 26.12.2026»),
  `docs/plans/ROADMAP-AI.md` (этап 52 закрыт, статус вверху,
  `Первый следующий этап: **53** (docs/ai/* и итоговая приёмка)`).
* `AGENTS.md` и `docs/audit-stage-46.md` не изменяются.
* Финальный прогон: `cargo fmt --check`, `cargo build --release`, `cargo test`,
  `env -u DISPLAY ./scripts/ci.sh` → `CI OK`, `.asm` 29 исходников совпадают
  со сборкой HEAD `85db02e`, push + зелёный GitHub Actions.

## Границы этапа (сознательно не делаем)

* Не меняем компилятор, кодоген, IR, верификатор, `src/main.rs` (кроме нуля
  строк — CLI не меняется) и JSON-схемы 1/3/4; меняются только два значения в
  `src/spec.rs`.
* Не добавляем Rust- или Python-зависимости; не добавляем MCP в
  `Cargo.toml`/workspace.
* Не поддерживаем HTTP/SSE-транспорт, OAuth, sampling, resources/prompts,
  динамические tool-списки (`listChanged: false`), JSON-RPC batches.
* Не даём инструменту `verify` параметр `allow_exec` и не принимаем флаги
  CLI из запроса; лимиты верификатора остаются дефолтами CLI.
* Не создаём полный каталог `docs/ai/*` (README, `language-spec.json`,
  `capabilities.json`, примеры и т. д.) — этап 53; в этом этапе только
  `docs/ai/agent-integration.md`.
* Не меняем `capabilities.docs_ai` (остаётся `false`).

## Риски и решения

| Риск | Контрмера |
|---|---|
| MCP влияет на обычную сборку/зависимости | Отдельный Python-скрипт вне `Cargo.toml`/`src/`; `[dependencies]` пуст; тест сверяет отсутствие новых crate-зависимостей и то, что `cargo build` не требует Python |
| MCP-ответ расходится с CLI | Каждый инструмент запускает `sandyc` фиксированным argv и возвращает stdout без изменений; тест `mcp_tools_match_cli` сравнивает `structuredContent`/`text` с прямым вызовом CLI |
| Обход ограничения путей или запуск чужого бинарника | `resolve()` + проверка «внутри корня», расширение `.sl`, `--sandyc` только из CLI/env; `verify` исполняет ELF только при `--allow-exec` сервера; тесты `mcp_path_security`, `mcp_exec_policy_default_deny` |
| Зависание/гигантский вывод/мусор от `sandyc` | Таймаут процесса, лимит вывода 8 МиБ, классификация `timeout`/`output_too_large`/`invalid_output`/`spawn_failed`; тест `mcp_timeouts_and_child_failures` |
| Утечка человекочитаемого текста/логов в stdout | stdout — только JSON-RPC строки; stderr пуст; ошибки — структурированные `{"error":{"code","message"}}`; тест `mcp_no_human_text_and_stdout_purity` |
| Счётчики/`--dump-spec` в доках расходятся с кодом | `scripts/status.py --write` после правок; новые `SPEC_BYTES`/`SPEC_SHA256` в `e2e_stage55`/`e2e_stage58`; тесты-указатели обновляются вместе с закрытием |

## Критерии приёмки

1. `mcp/sandy-mcp` реализует JSON-RPC 2.0 stdio (`initialize`, `ping`,
   `tools/list`, `tools/call`), 6 инструментов из таблицы E52-01 с явными
   схемами и стабильными кодами ошибок; stdout — только JSON-RPC, stderr пуст.
2. Каждый инструмент даёт тот же JSON, что эквивалентная команда `sandyc`
   (`dump_spec`, `context`, `check`, `compile`, `verify`, `explain`);
   сценарий ARCH.md §18 проходит через MCP и CLI с одинаковым результатом.
3. Безопасность: пути вне корня и не-`.sl` отвергаются; произвольные флаги не
   принимаются; `verify` исполняет натив только при `--allow-exec` сервера;
   таймаут/лимит вывода/ошибки запуска классифицированы; `mcp_path_security`,
   `mcp_exec_policy_default_deny`, `mcp_timeouts_and_child_failures` зелёные.
4. `--dump-spec`: `capabilities.mcp: true` (19 полей),
   `unsupported.ai_commands` = `["docs/ai/* (этап 53)"]`; новые размер/sha256
   зафиксированы в `docs/results.md` и константах `e2e_stage55`/`e2e_stage58`;
   `spec_version` 4 и `report_schema_version` 3 сохранены; `.asm` 29 исходников
   и JSON-схемы 1/3 не изменились; `[dependencies]` пуст.
5. `tests/e2e_stage52.rs` (≥10 тестов) + смоук CI зелёные; `env -u DISPLAY
   ./scripts/ci.sh` — `CI OK`; GitHub Actions success; `cargo test` полностью
   зелёный; документация (SPEC §10.7, `docs/ai/agent-integration.md`, README,
   STATUS, `docs/ci.md`, `docs/results.md`, планы, ROADMAP-AI — следующий
   этап 53) обновлена.

## Результат этапа

**Завершён 26.12.2026** (E52-01…E52-04).

* **MCP-сервер**: `mcp/sandy-mcp` — исполняемый stdlib-скрипт Python 3 (без
  зависимостей, вне `src/`/`Cargo.toml`, `[dependencies]` пуст), JSON-RPC 2.0
  stdio (newline-delimited): `initialize` (согласование `protocolVersion`
  `2025-06-18`/`2025-03-26`/`2024-11-05`, `serverInfo` `sandy-mcp 3.0.0`,
  `instructions`), `notifications/initialized`, `ping`, `tools/list`,
  `tools/call`; batches — `-32600`, уведомления без ответа, до `initialize` —
  `-32002`. Шесть инструментов в фиксированном порядке: `dump_spec`,
  `context` (`path?`, `token_budget?` 256..=200000 default 4000), `check`
  (`path`), `compile` (`path`, `output?`), `verify` (`path`), `explain`
  (`path?`, `inline?`/`vectorize?`/`vec_reduce?`); каждый вызывает `sandyc`
  фиксированным argv и возвращает его JSON без изменений
  (`structuredContent` + `content[0].text`, `isError: false`); ошибки
  инструментов — `isError: true` с `{"error":{"code","message"}}`
  (`invalid_path`, `path_outside_root`, `sandyc_not_found`, `spawn_failed`,
  `timeout`, `output_too_large`, `invalid_output`); ошибки протокола —
  `-32700` (в т. ч. сообщение > 1 048 576 Б), `-32600`, `-32601`, `-32602`
  (`data.reason` ∈ `unknown_tool`, `missing_argument`, `unexpected_argument`,
  `invalid_type`, `out_of_range`, `options_require_path`), `-32002`, `-32603`.
* **Безопасность**: пути (`path`/`output`) разрешаются внутри `--root` после
  `resolve` (симлинки раскрываются), исходник только `.sl`, `output` не
  `.sl`/`.asm`/`.o`/каталог/корень; лимиты — сообщение 1 048 576 Б, вывод
  `sandyc` 8 388 608 Б, `--timeout-ms` 1..=600000 (60000), `stdin` ребёнка
  `/dev/null`, окружение — `PATH`/`HOME`/`SANDY_NASM`/`SANDY_LD`/`TMPDIR`;
  `verify` передаёт `--allow-exec` только если сервер запущен с ним (у
  инструмента нет такого аргумента; без флага — `policy.execute: false`,
  `status: "denied"`).
* **Совместимость**: `src/spec.rs` — только `capabilities.mcp: true`
  (19 полей) и `unsupported.ai_commands` = `["docs/ai/* (этап 53)"]`;
  `--dump-spec` — **38 065 Б**, sha256
  `e38770df5158c4d53efe9f3c764c6730769db9675e0a58065694dd2bb66b39af`
  (в `e2e_stage55`/`e2e_stage58`); `spec_version` 4,
  `report_schema_version` 3, схемы 1/3 не менялись; `.asm` 29/29 и ELF не
  изменились.
* **Тесты**: `tests/e2e_stage52.rs` — 11 тестов (`mcp_initialize_and_tools_list`,
  `mcp_tools_match_cli`, `mcp_end_to_end_scenario`, `mcp_malformed_and_protocol_errors`,
  `mcp_path_security`, `mcp_timeouts_and_child_failures`,
  `mcp_exec_policy_default_deny`, `mcp_no_human_text_and_stdout_purity`,
  `mcp_server_cli_help_version_and_config`, `mcp_spec_capabilities_and_docs`,
  `stage_closed_in_docs`); `scripts/ci.sh` — шаг «MCP-сервер (`mcp/sandy-mcp`)»
  (`$WORK/mcp-src`, `$WORK/mcp-tmp`, `examples/exit42.sl`: initialize,
  tools/list, dump_spec, check, compile, verify `verified`, explain, пустой
  stderr); всего **550 тестов, 72 suites** (495 интеграционных + 55 unit),
  66 тест-файлов; `src` — 46 файлов, 31 490 строк.
* **Документация**: SPEC §10.7 (новый), §10, §10.1, §10.3, §13.1;
  `docs/ai/agent-integration.md` (создан); README (модуль `mcp/sandy-mcp`,
  CLI-пример, §4, счётчики, абзац этапа 52), STATUS (`status.py --write`,
  возможности, ограничения, техдолг «MCP-сервер — закрыт в этапе 52»,
  приоритеты), `docs/README.md`, `docs/ci.md`, `docs/results.md`,
  `docs/plans/README.md`, `docs/plans/ROADMAP-AI.md` (этап 52 закрыт,
  `Первый следующий этап: **53** (docs/ai/* и итоговая приёмка)`).
  `AGENTS.md` и `docs/audit-stage-46.md` не изменялись.
* **Проверки**: `cargo fmt --check`, `cargo build --release`, `cargo test` —
  зелёные; `env -u DISPLAY ./scripts/ci.sh` — `CI OK`; `.asm` 29/29 побайтово
  равны сборке HEAD `85db02e`; GitHub Actions run 51912082341 — success
  (`6f49a3f`; см. [`docs/results.md`](../results.md)).
