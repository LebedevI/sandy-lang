# Интеграция AI-агента: MCP-сервер SandyLang (этап 52)

`mcp/sandy-mcp` — отдельный опциональный MCP-сервер (Model Context Protocol)
над стабильными CLI/JSON-контрактами компилятора `sandyc`. Он не входит в
пакет `sandyc`: это исполняемый Python 3-скрипт только на стандартной
библиотеке (см. [`SPEC.md`](../../SPEC.md) §10.7 — полный контракт). Обычная
сборка компилятора, `.asm`/ELF, JSON-схемы 1/3/5 и `[dependencies]` пустой —
MCP-сервер ничего в них не меняет.

Остальная документация для агентов — в [`docs/ai/README.md`](README.md):
[`language-overview.md`](language-overview.md),
[`generation-guide.md`](generation-guide.md),
[`diagnostics.md`](diagnostics.md), [`verification.md`](verification.md),
[`optimization.md`](optimization.md), генерируемые
[`language-spec.json`](language-spec.json)/[`capabilities.json`](capabilities.json)
и исполняемые [`examples/`](examples/README.md); компактный системный промпт —
раздел «Системный промпт для агента» в `docs/ai/README.md`.

Кратко: **транспорт** — JSON-RPC 2.0 поверх stdio (по одному JSON-объекту на
строку stdin/stdout, без встраиваемых переводов строк; stderr пуст в
нормальной работе); **методы** — `initialize`, `notifications/initialized`,
`ping`, `tools/list`, `tools/call`; **инструменты** — `dump_spec`, `context`,
`check`, `compile`, `verify`, `explain`; **результат** каждого инструмента —
JSON `sandyc` без изменений в `structuredContent` и в `content[0].text`.

## Запуск

```bash
mcp/sandy-mcp --sandyc ./target/release/sandyc --root /path/to/workspace
```

| Опция | Значение |
|---|---|
| `--sandyc PATH` | компилятор; по умолчанию env `SANDY_MCP_SANDYC`, затем `SANDYC`, затем `sandyc` из `PATH` |
| `--root DIR` | корень workspace; по умолчанию env `SANDY_MCP_ROOT`, затем текущий каталог; все пути инструментов обязаны лежать внутри корня |
| `--timeout-ms N` | таймаут одного вызова `sandyc`, `1..=600000`, по умолчанию `60000` |
| `--allow-exec` | разрешить инструменту `verify` передавать `--allow-exec` (компиляция и запуск нативного ELF под лимитами этапа 50); по умолчанию запрещено |
| `-h`, `--help`, `--version` | справка/`sandy-mcp 3.1.0` в stdout, код 0 |

Нужны только `python3` (stdlib) и `sandyc` (а для `compile` — `nasm`/`ld` в
`PATH` или `SANDY_NASM`/`SANDY_LD`, как у обычной сборки). Сервер не читает
терминал и не создаёт файлов сам — всё создаёт `sandyc` по контракту
инструмента.

## Пример конфигурации MCP-клиента

Пример для клиента, понимающего поле `mcpServers` (Claude Desktop,
Claude Code и совместимые):

```json
{
  "mcpServers": {
    "sandylang": {
      "command": "/home/user/sandy-lang/mcp/sandy-mcp",
      "args": [
        "--sandyc", "/home/user/sandy-lang/target/release/sandyc",
        "--root", "/home/user/projects",
        "--timeout-ms", "60000"
      ],
      "env": {
        "PATH": "/home/user/.local/bin:/usr/bin:/bin"
      }
    }
  }
}
```

Если клиент не умеет запускать скрипт с shebang напрямую — `"command"`:
`"/usr/bin/python3"`, а первым элементом `args` — путь к `mcp/sandy-mcp`.
Чтобы агент мог запускать проверенный нативный ELF, оператор добавляет в
`args` флаг `"--allow-exec"`; без него `verify` возвращает
`policy.execute: false`, `status: "denied"` (так же, как CLI без флага).

## Инструменты

Аргументы строго перечисленные (`additionalProperties: false`), произвольные
флаги CLI не принимаются.

| Инструмент | Аргументы | Эквивалент CLI |
|---|---|---|
| `dump_spec` | нет | `sandyc --dump-spec` |
| `context` | `path?` (string), `token_budget?` (integer `256..=200000`, default 4000) | `sandyc [path] --llm --context --token-budget N` |
| `check` | `path` (string, обязателен) | `sandyc --llm --check <path>` |
| `compile` | `path` (обязателен), `output?` (string) | `sandyc --llm <path> [-o <output>]` |
| `verify` | `path` (обязателен) | `sandyc --llm --verify <path>` (+ `--allow-exec`, если сервер запущен с ним) |
| `explain` | `path?`, `inline?` (bool, default true), `vectorize?` (bool, default true), `vec_reduce?` (bool, default false) | `sandyc [path] --llm --explain [--no-inline] [--no-vec] [--vec-reduce]` |

* `path` и `output` — относительно `--root` (или абсолютные внутри корня);
  симлинки раскрываются, выход за корень — ошибка `path_outside_root`.
* Исходник обязан иметь расширение `.sl` (иначе `invalid_path`). `compile`
  пишет `.asm` и `.o` рядом с исходником, ELF — в `output` (по умолчанию
  рядом с исходником, имя без `.sl`); `output` не может быть `.sl`/`.asm`/
  `.o`, каталогом, корнем или совпадать с исходником.
