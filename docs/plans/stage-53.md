# Этап 53. Документация `docs/ai/*`, компактный промпт и итоговая приёмка

Статус: **завершён (E53-01…E53-08 закрыты 26.12.2026)**.
Основание: [`docs/plans/ROADMAP-AI.md`](ROADMAP-AI.md) (этап 53),
[`ARCH.md`](../../ARCH.md) §11, §18, §12; [`docs/audit-stage-46.md`](../audit-stage-46.md)
(`A46-08`, частично `A46-10`/`A46-12`); опирается на этапы 47–52
(`--dump-spec` схемы 4, `--context`/`--dump-capabilities` схемы 1, отчёт сборки
схемы 3, `--llm --verify`, `--llm --explain`, MCP-сервер `mcp/sandy-mcp`).

## Цель

Закрыть последний этап AI-дорожной карты: создать полный каталог `docs/ai/*`
по ARCH.md §11 с генерируемыми и валидируемыми против компилятора
`language-spec.json`/`capabilities.json`, исполняемыми примерами и компактным
системным промптом; автоматизировать сквозной сценарий приёмки ARCH.md §18
как интеграционный тест; подтвердить, что AI-функции остаются opt-in и не
замедляют обычную компиляцию; выпустить контрольный релиз **v3.1.0**
(аннотированный тег, зелёный CI) и закрыть дорожную карту 46–53.

Компилятор и кодоген не меняются: в `src/spec.rs` меняются только значения
`capabilities.docs_ai: true` и `unsupported.ai_commands: []` (пустой массив),
поэтому меняются размер и sha256 `--dump-spec`; поднимается версия пакета
(`3.0.0` → `3.1.0`, синхронно в 4 местах + `mcp/sandy-mcp --version`);
`spec_version` 4 и `report_schema_version` 3 не меняются; `.asm` и ELF
байт-в-байт прежние.

## Исходное состояние (проверено 26.12.2026, HEAD `3305960`)

* Дерево: отслеживаемые файлы чистые, неотслеживаемый `GG.md` (посторонний
  файл, не коммитить).
* Сборка/тесты: **550 тестов** (495 интеграционных + 55 unit), 72 suites, 66
  тест-файлов; `src` — 46 файлов, 31 490 строк; `scripts/ci.sh` — `CI OK`
  (GitHub Actions run 51912320506 — success на `3305960`); версия `3.0.0`.
* `--dump-spec` (схема 4): 38 065 Б, sha256
  `e38770df5158c4d53efe9f3c764c6730769db9675e0a58065694dd2bb66b39af`;
  `spec_version` 4, `report_schema_version` 3, `operations` 176,
  `diagnostic_codes` 23; `capabilities` — 19 полей: `context`/`verify`/
  `opt_report`/`explain`/`dump_capabilities`/`mcp` `true`, `docs_ai` `false`;
  `unsupported.ai_commands` = `["docs/ai/* (этап 53)"]`.
* `docs/ai/` содержит только `agent-integration.md` (177 строк, этап 52);
  нет `README.md`, `language-overview.md`, `language-spec.json`,
  `capabilities.json`, `generation-guide.md`, `diagnostics.md`,
  `verification.md`, `optimization.md`, `examples/`.
* Скрипта генерации/сверки `docs/ai/*.json` нет; в `scripts/ci.sh` 14 шагов
  (…`--llm --verify`, `--llm --opt-report`, `--llm --explain`, MCP-сервер).
* `AGENTS.md` (398 строк) в шапке утверждает, что предложения ARCH.md
  (`--explain`, `docs/ai/*`, MCP) «в компиляторе не реализованы» — устарело
  (реализованы этапы 48/50/51/52); компактного промпта и ссылки на
  `docs/ai/README.md` нет.
