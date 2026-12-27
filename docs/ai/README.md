# Документация SandyLang для AI-агентов (`docs/ai/`)

Каталог по [`ARCH.md`](../../ARCH.md) §11: всё, что нужно автономному агенту,
чтобы без недокументированных знаний написать, проверить, собрать,
верифицировать и объяснить программу на SandyLang.

Быстрый старт (из корня репозитория):

```bash
./target/release/sandyc --dump-capabilities          # что умеет компилятор (схема 1)
./target/release/sandyc --dump-spec                  # машинный манифест языка (схема 5)
./target/release/sandyc prog.sl --llm --context --token-budget 8000   # контекст под бюджет
./target/release/sandyc prog.sl --llm --check        # структурированные диагностики (схема 3)
./target/release/sandyc prog.sl --llm                # сборка ELF + отчёт схемы 3
./target/release/sandyc prog.sl --llm --verify       # верификация против модели (схема 1)
./target/release/sandyc prog.sl --llm --verify --allow-exec   # + запуск ELF под лимитами
./target/release/sandyc prog.sl --llm --explain      # объяснение оптимизаций (схема 1)
./target/release/sandyc prog.sl --llm --opt-report   # отчёт об оптимизациях (схема 1)
```

MCP-путь (JSON-RPC 2.0 stdio, те же JSON без изменений):
`mcp/sandy-mcp --sandyc ./target/release/sandyc --root <workspace>` —
инструменты `dump_spec`, `context`, `check`, `compile`, `verify`, `explain`
(см. [`agent-integration.md`](agent-integration.md), SPEC §10.7).

## Состав каталога

| Файл | Что внутри |
|---|---|
| [`README.md`](README.md) | этот индекс, быстрый старт, компактный системный промпт |
| [`language-overview.md`](language-overview.md) | цель Sandy Bridge и запреты ISA, типы, формы, sema, память, векторизация, диагностика, CLI/JSON-контракты |
| [`language-spec.json`](language-spec.json) | побайтовая копия `sandyc --dump-spec` (схема 5); генерируется `scripts/ai-docs.py --write` |
| [`capabilities.json`](capabilities.json) | побайтовая копия `sandyc --dump-capabilities` (схема 1); генерируется `scripts/ai-docs.py --write` |
| [`generation-guide.md`](generation-guide.md) | рецепты генерации: корректные и некорректные примеры, типовые ошибки, конверсии, память, SIMD, syscall'ы |
| [`diagnostics.md`](diagnostics.md) | отчёт схемы 3, все 22 кода диагностик, `details`, `recommendation`, `suggestions` |
| [`verification.md`](verification.md) | `--llm --verify`: контракт схемы 1, статусы, политика `--allow-exec`, лимиты, `slref`/`sldiff` |
| [`optimization.md`](optimization.md) | `--llm --explain` и `--llm --opt-report`, единый IR-конвейер (10 проходов) и `--opt-disable`, причины автовекторизации, `scripts/opt-loop.sh` |
| [`agent-integration.md`](agent-integration.md) | MCP-сервер `mcp/sandy-mcp`: запуск, `mcpServers`-конфигурация, инструменты, ошибки, лимиты |
| [`examples/`](examples/README.md) | исполняемые `.sl`-примеры и [`manifest.json`](examples/manifest.json) с ожиданиями |

Синхронность машинных копий проверяется скриптом
`python3 scripts/ai-docs.py --check` (шаг CI «AI-документация и примеры»),
исполняемость примеров — тем же шагом и `tests/e2e_stage53.rs`.

## Системный промпт для агента (компактный)

Скопируйте блок целиком в системную инструкцию агента; подробности
подтягиваются по ссылкам, а не пересказом.

```text
Ты пишешь программы на SandyLang — S-выражения (`.sl`), компилятор `sandyc`,
цель Intel Xeon E3-1270 (Sandy Bridge, x86-64-v2, AVX 1.0), статический ELF
без libc.

Источники истины (не выдумывай конструкции и флаги):
- `docs/ai/language-spec.json` == `sandyc --dump-spec` (схема 5): типы, 176
  операций с сигнатурами, грамматика, семантика, лимиты, коды диагностик,
  `capabilities`; регистровые пулы цели (`registers`: 14 GPR / 16 XMM-YMM,
  скретч `rcx`/`r11`, `xmm14`/`xmm15`);
- `docs/ai/capabilities.json` == `sandyc --dump-capabilities` (схема 1);
- `docs/ai/generation-guide.md` (рецепты и примеры), `docs/ai/diagnostics.md`
  (коды и поля ошибок), `docs/ai/verification.md`, `docs/ai/optimization.md`;
- полная спецификация — `SPEC.md` (§4–§6 формы и сигнатуры операций, §9
  диагностика, §10 CLI/JSON).

Порядок работы (ARCH.md §18):
1. Возможности: `sandyc --dump-capabilities` (в MCP — `dump_spec`).
2. Контекст: `sandyc [файл.sl] --llm --context --token-budget 8000`.
3. Напиши `prog.sl`: точка входа `(fn _start () void ...)`; неявных
   приведений нет — конвертируй явно (`i64.to_f64`, `f64.to_f32`,
   `f32.to_i64`); альтернатива `if` — только `(else ...)`; имена
   переменных уникальны в видимой области (повтор в блоке и затенение
   запрещены; в непересекающихся ветках `if` одинаковые имена допустимы).
4. Проверь: `sandyc prog.sl --llm --check` → JSON схемы 3; правь по
   `diagnostics[].code`/`details`/`recommendation`/`suggestions`, текст
   `message` не парси.
5. Собери: `sandyc prog.sl --llm` → ELF рядом с исходником; запусти и сверь
   код возврата и stdout.
6. Верифицируй: `sandyc prog.sl --llm --verify` (модель; натив — только при
   `--allow-exec`). `verified` — совпадение только `exit_status`/`stdout`/
   `stderr` (`full_equivalence: false`).
7. Объясни оптимизации: `sandyc prog.sl --llm --explain`.

Запрещено (SIGILL на цели): AVX2, FMA, BMI1/BMI2, AVX-512, VAES; 256-битные
целочисленные векторы (только float/double на ymm). Ограничения: не более 6
целых и 8 векторно-float параметров на функцию, вложенность ≤ 256, входной
`.sl` ≤ 2 МиБ, не более 5 ошибок парсера за прогон.
MCP: `mcp/sandy-mcp --sandyc <sandyc> --root <workspace>` — инструменты
`dump_spec`, `context`, `check`, `compile`, `verify`, `explain`.
```

Те же правила в репозитории закреплены [`AGENTS.md`](../../AGENTS.md)
(постоянные инструкции для агентов); при расхождении верны машинные
источники — `--dump-spec`, `--dump-capabilities`, `SPEC.md`.