* `verify` исполняет ELF только при `--allow-exec` у сервера; параметра
  `allow_exec` у инструмента нет — агент не может саморазрешить исполнение.
* `explain` без `path` с не-дефолтными опциями — ошибка `-32602`
  (`options_require_path`).

Успешный `tools/call` (в том числе с диагностиками компилятора, `status:
"error"` или `status: "denied"`):

```json
{
  "content": [{"type": "text", "text": "<ровно stdout sandyc без \\n>"}],
  "structuredContent": { "...тот же JSON..." },
  "isError": false
}
```

`isError: true` означает ошибку уровня инструмента:

```json
{
  "content": [{"type": "text", "text": "{\"error\":{\"code\":\"path_outside_root\",\"message\":\"path is outside the workspace root\"}}"}],
  "structuredContent": {"error": {"code": "path_outside_root", "message": "path is outside the workspace root"}},
  "isError": true
}
```

Стабильные коды ошибок инструментов: `invalid_path`, `path_outside_root`,
`sandyc_not_found`, `spawn_failed`, `timeout`, `output_too_large`,
`invalid_output`.

Ошибки протокола — объект JSON-RPC `error`: `-32700` (невалидный JSON/UTF-8
или сообщение длиннее 1 048 576 Б, `id: null`), `-32600` (не объект, batch,
`jsonrpc != "2.0"`), `-32601` (неизвестный метод), `-32602` (неизвестный
инструмент, отсутствующий/лишний аргумент, неверный тип, значение вне
диапазона; `data: {"reason","tool","argument"}`, `reason` ∈ `unknown_tool`,
`missing_argument`, `unexpected_argument`, `invalid_type`, `out_of_range`,
`options_require_path`), `-32002` (запрос до `initialize`), `-32603`
(внутренняя ошибка). До `initialize` допустимы только `initialize` и `ping`.

## Лимиты и безопасность

* Сообщение клиента ≤ 1 048 576 байт; ответ `sandyc` ≤ 8 388 608 байт
  (`output_too_large`); таймаут вызова — `--timeout-ms` (`timeout`).
* `sandyc` запускается с `stdin=/dev/null`, `cwd = --root` и окружением
  только из `PATH`, `HOME`, `SANDY_NASM`, `SANDY_LD`, `TMPDIR` (если заданы).
* Лимит входного `.sl` 2 МиБ и все лимиты верификатора — как у CLI
  (SPEC §10, §10.4): `verify` без `--allow-exec` натив не компилирует и не
  запускает; с флагом — ограниченная среда этапа 50 (rlimit, таймаут,
  приватный cwd, `env_clear`, `argv[0]="prog"`), не песочница ОС.
* Сервер не принимает пути вне корня, не принимает произвольные флаги и не
  печатает ничего, кроме JSON-RPC-строк, в stdout.

## Сквозной сценарий (ARCH.md §18)

Шаги через MCP дают те же JSON, что и эквивалентные команды CLI:

1. `tools/call dump_spec` — обнаружение возможностей: `capabilities` (в т. ч.
   `mcp: true`, `verify`, `explain`) и полная грамматика/операции/лимиты.
2. `tools/call context` (`{"path": "prog.sl", "token_budget": 8000}`) —
   глобальный и локальный контекст для написания/исправления программы.
3. Агент пишет `prog.sl` в корне workspace.
4. `tools/call check` (`{"path": "prog.sl"}`) — отчёт схемы 3; при ошибке в
   `diagnostics[]` есть `code`, `details`, `recommendation` и `suggestions`.
5. Агент исправляет исходник и повторяет `check` до `status: "ok"`.
6. `tools/call compile` (`{"path": "prog.sl", "output": "prog"}`) — отчёт
   схемы 3 с `artifact: "prog"`; ELF запускается как обычно.
7. `tools/call verify` (`{"path": "prog.sl"}`) — отчёт схемы 1
   `kind: "verification"`; при сервере с `--allow-exec` — `status:
   "verified"` (сравнение `exit_status`/`stdout`/`stderr` с моделью L1–L5,
   `full_equivalence: false`).
8. `tools/call explain` (`{"path": "prog.sl"}`) — кандидаты автовекторизации
   (`status`/`reason`/`category`/`strategy`/`affected`/`target_forms`/`alias`/
   `constraints`) и применённые сайты проходов inline/IR; без `path` —
   каталог 11 видов оптимизаций, 12 причин и 6 ограничений цели.
9. Итог — проверенная программа; результат полностью воспроизводим.

Те же шаги CLI (идентичный JSON):

```bash
sandyc --dump-spec
sandyc prog.sl --llm --context --token-budget 8000
sandyc prog.sl --llm --check
sandyc prog.sl --llm -o prog
sandyc prog.sl --llm --verify --allow-exec
sandyc prog.sl --llm --explain
```

## Проверка

Тесты протокола и сценария — `tests/e2e_stage52.rs` (mock-клиент по stdio,
malformed-запросы, таймауты, безопасность путей, совпадение с CLI); сквозной
сценарий ARCH.md §18 через CLI — `tests/e2e_stage53.rs`; смоук
в `scripts/ci.sh` (шаг «MCP-сервер (`mcp/sandy-mcp`)»); контракт —
[`SPEC.md`](../../SPEC.md) §10.7.
