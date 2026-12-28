# Планы развития SandyLang

Здесь хранятся технические задания завершённых этапов. Дорожная карта
[этапов 36–45](ROADMAP.md), составленная по [PLANS.txt](PLANS.txt), выполнена.
Дальнейшее развитие запланировано новой дорожной картой
[`ROADMAP-AI.md`](ROADMAP-AI.md) — этапы **46–53** по [`ARCH.md`](../../ARCH.md):
аудит AI-native соответствия, полная машиночитаемая спецификация, контекстная
помощь, структурированные диагностики/исправления, верификация и безопасность
недоверенного ввода, объяснимость оптимизаций, MCP-интеграция и `docs/ai/*`
с итоговой приёмкой; этапы **46–53 завершены** (этап 53 — [`stage-53.md`](stage-53.md),
завершён 26.12.2026, релиз v3.1.0), дорожная карта AI-native выполнена;
этап **54** завершён 26.12.2026 (E54-01…E54-08); этап **61** (план —
[`stage-61.md`](stage-61.md)) **завершён 27.12.2026**: E61-01…E61-05 закрыты —
liveness и Live Intervals на IR (`src/ir/liveness.rs`), регистровые пулы и
клобберы (`src/target/`, `abi.rs`, `spec_version` 4 → 5 с ключом `registers`),
Linear Scan со spill и hole-aware интервалами (`src/backend/x86_64/regalloc.rs`),
эмиттер `emit_ra.rs` по `RegAllocMap` и удаление старого механизма кодогена
(`CAP_SCHEDULE`/продвижение слотов/LIFO-скретч-пул; `E_CODEGEN` исключён из
публичного каталога — 22 кода / 18 `kind`), 624 теста, `check.py` 7/7,
`sldiff` L1–L6 900/900, `--dump-spec` 38 792 Б sha256 `c4dda67d…`, сводный
sha256 29 `.asm` `0c9e1d40…`. Утверждённая 27.12.2026 дорожная карта развития
этапов 62–67 — [`ROADMAP-NEXT.md`](ROADMAP-NEXT.md) (62 — скалярные оптимизации IR
и конвейер пасов, 63 — честный судья `opt-loop`, 64 — бенчмарки/perf-гейт, 65 —
алиасинг/векторизация по спросу, 66 — фаззинг и надёжность, 67 — опциональный DX);
этап **62** завершён 27.12.2026 (план — [`stage-62.md`](stage-62.md),
E62-00…E62-05; итоги — [`../results.md`](../results.md)): единый явный
конвейер 10 IR-проходов и `--opt-disable`, `constant_folding`,
`algebraic_simplification`, `copy_propagation`, `dead_code_elimination`,
`sldiff --extra-variant`, 700 тестов, pass-differential и `diff-fuzz` — 0
расхождений, `check.py` 7/7; этап 62 запушен в `origin/master`, GitHub Actions
`success` (run `52103320632` и `52103645915`); этап **63** завершён 28.12.2026
(план — [`stage-63.md`](stage-63.md); парный `slcmp`, схема 2 `opt-loop` и
драйвер `opt-driver.sh`, 732 теста; пуш этапа 63 — после решения пользователя);
этап **64** **завершён 28.12.2026** (план — [`stage-64.md`](stage-64.md);
extended suite `x1–x9` × 5, дополнительные события `perf`, устойчивый к шуму
extended-гейт, 738 тестов / 78 suites, core 7/7 и extended `PASS`; репозиторный
extended baseline не создавался, пуш — после согласия пользователя); следующий
по `ROADMAP-NEXT.md` — этап **65** (план ещё не заведён). Порядок
`62 → 63 → 64 → 65`, 66 можно ставить сразу после 62. Нумерация: этап 60 по
[`../architecture/multi-target-design.md`](../architecture/multi-target-design.md)
остаётся за ARM64/NEON.
Этап **59 «Разделение документации и универсальные `vec.*` операции» завершён
25.12.2026** (план — [`stage-59.md`](stage-59.md)): **E59-01 (59а) закрыт
25.12.2026** — `SPEC.md` разделён на три контракта: язык (`SPEC.md`), цель
([`docs/spec/target-sandybridge.md`](../spec/target-sandybridge.md)) и
платформа ([`docs/spec/platform-linux-x86_64.md`](../spec/platform-linux-x86_64.md));
нумерация и ссылки `SPEC.md §N` сохранены, `e2e_stage47` сверяет лимиты и
запреты с суммой контрактов, добавлены 8 тестов `e2e_stage59`. **E59-02 (59б)
закрыт 25.12.2026** — принят
[ADR-001](../architecture/adr-001-vec-types-and-128bit-target.md) (`vec8f`/
`vec4d` на 128-битном target легализуются расщеплением, а не запрещаются) и
реализованы переносимые операции слоя 1 `vec.add`/`vec.mul`/`vec.load`/
`vec.store`/`vec.splat` (`src/vec.rs`): вывод `T` по операнду/контексту в
`sema`, `simd::eval_vec`, `interp::eval_hint`, IR/верификатор/lowering без
копий на Sandy Bridge, `--dump-spec` схема 4 (`operations` 176), `context`,
`slgen` L4; слой 2 `sse.*`/`avx.*`/`aes.*`/`sse4.crc32c` сохранён, golden
`.asm` прежних программ не изменён; 519 тестов, 70 suites.