* Пинящие тесты текущего состояния (обновляются точечно, без ослабления):
  * `tests/e2e_stage46.rs` (`A46-08`: `docs/ai/README.md` и
    `language-spec.json` ещё не существуют);
  * `tests/e2e_stage47.rs` (строки 767, 797: `ai_commands` содержит
    `docs/ai/*`, `capabilities.docs_ai == false`);
  * `tests/e2e_stage48.rs` (строки 944, 974: `docs_ai == false`,
    `"docs_ai":false`; строка 1111: `Первый следующий этап: **53**`);
  * `tests/e2e_stage50.rs` (строки 1561–1571: `ai_commands` содержит
    `docs/ai/*`; строка 1643: следующий этап `**53**`; строки 382, 504,
    1088: захардкожено `3.0.0` в отчётах verify/opt-loop);
  * `tests/e2e_stage51.rs` (строки 1786–1798, 2060, 2118, 2107, 2127:
    `docs_ai false`, `ai_commands`, следующий этап `**53**`, счётчики
    «550 тестов» в `docs/ci.md`/README и «этапы 46–52 завершены» в
    `docs/README.md`);
  * `tests/e2e_stage52.rs` (строки 1675–1685 `docs_ai false` и
    `ai_commands == ["docs/ai/* (этап 53)"]`; строка 1790 следующий этап
    `**53**`; строка 1824 «этапы 46–52 завершены»; строки 560, 1580 берут
    версию из `CARGO_PKG_VERSION` — `mcp/sandy-mcp --version` и
    `serverInfo.version` обязаны следовать версии пакета);
  * `tests/e2e_stage55.rs`/`tests/e2e_stage58.rs`:
    `SPEC_BYTES = 38_065`, `SPEC_SHA256 = "e38770df…"`;
  * `tests/e2e_stage45.rs`: `facts` STATUS.md, счётчики README
    (`**N тестами**`, `N интеграционных`, `ещё N — unit-теста`,
    `**495** интеграционных + 55 unit-тестов`, `# N теста: …`,
    `и N тестами, включая N проверок`), синхронизация версии `Cargo.toml` /
    `Cargo.lock` / `-h` / заголовок README / `--dump-spec` / отсутствие
    устаревшей версии `sandyc X.Y.Z` в `docs/ci.md`, живые ссылки
    README/STATUS/`docs/README.md`.

## Подтверждённые пробелы (реестр)

| ID | Пробел | Где подтверждено |
|---|---|---|
| E53-01 | нет каталога `docs/ai/*` по ARCH.md §11 (`README.md`, `language-overview.md`, `generation-guide.md`, `diagnostics.md`, `verification.md`, `optimization.md`, `examples/`); есть только `agent-integration.md` | `ls docs/ai`; `docs/audit-stage-46.md` A46-08 |
| E53-02 | нет генерируемых и валидируемых `docs/ai/language-spec.json` и `docs/ai/capabilities.json`, сверяемых с `--dump-spec`/`--dump-capabilities` | `docs/ai/`; `scripts/` |
| E53-03 | нет исполняемых и проверяемых компилятором примеров `docs/ai/examples/` (корректные и некорректные, с манифестом ожиданий) | `docs/ai/`; `scripts/ci.sh` |
| E53-04 | нет компактного системного промпта для агентов; `AGENTS.md` содержит устаревшее утверждение «MCP/`docs/ai/*`/`--explain` не реализованы» и дублирует детали | `AGENTS.md` шапка, 398 строк |
| E53-05 | `capabilities.docs_ai == false`, `unsupported.ai_commands == ["docs/ai/* (этап 53)"]` — этап 53 не отражён в машинном манифесте и SPEC | `src/spec.rs:775,793`; `SPEC.md:1419–1455,1550–1554,1869` |
| E53-06 | нет автоматизированного сквозного сценария ARCH.md §18 (discover → context → генерация → check → диагностика/исправление → compile → verify → explain → проверенная программа) | `tests/`; `ARCH.md` §18 |
| E53-07 | нет замера влияния AI-функций на обычную компиляцию (opt-in, время, детерминизм) | `docs/results.md` |
| E53-08 | нет контрольного релиза после `v3.0.0` (версия `3.0.0` при 8 новых этапах и MCP), тег не выпущен | `Cargo.toml`; `git tag` |