Этап **58 «Typed IR и перенос оптимизаций» завершён 25.12.2026** (план —
[`stage-58.md`](stage-58.md), RFC — [`../architecture/multi-target-design.md`](../architecture/multi-target-design.md),
§3): подэтапы E58-01…E58-07; E58-01 — ядро `src/ir/` (`types.rs`/`inst.rs`/
`block.rs`/`builder.rs`/`verify.rs`/`dump.rs`): AST→IR, верификатор, сборка
и проверка IR в конвейере; E58-02 — понижение IR → NASM
(`src/backend/x86_64/lower.rs`); E58-03 — IR-проходы `src/ir/opt.rs`
(`vec_swap`/`mul_scale`/`left_spine_only`/`cmov_rombus`/`zero_add_arms`,
`Rvalue::Select`/`MulAddConst`, подъём инвариантов цикла); E58-04 — IR-инлайн
`src/ir/inline.rs`; E58-05 — векторизация на IR (`src/ir/loops.rs` +
`src/ir/plan.rs` + lowering, `--opt-report` через `ir::loops::analyze`);
E58-06 — текстовые пепхолы помечены AST-only по замеру (`b1_int` 400 834 919 →
493 983 661 тактов, IR-прототип выигрыша не дал); **E58-07 (закрыт
25.12.2026)** — IR-путь по умолчанию, удалены AST-кодоген и AST-оптимизации
(`src/inline.rs`, `src/vectorize.rs`, `peephole.rs`, флаг `--ir`); 498
тестов, 68 suites, все 7 бенчмарков `bench/vs_c` в допуске. До этого:
Этап **57 «Optimization Report и измерительный контур для LLM» завершён
24.12.2026** (план — [`stage-57.md`](stage-57.md): `sandyc <файл.sl> --llm
--opt-report` — схема 1 `kind: "optimization_report"` (`src/optreport.rs`,
`strategy` `avx_256`/`masked`/`reduction`/`scalar`, `estimated_speedup: null`,
артефактов нет), `capabilities.opt_report: true` (19 полей, `--dump-spec`
37 389 Б `89ee73d8…`), `scripts/opt-loop.sh` + `scripts/opt_loop.py` (гейты
verify/sldiff/outputs, медиана `taskset` × 7, порог 2 %, JSON
`optimization_loop`), `docs/optimization-loop.md`; 8 тестов
`tests/e2e_stage57.rs` + 2 unit-теста; всего **454 теста, 67 suites**,
`src_files` 34).
Этап **56 «Backend trait, `backend/x86_64` и платформенный слой» завершён
24.12.2026** (план — [`stage-56.md`](stage-56.md): трейт
`sandyc::backend::Backend` (`name`/`target`/`emit`, `Artifact`, `EmitOptions`,
`active()`), кодогенератор перенесён 1:1 в `src/backend/x86_64/` с выделением
`abi.rs`/`registers.rs`/`runtime.rs`/`peephole.rs`, `src/codegen.rs` —
совместимый реэкспорт, тулчейн — в `src/platform/linux_x86_64.rs` (`ToolRun`,
`assemble`, `link`); `--dump-spec` побайтово `8a546eb9…`, `.asm` 29 исходников
совпал с baseline; 8 тестов `tests/e2e_stage56.rs`; всего **444 теста,
66 suites**, `src_files` 33).
Этап **55 «Target Description: единый источник истины о цели сборки» завершён
24.12.2026** (план — [`stage-55.md`](stage-55.md), RFC —
[`docs/architecture/multi-target-design.md`](../architecture/multi-target-design.md):
новый `src/target/` с `TargetDescription`, профилем `sandybridge`, `active()` и
регистровыми пулами; кодоген, `spec`, `context`, `sema`, диагностика,
`suggestions`, `simd` и справка читают профиль; `--dump-spec` побайтово
`8a546eb9…` (37 371 Б), `.asm` 29 исходников совпал с baseline; тест-страж
`tests/e2e_stage55.rs` (8 тестов) и unit-тесты модуля (3); всего **436 тестов,
65 suites**, `src_files` 24).
Этап **50 «Верификация программ и безопасность недоверенного ввода» завершён
23.12.2026** (план — [`stage-50.md`](stage-50.md): `sandyc --llm --verify
[--allow-exec]` — отчёт верификации схемы 1 (`kind:"verification"`), сравнение
модели L1–L5 с нативным ELF по stdout/stderr/exit_status, политика исполнения
по умолчанию запретительная, лимиты 2 МиБ входа/таймаутов/памяти/вывода
модели и ELF, приватные временные каталоги и безопасный repro; новый общий
движок `src/verify.rs` и `src/limits.rs`, `sldiff` переиспользует общие
примитивы; закрывает `A46-03`, `A46-04`; 425 тестов, 64 suites).
Этап **54 «Эргономика разработки на SandyLang: диагностика границ, регистры,
модули и стандартные средства» — в работе (E54-01 закрыт 23.12.2026,
E54-02…E54-08 закрыты 26.12.2026; этап завершён)**, заведён 23.12.2026 по итогам проекта
`snake_10x10_ai` (план — [`stage-54.md`](stage-54.md): информативный
`--bounds-check` PANIC с адресом/размером/сайтом/`tid`, спилинг и liveness
вместо фатального `scratch_exhausted`, области видимости веток и устранение
каскада `UNKNOWN_NAME`, `const`, `import` с общим загрузчиком модулей,
`lib/std.sl`, f32-литералы и документация ловушек `alloc_aligned` в потоке и
`(if c a b)`; реестр `E54-01…E54-08`; вне очереди 46–53, `Первый следующий
этап` остаётся **50**).
Этап **49 «Расширенные диагностики и структурированные исправления» завершён
23.12.2026** (план — [`stage-49.md`](stage-49.md): схема отчёта 3
(`report_schema_version` 3, `suggestions` из `kind`/`description`/`safe`/
`certainty`/`example`, 21 вид `SuggestionKind`), полные `details` для всех
23 кодов, устранение каскадов в sema/parser, новый `src/suggestions.rs`;
`--dump-spec` сохранил структуру (`spec_version` 3, 37 145 Б, sha256
`f1a68f04…`); закрыт `A46-05`, частично `A46-10`; 7 новых тестов
`e2e_stage49`, всего 394 теста, 61 suite; кодоген не менялся).
Этап **48 «Контекстная помощь для LLM» завершён 23.12.2026**
(план — [`stage-48.md`](stage-48.md): `--llm --context [<файл.sl>]
[--token-budget N]` схемы 1 (глобальный и локальный контекст, 12 разделов,
5 проверяемых примеров, бюджет токенов `ceil(len/4)` с детерминированным
усечением) и `--dump-capabilities` схемы 1; `--dump-spec` схемы 3 сохранил
структуру, изменив `capabilities.context`/`dump_capabilities` и
`unsupported.ai_commands`; закрыты `A46-02`, `A46-09`, частично `A46-10`;
новый `src/context.rs`, 7 новых тестов `e2e_stage48`, всего 384 теста,
60 suites; кодоген не менялся).
Этап **47 «Полная машиночитаемая спецификация языка» завершён 22.12.2026**
(план — [`stage-47.md`](stage-47.md): `--dump-spec` схемы 3 (`spec_version`
3, `report_schema_version` 2; 12 ключей схемы 2 + `grammar`/`semantics`/
`memory`/`limits`/`vectorization`/`unsupported`/`capabilities`,
`operations[].category`, `diagnostic_catalog[].stages`); `--llm --dump-spec`
разрешён; закрыты `A46-01`, `A46-11`, частично `A46-09`/`A46-10`; 5 новых
тестов `e2e_stage47`, всего 377 тестов, 59 suites; кодоген не менялся).
Этап **46 «Аудит AI-native соответствия и реестр пробелов» завершён
22.12.2026** (план — [`stage-46.md`](stage-46.md), отчёт —
[`audit-stage-46.md`](../audit-stage-46.md): baseline `v3.0.0` — `CI OK`,
368 passed/57 suites, 40/40 сборок, ELF/ISA 0, детерминизм, `sldiff` L1–L6,
`check.py` 7/7, `--dump-spec` 20 643 Б sha256 `2661a756…`, 27 `.asm` sha256
`96772997…`; реестр `A46-01…A46-12` — 4 P1, 6 P2, 2 P3; политика схем
2 → 3 и последовательность 47–53; кодоген, ABI и JSON-схемы не менялись;
3 новых теста `e2e_stage46`, всего 371 тест, 58 suites).
Этап **45 «Документация, статус и контрольный релиз» завершён 22.12.2026**
(план — [`stage-45.md`](stage-45.md): аудит и синхронизация README/SPEC/
`docs/ci.md`/исторических отчётов и закрытие `A36-09`, новый `STATUS.md` с
генерируемыми блоками и `scripts/status.py --check` в CI, полный чистый
прогон и контрольный релиз `v3.0.0` с аннотированным тегом; кодоген, ABI и
JSON-схемы не менялись; 5 новых тестов `e2e_stage45`, всего 368 тестов,
57 suites, `CI OK`). Следующая очередь работ — в [`STATUS.md`](../../STATUS.md)
(«Ближайшие приоритеты»), этапы 46+ будут заведены отдельными планами.
Этап **44 «Стабилизация интерфейса для LLM» завершён 22.12.2026**
(план — [`stage-44.md`](stage-44.md): схема отчёта v2 с
`kind`/`severity`/`details`/`recommendation`, флаг `--llm`, справка в stdout с
кодом 0, манифест `--dump-spec` v2 с `diagnostic_catalog` и
`optimization_catalog`; кодоген и автовекторизация не менялись; 6 новых
тестов `e2e_stage44`, всего 363 теста, 56 suites, `CI OK`).
Этап **43 «Надёжность и объяснимость автовекторизации» завершён 21.12.2026**
(план — [`stage-43.md`](stage-43.md); аудит — 
[`audit-stage-43.md`](../audit-stage-43.md): пункт 1 — спекулятивные загрузки
в условных ветвях (`conditional_load`) и условная редукция с лишними
операциями; пункт 2 — знак нуля редукций (`-0.0`/`blendv`), `affine`-умножение
инвариантов, hoist trap-конверсий и инвариантных загрузок; пункт 3 —
differential testing: L6-генератор масок/редукций/хвостов/алиасов/границ N,
вариант `no-vec-reduce` и 6 вариантов `sldiff`, целевые прогоны и мутационная
проверка на `e1d411a`; пункт 4 — категории причин
`applied`/`unsafe`/`unsupported`/`not_implemented`, точный `span` операции и
`loop_span` while, коды `not_implemented_*`; пункт 5 — новых преобразований
нет, набор `applied_*` заморожен тестом; 17 регрессий + 3 теста диагностики,
354 теста, 55 suites, `CI OK`, `run_all.py` 226.1 с — `check.py` в допуске).
Этап **42 «Качество машинного кода для Sandy Bridge»** завершён 21.12.2026
(план — [`stage-42.md`](stage-42.md): оптимизации O1–O4 — граница цикла,
складка загрузок, cast/extract без 256-битных копий, нулевой вектор цикла;
b4/b5 на паритете с `gcc -O2 -march=sandybridge`, b2 −10.3 % инструкций;
O5/b3 — зафиксированный отрицательный результат). Этап 41 «Единая
benchmark-инфраструктура» завершён 21.12.2026.