## Решения этапа

1. **Генерация машинных артефактов — скриптом `scripts/ai-docs.py`** (Python 3
   stdlib). `--write` запускает `sandyc --dump-spec` и `sandyc
   --dump-capabilities` и записывает stdout побайтово в
   `docs/ai/language-spec.json` и `docs/ai/capabilities.json`; `--check`
   сверяет файлы с живым выводом компилятора (код 1 при расхождении, печатает
   имя файла), проверяет наличие остальных файлов каталога и записей
   `examples/manifest.json`; опции `--sandyc PATH`, `--docs-dir DIR` (для
   тестов). Скрипт в `scripts/ci.sh` — шаг «AI-документация и примеры».
2. **Текстовые документы пишутся вручную и сверяются тестами**: `README.md`
   (индекс каталога, быстрый старт, компактный системный промпт),
   `language-overview.md` (цель/запреты ISA, типы, формы, семантика, память,
   векторизация, контракты CLI/JSON со ссылками на SPEC §), `generation-guide.md`
   (корректные/некорректные примеры, типовые ошибки, конверсии, память, SIMD,
   syscall'ы), `diagnostics.md` (поля отчёта схемы 3, `code`/`kind`/`stage`/
   `details`/`recommendation`/`suggestions`, все 23 кода с пояснением и
   примером), `verification.md` (отчёт схемы 1 `kind:"verification"`,
   статусы, политика `--allow-exec`, лимиты, `comparison`, `slref`/`sldiff`,
   ограничения), `optimization.md` (`--llm --explain` и `--llm --opt-report`,
   7 IR-проходов, статусы/причины/категории автовекторизации,
   `scripts/opt-loop.sh`). Дублирование не плодится: полные перечни — в
   `--dump-spec`/`SPEC.md`, документы дают структуру и ссылки.
3. **Примеры — исполняемые файлы `docs/ai/examples/*.sl` + `manifest.json`**:
   корректные (ожидаемые `exit_code` и `stdout`) и некорректные (ожидаемый
   `code` диагностики). Манифест — единственный источник ожиданий для теста и
   CI. Корректные примеры собираются в отдельные временные каталоги (не в
   репозиторий: `.asm`/`.o`/ELF не коммитятся), запускаются и сверяются
   `exit_code`/`stdout`; некорректные проверяются `--llm --check` и дают
   заявленный код. Состав: минимум (exit 42), цикл/условие, конверсии типов,
   память `alloc_aligned` + `load/store`, SIMD `vec8f`, syscall `sys.write`
   (вывод в stdout), `inline fn`; некорректные: синтаксис, тип, неизвестное
   имя, неизвестная операция.
4. **Компактный промпт** — раздел «Системный промпт для агента» в
   `docs/ai/README.md` (короткий копируемый блок: роль, цель, запреты ISA,
   порядок шагов §18, источники истины со ссылками вместо пересказа).
   `AGENTS.md`: исправить устаревшую шапку (реализованные `--context`/
   `--dump-capabilities`/`--verify`/`--explain`/MCP/`docs/ai/*`), добавить
   ссылку на `docs/ai/README.md` и компактный промпт, убрать дубли (длинные
   перечни оставить в SPEC/docs/ai со ссылками); сохранить обязательные
   маркеры, которые пинят тесты (`--llm --verify`, `docs/results.md`,
   отсутствие «`RESULTS.md`»/строки `EOF`).
5. **Машинный манифест**: `capabilities.docs_ai: true`,
   `unsupported.ai_commands: []` (ключ и порядок 19 полей сохраняются;
   `spec_version` 4 и `report_schema_version` 3 не меняются). Пинящие тесты
   обновляются в `e2e_stage46/47/48/50/51/52/55/58`.
6. **Сквозной сценарий ARCH.md §18 — тест `tests/e2e_stage53.rs`** (CLI-путь,
   как в спец. «через MCP или CLI»; MCP-путь уже закреплён в `e2e_stage52`):
   `--dump-spec` (возможности) → `--llm --context --token-budget 8000` →
   «агент» пишет заведомо неверный `.sl` → `--llm --check` даёт `status:
   "error"` с `code`/`span`/`details`/`recommendation`/`suggestions` → по ним
   исправляет → `check` `status: "ok"` → `--llm` сборка ELF → запуск ELF и
   сверка кода возврата → `--llm --verify --allow-exec` `status: "verified"` +
   `comparison.full_equivalence: false` → `--llm --explain` `kind: "explain"` →
   итоговая проверенная программа. Все шаги автоматизированы, без обращения к
   псевдознаниям вне контрактов.
7. **Релиз v3.1.0** (minor: возможности аддитивны, CLI/JSON-схемы
   версионированы и обратно совместимы, `[dependencies]` пуст): версия
   синхронно в `Cargo.toml`, `Cargo.lock`, `USAGE_TEXT` (`src/main.rs`),
   заголовке `README.md`, `mcp/sandy-mcp` (`VERSION`), `docs/ai/agent-integration.md`;
   в `tests/e2e_stage50.rs` захардкоженное `3.0.0` заменяется на
   `CARGO_PKG_VERSION`/`format!`; `SPEC.md` пример JSON обновляется на
   `3.1.0`. Аннотированный тег `v3.1.0` на релизном коммите, пуш `master` и
   тега, зелёный GitHub Actions на обоих, run-id — в `docs/results.md`,
   `STATUS.md`, `docs/plans/stage-53.md` отдельным docs-коммитом.
8. **Закрытие дорожной карты**: в `ROADMAP-AI.md` отмечаются все пункты этапа
   53, «Первый следующий этап: **54** (эргономика разработки на SandyLang,
   внеочередной; E54-02…E54-08)»; `docs/audit-stage-46.md` — запись журнала о
   закрытии A46-08 (и остаточных A46-10/A46-12); `docs/plans/README.md`,
   `docs/results.md`, `docs/ci.md`, `docs/README.md`, README/STATUS — по
   факту с `status.py --write`.
9. **Производительность**: AI-функции opt-in (при обычной сборке не
   вызываются); замер компиляции старым (HEAD `3305960`) и новым бинарником
   на `examples/02_while_sum.sl` и `projects/mlp_engine/mlp_engine.sl`
   (медиана из 7 прогонов, `taskset -c 0`), детерминизм `--dump-spec` и `.asm`
   (два прогона) — числа в `docs/results.md`.

## Объём и порядок работ

### E53-01. Каталог `docs/ai/*` (тексты) — [x] закрыт 26.12.2026

* `docs/ai/README.md` — оглавление каталога, быстрый старт (`sandyc
  --dump-spec`, `--llm --context`, `--llm --check`, `--llm`, `--llm --verify`,
  `--llm --explain`, MCP), таблица «файл → что внутри», раздел «Системный
  промпт для агента» (компактный, со ссылками на источники истины).
* `docs/ai/language-overview.md` — цель Sandy Bridge и запреты ISA, 11 типов,
  формы грамматики, правила sema, память/`--bounds-check`, автовекторизация,
  диагностика, CLI и JSON-контракты (схемы 1/3/4) со ссылками на `SPEC.md` §.
* `docs/ai/generation-guide.md` — рецепты и примеры по темам: минимум,
  цикл/условие, конверсии (`i64.to_f64`, `f64.to_f32`, `f32.to_i64`),
  память (`alloc_aligned`, `load.*`/`store.*`), SIMD (`vec8f`, `avx.*`,
  `vec.*`), syscall'ы (`sys.write`, `sys.exit`, `sys.open`), `inline fn`,
  типовые ошибки и как их читать; ссылки на файлы `examples/`.
* `docs/ai/diagnostics.md` — отчёт схемы 3, все 23 кода (`--dump-spec`
  `diagnostic_codes`) с кратким описанием/частым `details`/примером,
  `suggestions`, каскады, типовые пары «симптом → исправление».