| Этап | Тема | Статус |
|---|---|---|
| [26](stage-26-readme.md) | Актуализация README и каталога проектов | Завершён |
| [27](stage-27-nbody.md) | N-Body: `vec4d`, четыре потока и видео | Завершён |
| [30](stage-30.md) | Оптимизация кодогенерации под Sandy Bridge | Завершён |
| [31](stage-31.md) | Автовекторизация элемент-wise циклов | Завершён |
| [32](stage-32.md) | Векторные редукции и ветвления через маски | Завершён |
| [33](stage-33.md) | Автоинлайнинг и оптимизация ветвистых циклов | Завершён |
| [34](stage-34.md) | Машинный интерфейс компилятора для LLM | Завершён; объём уточнён в этапе 35 |
| [35](stage-35.md) | JSON-диагностика, манифест и обратная связь автовекторизации | Завершён |
| [36](stage-36.md) | Актуальный аудит и приоритизированный реестр проблем | Завершён |
| [37](stage-37.md) | Корректность кодогенератора, регистров и ABI (`A36-01…04`) | Завершён |
| [38](stage-38.md) | Память, атомарные операции и многопоточность | Завершён |
| [39](stage-39.md) | Эталонная модель и differential testing | Завершён |
| [40](stage-40.md) | CI и воспроизводимость | Завершён; 326 тестов, закрыт A36-08 |
| [41](stage-41.md) | Единая benchmark-инфраструктура | Завершён; 329 тестов, закрыт A36-10 |
| [42](stage-42.md) | Качество машинного кода для Sandy Bridge | Завершён; 334 теста, b4/b5 паритет с gcc |
| [43](stage-43.md) | Надёжность и объяснимость автовекторизации | Завершён 21.12.2026; 354 теста, 55 suites |
| [44](stage-44.md) | Стабилизация интерфейса для LLM | Завершён 22.12.2026; 363 теста, 56 suites |
| [45](stage-45.md) | Документация, статус и контрольный релиз | Завершён 22.12.2026; 368 тестов, 57 suites, релиз v3.0.0 |
| [46](stage-46.md) | Аудит AI-native соответствия и реестр пробелов | Завершён 22.12.2026; 371 тест, 58 suites, `A46-01…A46-12` |
| [47](stage-47.md) | Полная машиночитаемая спецификация языка | Завершён 22.12.2026; 377 тестов, 59 suites, `spec_version` 3 |
| [48](stage-48.md) | Контекстная помощь для LLM | Завершён 23.12.2026; 384 теста, 60 suites, схемы 1 |
| [49](stage-49.md) | Расширенные диагностики и структурированные исправления | Завершён 23.12.2026; 394 теста, 61 suite, схема отчёта 3 |
| [50](stage-50.md) | Верификация программ и безопасность недоверенного ввода | Завершён 23.12.2026; отчёт верификации схемы 1, `src/verify.rs`/`src/limits.rs`, 425 тестов |
| [51](stage-51.md) | Объяснимость оптимизаций | Завершён 26.12.2026; `--llm --explain` (схема 1), 8 видов/12 причин/6 ограничений, 7 проходов, SPEC §10.6, 539 тестов, 71 suites (E51-01…E51-05) |
| [52](stage-52.md) | MCP-сервер и интеграция с агентами | Завершён 26.12.2026; `mcp/sandy-mcp` (JSON-RPC 2.0 stdio), 6 инструментов поверх CLI (`dump_spec`/`context`/`check`/`compile`/`verify`/`explain`), SPEC §10.7, `docs/ai/agent-integration.md`, 550 тестов, 72 suites (E52-01…E52-04) |
| [53](stage-53.md) | Документация `docs/ai/*`, компактный промпт и итоговая приёмка | Завершён 26.12.2026; каталог `docs/ai/*` (10 документов + `examples/`), генерируемые `language-spec.json`/`capabilities.json`, 7+4 примера, компактный промпт, автоприёмка ARCH.md §18, 559 тестов, 73 suites, релиз v3.1.0 (E53-01…E53-08) |
| [54](stage-54.md) | Эргономика разработки: диагностика границ, регистры, const/import, stdlib, f32-литералы | В работе (E54-01 закрыт 23.12.2026, E54-02…E54-08 закрыты 26.12.2026), завершён; вне очереди 46–53 |
| [55](stage-55.md) | Target Description: единый источник истины о цели сборки | Завершён 24.12.2026; `src/target/`, 436 тестов, 65 suites, `--dump-spec` и `.asm` побайтово |
| [56](stage-56.md) | Backend trait, `backend/x86_64` и платформенный слой | Завершён 24.12.2026; `src/backend/`, `src/platform/`, 444 теста, 66 suites, `.asm`/`--dump-spec` побайтово |
| [57](stage-57.md) | Optimization Report и измерительный контур для LLM | Завершён 24.12.2026; `--llm --opt-report` (схема 1), `scripts/opt-loop.sh`, `docs/optimization-loop.md`, 454 теста, 67 suites |
| [58](stage-58.md) | Typed IR и перенос оптимизаций | Завершён 25.12.2026; IR-путь единственный и по умолчанию (`src/ir/` + `lower.rs`), AST-кодоген/AST-оптимизации/флаг `--ir` удалены; 498 тестов, 68 suites |
| [59](stage-59.md) | Разделение документации и универсальные `vec.*` операции | Завершён 25.12.2026; три контракта `SPEC.md`, ADR-001 и переносимые `vec.*`, схема 4, 519 тестов, 70 suites (E59-01 и E59-02) |
| [61](stage-61.md) | Глобальный аллокатор регистров (Linear Scan) вместо продвижения слотов | Завершён 27.12.2026; E61-01…E61-05: `src/ir/liveness.rs`, пулы caller/callee-saved и клобберы, `src/backend/x86_64/regalloc.rs` (Linear Scan + spill), `emit_ra.rs` по `RegAllocMap`, удаление `CAP_SCHEDULE`/промоции/LIFO-скретч-пула; 624 теста, `--dump-spec` схема 5 (38 792 Б), `check.py` 7/7, `sldiff` 900/900; этап 60 — ARM64 по RFC |
| [62](stage-62.md) | Скалярные оптимизации IR и единый явный конвейер пасов | Завершён 27.12.2026; E62-00…E62-05: гигиена доков и perf-гейта, явный конвейер 10 IR-проходов и `--opt-disable`, `constant_folding`, `algebraic_simplification`, `copy_propagation`, `dead_code_elimination`, `sldiff --extra-variant`, 700 тестов, pass-differential и `diff-fuzz` — 0 расхождений, bench 7/7; дорожная карта [`ROADMAP-NEXT.md`](ROADMAP-NEXT.md) (этапы 62–67) |
| [63](stage-63.md) | Надёжный контур сравнения и отбора кандидатов для LLM (`opt-loop`) | Завершён 28.12.2026; E63-01…E63-04: бинарник `slcmp` (`pair_compare` схема 1: `argv`/`stdin`/кейсы, повторяемость baseline, статический и фактический `nondeterministic`, `full_equivalence: false`) и `run_elf_io_limited`, схема 2 `opt-loop` с парным гейтом `slcmp` и шумовым замером (`--compiler-sldiff` опционально), драйвер `opt-driver.sh` (бюджеты, sha256-дедуп, единый корпус входов, защита от подмены отчёта), 732 теста (590 интегр. + 142 unit) / 77 suites, `check.py`/`run_all.py` 7/7 в допуске, кодоген/`--dump-spec` без изменений; локально закоммичено, пуш — после решения пользователя |
| [64](stage-64.md) | Расширенные бенчмарки и честный perf-гейт | Завершён 28.12.2026; E64-01…E64-03: extended `x1–x9` × 5 вариантов, доп. события `branch-misses`/`cache-misses`/`page-faults`, noise-aware extended-гейт (`INCONCLUSIVE`/2 при шуме выше порога, baseline spread >10% отклоняется), 738 тестов / 78 suites, core 7/7, extended run 199.7 с — `PASS`; репозиторный extended baseline не создавался, пуш — после согласия пользователя |

Новые этапы добавляются по шаблону имени `stage-N.md` и регистрируются в этой
таблице. Фактические результаты записываются в [`docs/results.md`](../results.md).