* `docs/ai/verification.md` — контракт отчёта `--llm --verify` (схема 1,
  `kind:"verification"`), статусы, политика `--allow-exec`, лимиты, поля
  `coverage`/`model`/`native`/`comparison`/`repro`, `slref`/`sldiff`,
  ограничения (`full_equivalence:false`, `memory_effects:not_compared`).
* `docs/ai/optimization.md` — `--llm --explain` и `--llm --opt-report`, 7
  IR-проходов, статусы/категории/12 причин автовекторизации, стратегии,
  `scripts/opt-loop.sh`, ссылки на SPEC §10.5/§10.6 и `docs/optimization-loop.md`.
* `docs/ai/agent-integration.md` — существующий документ этапа 52; дополнить
  ссылкой на остальной каталог `docs/ai/`, версией `sandy-mcp 3.1.0`.

### E53-02. Генерация JSON и валидация — [x] закрыт 26.12.2026

* `scripts/ai-docs.py` (`--write`, `--check`, `--sandyc`, `--docs-dir`,
  `--help`; коды 0/1/2, только stdlib): `language-spec.json` — побайтовый
  stdout `--dump-spec`, `capabilities.json` — stdout `--dump-capabilities`;
  `--check` сверяет байты, наличие всех 10 имён каталога и файлов из
  `examples/manifest.json`; печатает итог `ai-docs: OK …`.
* Запуск в `scripts/ci.sh` (шаг «AI-документация и примеры»).

### E53-03. Примеры `docs/ai/examples/` — [x] закрыт 26.12.2026

* Корректные (7): `01_exit42.sl` (42, «»), `02_loop_sum.sl` (45, «»),
  `03_conversions.sl`, `04_memory.sl`, `05_simd_vec8f.sl`,
  `06_syscalls.sl` (stdout), `07_inline_fn.sl`.
* Некорректные (4): синтаксис (`E_PARSE_UNEXPECTED_TOKEN`), тип
  (`E_SEMA_TYPE_MISMATCH`), неизвестное имя (`E_SEMA_UNKNOWN_NAME`),
  неизвестная операция (`E_SEMA_UNKNOWN_OPERATION`).
* `docs/ai/examples/manifest.json`: `{"correct":[{"file","exit_code",
  "stdout"}],"invalid":[{"file","code"}]}`; `examples/README.md` — таблица
  с пояснениями.
* Проверка в тесте `e2e_stage53` и в `scripts/ci.sh` (компиляция и запуск в
  `/tmp`/`$WORK`, не в репозитории).

### E53-04. Компактный промпт и `AGENTS.md` — [x] закрыт 26.12.2026

* Раздел «Системный промпт для агента» в `docs/ai/README.md` (копируемый
  блок 25–40 строк).
* `AGENTS.md`: актуальная шапка (реализованные возможности, ссылки на
  `docs/ai/README.md` и компактный промпт), снято устаревшее «не реализованы»,
  дублирующие перечни заменены ссылками на `SPEC.md`/`docs/ai/*`; сохранены
  обязательные для тестов строки.

### E53-05. Машинный манифест и SPEC — [x] закрыт 26.12.2026

* `src/spec.rs`: `capabilities.docs_ai: true`, `unsupported.ai_commands: []`.
* `SPEC.md` §10/§10.1/§10.3/§10.7/§13.1: `docs_ai: true`, пустой
  `ai_commands`, журнал этапа 53, ссылки на `docs/ai/README.md`.
* Пинящие тесты: `e2e_stage46` (каталог создан), `e2e_stage47/48/50/51/52`
  (`docs_ai true`, пустой `ai_commands`, следующий этап `**54**`, счётчики),
  `e2e_stage55/58` (новые `SPEC_BYTES`/`SPEC_SHA256`).

### E53-06. Тесты и сквозной сценарий ARCH.md §18 — [x] закрыт 26.12.2026

`tests/e2e_stage53.rs` (не менее 9 тестов):
1. `ai_catalog_complete` — все файлы ARCH.md §11 на месте, непусты, README
   перечисляет их, `language-spec.json`/`capabilities.json` равны живому
   выводу компилятора.
2. `ai_docs_generator_detects_drift` — `scripts/ai-docs.py --check` код 0;
   на временной копии со старым `language-spec.json` — код 1.
3. `ai_examples_all_execute` — по манифесту: корректные собираются и
   запускаются с ожидаемыми `exit_code`/`stdout`; некорректные дают
   заявленный код диагностики.
4. `ai_docs_match_compiler` — все 23 `diagnostic_codes` из `--dump-spec`
   упомянуты в `diagnostics.md`; все файлы манифеста упомянуты в
   `generation-guide.md`/`examples/README.md`; версии схем в документах
   совпадают (`spec_version` 4, `report_schema_version` 3).
5. `compact_prompt_and_agents_consistent` — промпт в `docs/ai/README.md`
   содержит шаги §18 и ссылки на источники истины; `AGENTS.md` ссылается на
   `docs/ai/README.md`, не утверждает «не реализованы» про MCP/`docs/ai`;
   нет устаревших значений (`docs_ai":false`, `docs/ai/* (этап 53)`).
6. `acceptance_scenario_arch18_cli` — полный сквозной сценарий §18 (см.
   решение 6), включая разные схемы отчётов и коды возврата.
7. `ai_functions_are_opt_in` — обычная сборка `examples/exit42.sl` без
   AI-флагов даёт те же `.asm`/ELF, что и раньше; `--dump-spec` детерминирован;
   `--context`/`--verify`/`--explain` не создают артефактов.
8. `stage_closed_in_docs` — ROADMAP-AI этап 53 отмечен `[x]` и завершён
   26.12.2026, следующий этап `**54**`, `docs/plans/README.md`,
   `docs/results.md`, README/STATUS/`docs/ci.md` согласованы.
9. `release_version_is_v3_1_0` — версия `3.1.0` в `Cargo.toml`, `-h`,
   заголовке README, `--dump-spec.compiler_version`, `mcp/sandy-mcp --version`.

### E53-07. Производительность, полный прогон, релиз — [x] закрыт 26.12.2026

* Замер старого/нового компилятора (time, медиана ×7, `taskset -c 0`),
  детерминизм `--dump-spec`/`.asm`; результаты — в `docs/results.md`.
* `cargo fmt --check`, `cargo test`, `scripts/status.py --write/--check`,
  `env -u DISPLAY ./scripts/ci.sh` — `CI OK`; `.asm` 29/29 побайтово равны
  сборке `3305960`.
* Коммит `Релиз SandyLang v3.1.0: этап 53 — docs/ai/*, промпт и приёмка
  ARCH.md §18`; аннотированный тег `v3.1.0`; пуш `master` и тега; зелёный
  GitHub Actions на обоих; run-id внесены docs-коммитом.

### E53-08. Закрытие этапа и дорожной карты — [x] закрыт 26.12.2026

* `ROADMAP-AI.md`: все пункты этапа 53 `[x]`, итог, шапка «этапы 46–53
  завершены», следующий этап **54** (внеочередной); `docs/plans/README.md`:
  строка 53 «Завершён 26.12.2026», вступление; `docs/audit-stage-46.md`:
  запись журнала по A46-08 (и статус A46-10/A46-12); `docs/results.md`:
  раздел «Этап 53 — завершён 26.12.2026»; `docs/ci.md`: счётчики и шаг
  «AI-документация и примеры»; `docs/README.md`: статусы и ссылки на
  `docs/ai/*`; README/STATUS (`status.py --write`).

## Границы

* Не меняются: семантика языка, ABI, кодоген, `spec_version` 4,
  `report_schema_version` 3, схемы 1/3/4, зависимости (`[dependencies]`
  пуст), тексты `--llm --check`/`--llm --verify`/`--llm --explain`/MCP-сервера
  (кроме версии в `--version`/`serverInfo` и строки `sandy-mcp 3.1.0` в
  документации).
* `AGENTS.md`/`SPEC.md` правятся только на факты (устаревшие строки и ссылки),
  без ослабления тестов; новые внешние инструменты/пакеты не добавляются.
* `GG.md` не коммитится; артефакты `.asm/.o/ELF` в `docs/ai/examples` не
  создаются (сборка примеров — только во временных каталогах).

## Риски и решения

* **Дрейф JSON-файлов** — генерация скриптом и `--check` в CI/тестах.
* **Примеры с артефактами в репозитории** — компиляция только копий во
  временных каталогах (`CARGO_TARGET_TMPDIR`, `target/ci-work/ai-examples`).
* **Ложное «verified» на примерах, не поддерживаемых моделью** (например,
  syscall-вывод) — тест требует `verify` только для сценария §18 и
  документирует ограничения модели в `verification.md`.
* **Расхождение версии и пинящих тестов** — версия синхронизируется в 6 местах
  (`Cargo.toml`/`Cargo.lock`/`-h`/README/`mcp/sandy-mcp`/`--dump-spec`) плюс
  `docs/ai/agent-integration.md`/`SPEC.md` (пример); `e2e_stage50` переводится
  на `CARGO_PKG_VERSION`; прогон doc-тестов до коммита.
* **Устаревшие ассерты о будущем этапе 53** — перечисленные выше пинящие
  тесты обновляются осознанно в том же коммите.

## Критерии приёмки

* Каталог `docs/ai/*` полон по ARCH.md §11; `language-spec.json` и
  `capabilities.json` совпадают с `--dump-spec`/`--dump-capabilities`
  побайтово (`scripts/ai-docs.py --check` — код 0); примеры исполняемы и
  проверяются в CI и тестах; документация не содержит нереализованных
  обещаний (сверка с `STATUS.md`/`SPEC.md`/`--dump-spec`).
* Компактный системный промпт создан и согласован с `AGENTS.md`; дублирование
  убрано в пользу ссылок на источники истины.
* Сквозной сценарий ARCH.md §18 проходит автоматически в
  `tests/e2e_stage53.rs`; `--dump-spec` отражает `docs_ai: true` и пустой
  `ai_commands`.
* Производительность: обычная компиляция не замедлилась (замер старого/нового
  бинарника), вывод детерминирован; AI-функции opt-in.
* Полный контрольный прогон (`cargo fmt --check`, `cargo test`,
  `scripts/status.py --check`, `scripts/ci.sh` — `CI OK`) успешен; `.asm`
  29/29 не изменились.
* Релиз **v3.1.0** выпущен: версия синхронно во всех местах, аннотированный тег
  `v3.1.0` на релизном коммите, `master` и тег запушены, GitHub Actions на
  обоих — success; `STATUS.md`, `docs/results.md`, `docs/ci.md`, README,
  `ROADMAP-AI.md`, `docs/plans/README.md`, `docs/audit-stage-46.md` обновлены;
  дорожная карта 46–53 закрыта.

## Результат этапа

**Завершён 26.12.2026** (E53-01…E53-08), релиз **v3.1.0**.

* **Каталог `docs/ai/*`** (ARCH.md §11, 10 документов + `examples/`):
  `README.md` (индекс, быстрый старт, компактный системный промпт),
  `language-overview.md`, `generation-guide.md`, `diagnostics.md` (все 23
  кода), `verification.md`, `optimization.md`, `agent-integration.md` (MCP
  этапа 52), `examples/README.md`, `examples/manifest.json`; генерируемые
  `language-spec.json` (38 039 Б, sha256
  `51f4744bf75b073f8fa20f4ba18a724476432ec1e471928aecd85f30508f355c`) и
  `capabilities.json` (494 Б) — побайтовые копии `--dump-spec`/
  `--dump-capabilities` (`scripts/ai-docs.py --write/--check`).
* **Примеры**: 7 корректных (`01_exit42.sl` 42, `02_loop_sum.sl` 45,
  `03_conversions.sl` 6, `04_memory.sl` 42, `05_simd_vec8f.sl` 49,
  `06_syscalls.sl` stdout `sandy\n`, `07_inline_fn.sl` 42) и 4 некорректных
  (`10_bad_syntax.sl` → `E_PARSE_UNEXPECTED_TOKEN`, `11_bad_type.sl` →
  `E_SEMA_TYPE_MISMATCH`, `12_bad_unknown_name.sl` → `E_SEMA_UNKNOWN_NAME`,
  `13_bad_unknown_op.sl` → `E_SEMA_UNKNOWN_OPERATION`); собираются и
  запускаются только во временных каталогах (`$WORK/ai-examples`,
  `CARGO_TARGET_TMPDIR`) — артефакты в репозиторий не попадают.
* **Машинный манифест**: `capabilities.docs_ai: true` (19 полей),
  `unsupported.ai_commands: []` (пустой); `spec_version` 4 и
  `report_schema_version` 3 не менялись; `--dump-spec` 38 039 Б, sha256
  `51f4744b…` (в `e2e_stage55`/`e2e_stage58`); новые значения отражены в
  `SPEC.md` §10/§10.1/§10.3/§10.7 и `docs/ai/capabilities.json`.
* **Промпт и `AGENTS.md`**: раздел «Системный промпт для агента» в
  `docs/ai/README.md` (шаги §18, источники истины, запреты ISA);
  `AGENTS.md` — исправлена устаревшая шапка (реализованные 46–53, ссылки на
  `docs/ai/README.md` и `generation-guide.md`), убраны устаревшие «171
  операция» и «10 шагов» CI; сохранены обязательные для тестов маркеры.
* **Тесты**: `tests/e2e_stage53.rs` — 9 тестов (`ai_catalog_complete`,
  `ai_docs_generator_detects_drift`, `ai_examples_all_execute`,
  `ai_docs_match_compiler`, `compact_prompt_and_agents_consistent`,
  `acceptance_scenario_arch18_cli` (12 шагов §18),
  `ai_functions_are_opt_in`, `stage_closed_in_docs`,
  `release_version_is_v3_1_0`); пинящие тесты обновлены осознанно
  (`e2e_stage46/47/48/50/51/52/55/58`, `docs/ci.md`/README/`docs/README.md`
  счётчики); всего **559 тестов, 73 suites** (504 интеграционных + 55 unit),
  67 тест-файлов; `src` — 46 файлов, 31 490 строк.
* **Производительность**: AI-функции opt-in (пайплайн компиляции не менялся);
  медиана компиляции старым (`3305960`) / новым бинарником (`taskset -c 0`,
  7–11 прогонов): `examples/02_while_sum.sl` 6.9→6.7 мс,
  `projects/mlp_engine/mlp_engine.sl` 26.82→27.06 мс (+0.9 %, разброс
  26.2–31.8 мс), `.asm` побайтово идентичен (sha256 `a2c910f1…`), `--dump-spec`
  детерминирован; AI-команды артефактов не создают.
* **Релиз v3.1.0** (minor: аддитивные возможности, контракты совместимы):
  версия синхронно в `Cargo.toml`, `Cargo.lock`, `-h`, заголовке README,
  `mcp/sandy-mcp --version`, `--dump-spec.compiler_version`, документации
  MCP; аннотированный тег `v3.1.0` на релизном коммите `8cbd22f`, `master` и
  тег запушены; GitHub Actions run 51922685458 (`master`) и run 51922688358
  (тег `v3.1.0`) — success.
* **Документация этапа**: `ROADMAP-AI.md` (все пункты этапа 53 `[x]`, карта
  46–53 выполнена, следующий — внеочередной этап 54), `docs/plans/README.md`,
  `docs/audit-stage-46.md` (журнал: `A46-08` закрыт в этапе 53,
  `A46-10`/`A46-12` — в объёме машинных контрактов и приёмки),
  `docs/results.md`, `docs/ci.md`, `docs/README.md`, README, `STATUS.md`
  (`scripts/status.py --write`); `AGENTS.md` и `SPEC.md` — по фактам; `GG.md`
  не коммитился.
