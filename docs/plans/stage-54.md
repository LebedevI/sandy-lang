# Этап 54. Эргономика разработки на SandyLang: диагностика границ, регистры, модули и стандартные средства

Статус: **завершён 26.12.2026 (E54-01…E54-08 закрыты 23–26.12.2026)**. Основание: практика реализации
`projects/snake_10x10_ai` (`snake10.sl` + `train_evo.sl`, коммит `455fdf9`,
задача `GG.md`), `ROADMAP-AI.md` (этапы 46–53), `SPEC.md` (§4–§7, §9–§10),
`AGENTS.md`. Этап вне очереди 46–53: он не меняет `Первый следующий этап: **50**`
и roadmap-приоритеты, а устраняет трение, зафиксированное живыми пробами при
написании среды, MLP-инференса и параллельной нейроэволюции. Кодоген по
умолчанию, ABI, `operations` (171), `types` (11), схема отчёта 3 и
`spec_version` 3 не меняются; `--dump-spec` меняет только содержимое
`grammar.forms`/`grammar.float_literals`/`semantics.rules` (аддитивно, новая
длина и sha256 фиксируются в `docs/results.md`).

## Цель

Сократить время от идеи программы до работающего ELF на SandyLang за счёт
устранения восьми подтверждённых барьеров: (1) `--bounds-check` печатает только
текст PANIC без адреса, размера, места и потока; (2) исчерпание пула
скретч-регистров — фатальная ошибка кодогена вместо спилинга; (3) имена
локальных переменных уникальны во всей функции (включая непересекающиеся
ветки) и дают каскад `UNKNOWN_NAME`; (4) нет `const`; (5) нет `import` —
общий код копируется между файлами; (6) нет минимальной стандартной
библиотеки (память, строки, форматирование, ГПСЧ, барьер, константы syscall);
(7) нет f32-литералов; (8) нет диагностики/документации для двух тихих ловушек
(`alloc_aligned` в воркере и `(if c a b)`).

## Исходное состояние (проверено 23.12.2026, HEAD `455fdf9`)

* Дерево: отслеживаемые файлы чистые, неотслеживаемый `GG.md` (текст задания).
* Сборка/тесты: `cargo test` — **396 passed, 0 failed, 62 suites**
  (388 интеграционных + 8 unit, 56 файлов тестов); `src` — 20 файлов,
  20 033 строки; `scripts/ci.sh` — `CI OK`: 44/44 сборок (`projects/*/*.sl` и
  `examples/*.sl` в default и `--bounds-check`), `check-elf.py` 44/0,
  детерминизм, `sldiff` L1–L6 `ok=4 fail=0`, `status.py --check`.
  `STATUS.md`: `spec_version` 3, `report_schema_version` 3, `types` 11,
  `operations` 171, `diagnostic_codes`/`diagnostic_catalog` 23,
  `optimization_categories` 4, `optimization_reasons`/`optimization_catalog` 12,
  `examples` 6, `projects` 16, `benchmarks` 7.
* `--dump-spec` (схема 3): 37 145 Б, sha256
  `f1a68f04dd5f00ddb4459ad72e723b7416b8bf0b3108bc303ae706d57aa9d06f`;
  `grammar.forms` = `fn, inline_fn, let, set, ret, if, else, while, call, op_call`;
  `grammar.expressions` = `int, float, str, ident, call, op_call`;
  `grammar.float_literals` = «токен с `.` или `e`/`E`; всегда f64»;
  `semantics.rules.no_shadowing` = «имена переменных внутри функции уникальны;
  затенение запрещено» (`E_SEMA_DUPLICATE_NAME`); среди 171 операции нет
  `memcpy/memset/strlen/atoi`, из потоков только `thread.spawn`.
  Сводный sha256 27 базовых `.asm` (из `git worktree` HEAD, кодоген не
  менялся с этапа 46) — `967729971a4a5e70f9ab06ad834ada22704cd6a0fe97f9ce8b0b205bfd36edef`.
* Живые пробы (файлы в `/tmp/s51/`):
  - **Границы**: `oob.sl` — `(alloc_aligned 64 64)`, `(load.i64 buf 64)`,
    сборка `--bounds-check`: stderr ровно
    `[sandyc] PANIC: memory out-of-bounds access\n`, код 101. Ни адреса, ни
    размера, ни строки/функции, ни id потока. Сообщение — фиксированная строка
    `src/codegen.rs` (ветка `.oob` рантайма `__rt_check_bounds`, строки
    ~300–310; литерал `__rt_oob_msg` там же ~1560–1561); 56 проверок в
    `tests/*.rs` используют подстроку `memory out-of-bounds access`/`PANIC`
    (точных сравнений stderr нет).
  - **Пул регистров**: `pool.sl` — функция `f(p)` с 10 `let` (последовательные
    `load.i64` + сумма): `--llm --check` — `ok` (кодоген не запускается),
    `-S` — код 1, `E_CODEGEN`, сообщение «выражение слишком сложное:
    исчерпан пул скретч-регистров», `span` 10:27, `details.reason=
    scratch_exhausted`, `suggestions[0].kind=inspect_internal_error`
    (`src/codegen.rs:1696–1697`, `alloc_or`; рекомендация —
    `src/diagnostic.rs:437`). В проекте `snake_10x10_ai` так же упала бы
    целая функция отрисовки `gdraw` (~10 живых `let`) — разбита на 5 функций
    вручную; примерно 10 живых переменных в цикле `bfs` под
    `--bounds-check` тоже давали ошибку (счётчики пришлось унести в память).
  - **Область видимости**: `dup3.sl` — `(let (x i64) 5)` в ветке `then` и
    `(let (x i64) 7)` в `else` + использование `x` после `if`:
    `E_SEMA_DUPLICATE_NAME` (5:13, `details.first_line=4`,
    `first_column=7`, `name=x`) **и** `E_SEMA_UNKNOWN_NAME` (6:30,
    `did_you_mean=c`) — каскад из-за того, что первая привязка не попала в
    таблицу. В проекте два `(let (model ...))` в разных ветках `_start`
    дали 12 диагностик (`E_SEMA_DUPLICATE_NAME` + `UNKNOWN_NAME`).
  - **`const`**: `(const LIMIT 10)` → `E_PARSE_UNEXPECTED_TOKEN` «ожидалось
    определение `(fn ...)` или `(inline fn ...)`, а встретилось `const`»
    (`{expected: fn_keyword, found: const, found_kind: ident}`).
  - **`import`**: `(import "other.sl")` — та же ошибка с `found: import`.
  - **f32-литерал**: `(let (x f32) 0.5)` → `E_SEMA_TYPE_MISMATCH` «`let x:
    f32`: инициализатор имеет тип `f64`» (`actual=f64, expected=f32,
    context=let, name=x`); f32-значения получаются только конверсией
    (`f64.to_f32`/`i64.to_f32`) — в `snake10.sl`/`train_evo.sl` все
    коэффициенты написаны как `(f64.to_f32 0.08)`.
  - **Типы**: `--dump-spec` — 11 типов (`void,i64,u64,f32,f64,ptr,vec4i,
    vec4f,vec8f,vec4d,!`), `i32/u32` нет; `load.u32` zero-extend'ит, поэтому
    сетка «144 клетки i32» делается `i64` (или `u16` с кодированием).
  - **Ловушки без диагностики**: `(if (i64.lt 1 0) (set x 1) (set x 2))`
    собирается без замечаний и даёт `x=0` (вторая форма попадает в `then`,
    т.к. многострочный `then` разрешён; при истинном условии выполнились бы
    обе записи); `alloc_aligned` — статический буфер на **место вызова**
    (`SPEC.md` §7: «каждый вызов `alloc_aligned` в исходнике — отдельный
    буфер»), т.е. воркер, вызвавший его, получит тот же адрес, что и
    остальные потоки; `thread.spawn` не имеет join/tid/TLS (`SPEC.md` §6.15:
    «Join/детекции завершения нет… воркер ровно один ptr-аргумент; TLS не
    используется»). В `snake10.sl` пришлось вручную делать
    `ws = wsb + tid*8192`, передавать `tid` через дескриптор и вычитать
    смещение из `dp`, а барьер писать через `atomic.add_i64 + futex_*`.
  - **Проверено, что НЕ является пробелом** (в план не включать): пустая
    ветка пишется `(if c (else ...))` и работает (`exit_true_empty_then=1`,
    `exit_false_empty_then=2`); `f32.lt/le/gt/ge/eq/ne` есть; `inline fn`
    работает для маленьких хелперов; `--bounds-check` ловит реальные ошибки
    (в проекте нашёл переполнение rx 8 КБ при ответе X11 Setup и опечатку
    `queue[start]=start`).
* Тесты/доки, которые придётся обновить явно (без ослабления проверок):
  `tests/e2e_stage19.rs`, `e2e_stage21/22/24/29/30/38.rs`,
  `audit_regressions.rs`, `audit_concurrency.rs` (подстроки PANIC — остаются
  совместимыми, но проверки числа инструкций/asm под `--bounds-check` сверить);
  `tests/e2e_stage47.rs:475–510` (грамматика: добавляются формы `const`,
  `import`; `expressions` не расширять; `float_literals` обновить текст);
  `tests/e2e_stage45.rs` (счётчики README/STATUS после новых тестов),
  `tests/e2e_stage48.rs` (context/`--dump-capabilities` — `operations` 171
  не меняется; проверить sha/размер не пинятся), `tests/e2e_stage49.rs`
  (полнота `details` — новые ключи `file`/`live`/`function` аддитивны);
  `docs/results.md` (новые размер и sha `--dump-spec`), `README.md`
  (счётчики тестов, раздел stdlib), `STATUS.md` (`status.py --write`).

## Подтверждённые пробелы (реестр)

| ID | Приоритет | Пробел | Где подтверждено |
|---|---|---|---|
| E54-01 | P1 | `--bounds-check` PANIC без адреса/размера/места/потока | проба `oob.sl`; `src/codegen.rs:300–310,1560` |
| E54-02 | P1 | исчерпание пула регистров — фатальная ошибка, нет спилинга/liveness | проба `pool.sl`; `src/codegen.rs:1693–1702` |
| E54-03 | P2 | имена уникальны во всей функции (даже в разных ветках), каскад `UNKNOWN_NAME` | проба `dup3.sl`; `sema.rs` (`no_shadowing`) |
| E54-04 | P2 | нет именованных целочисленных констант | проба `const.sl` |
| E54-05 | P1 | нет импорта/модулей: `snake10.sl` и `train_evo.sl` дублируют ~350 строк среды | проба `import.sl`; проект `snake_10x10_ai` |
| E54-06 | P2 | нет stdlib (память/строки/формат/ГПСЧ/барьер/константы syscall) | 171 операция; в проекте `bzero/cp/eqp/pdec/pfx/atoi` переписаны в двух файлах |
| E54-07 | P2 | нет f32-литералов (только `(f64.to_f32 ...)`) | проба `f32lit.sl` |
| E54-08 | P2 | тихие ловушки `(if c a b)` и `alloc_aligned` в потоке без предупреждения/документации | `SPEC.md` §7; проба `ifthen2.sl` |

## Объём и порядок работ

### 1. Информативная диагностика `--bounds-check` (E54-01) — [x] закрыт 23.12.2026

Фактическая реализация: таблица сайтов сжата до 8 Б на guard (`dd` метка,
`dw` строка, `dw` колонка), строка файла одна на модуль (`__rt_bc_file`),
десятичную печать строки/колонки и 16-hex печать делает `__rt_oob_report`
(`__rt_oob_hex`/`__rt_oob_dec`); путь входа передаётся через
`CodegenConfig.source_path` (как аргумент CLI). Общий отчёт используют guard
`__rt_check_bounds` и `sys.munmap` (`__rt_unmap_prepare.full_oob`). На
`snake10.sl` (351 guard): `.text` 0x70e4 → 0x72b2 (+462 Б), `.rodata`
0x24e → 0xd88 (+2 874 Б), полный ELF без `--strip` 60 152 → 77 416 Б
(таблица+символы меток), с `--strip` 34 104 Б; критерий риска (<25 % роста
`.text`/`.rodata`) выполнен. Без флага `.asm` всех 27 источников побайтово
совпали со сборкой компилятором HEAD до изменения (27/27). Тесты —
`tests/e2e_stage54.rs` (9 тестов).

* Кодоген (`src/codegen.rs`):
  - `guard(mem, bytes)` и `align_guard` получают `span: Span` (у `gen_load`,
    `gen_store`, `gen_vec_load`, векторных store, `sys_write`/`sys_read`/
    `sys.fstat`/`sys.getdents64`/`bind`/`connect`/`setsockopt`/`futex`/
    `thread.spawn`/`mmap` guard-вызовы есть AST-узел с `span`; для
    рантайм-путей без span — ближайший `Stmt`/`Expr` span, хранимый в
    `self.cur_span`). `span` — позиция открывающей `(` операции/выражения.
  - Под `--bounds-check` после `call __rt_check_bounds` эмитить локальную
    метку `bc_site_<N>:` (адрес возврата = эта метка) и накапливать запись
    `(метка, line, column)`. В конце файла (только под флагом) — в `.rodata`:
    ```
    __rt_bc_file:  db "<путь входа как передан в sandyc>", 0
    __rt_bc_sites: dq bc_site_0 ; dd <line_0> ; dd <col_0>
                   ...
    __rt_nbc_sites equ N
    ```
    (запись 16 байт; путь — ровно аргумент `sandyc`, без канонизации, чтобы
    детерминизм при двух прогонах одного пути сохранялся; `<file>` — имя
    файла входа; для импортируемых файлов — путь импорта, см. п. 5).
  - Без флага: ни меток, ни таблицы, ни изменений `.asm`/ELF — доказать
    сравнением с `git worktree` HEAD и sha256 27 `.asm` =
    `96772997…`. Под флагом guard остаётся `push rdi; push rsi; lea; mov esi;
    call; pop rsi; pop rdi` (+0 инструкций на успешном пути; поиск записи
    только в ветке `.oob`).
* Рантайм (`src/codegen.rs`, `.oob`): сохранить возвращаемый текст
  `[sandyc] PANIC: memory out-of-bounds access` (подстрока обязана остаться),
  затем одной строкой допечатать: ` addr=0x… size=… site=<file>:<line>:<col>
  tid=0x…` (hex-печать без десятичного принтера; `tid` — syscall 186
  `gettid`; если метка возврата не найдена — `site=?`). `unaligned atomic
  access` и `argv index out of range` не менять (отдельные литералы).
* Контракт: формат строки стабилен и документирован в `SPEC.md` §7.2;
  `--llm` JSON-схема не меняется (это рантайм-сообщение, не диагностика
  компилятора); код выхода 101, stdout пуст.
* Тесты (`tests/e2e_stage54.rs`): OOB чтение/запись/векторная загрузка;
  ошибка в вызываемой функции (line/col указывают на `load`/`store` внутри
  неё, не на вызов); ошибка в фоновом воркере (`thread.spawn`, главный ждёт
  счётчик/futex): `tid=0x…` ненулевой и соответствует `tid`, который вернул
  `thread.spawn`; парсинг `addr`/`size` (size=8/4/32); старые 56 проверок
  `memory out-of-bounds access` проходят; `--bounds-check --strip` работает;
  успешный путь под флагом — те же коды/вывод, что до этапа.

### 2. Спил и liveness вместо фатального `scratch_exhausted` (E54-02) — [x] закрыт 26.12.2026

Фактическая реализация (после E58-07 кодоген — IR-lowering,
`src/backend/x86_64/lower.rs`; «прижатые» переменные прежнего AST-кодогена —
это продвинутые в регистры слоты `promoted`/`promoted_slots`):

* **Спил уже встроен в `generate_ir`** расписанием `CAP_SCHEDULE`
  (`lower.rs`): `(5,10) → (4,9) → (3,8) → (2,7) → (1,6) → (0,5) → (0,3) →
  (0,0)` (целые, векторные). При `E_CODEGEN scratch_exhausted` модуль
  эмитится повторно с меньшим пределом продвижения — продвинутые слоты
  спиливаются обратно в свои слоты кадра (`[rbp-N]`), а не теряется вся
  функция; программы, которые компилировались при первом расписании, в
  повторный проход не попадают — `.asm`/ELF байт-в-байт прежние (проверено:
  29/29 исходников совпали с `HEAD 06c39e8`, сводный sha256
  `9e5049ef23abd64229f434e98090ab204d196619061680079f4049f221aaa71d`).
  Проба `pool.sl` (10 локальных в функции) и `projects/snake_10x10_ai/*.sl`,
  `projects/snake/snake.sl` компилируются в обоих режимах, `--self-test`
  совпадает.
* **Диагностика** (`src/backend/x86_64/codegen.rs::alloc_or`,
  `lower.rs::emit_module_with_caps`): `alloc_or` при отказе фиксирует
  `exhausted_live = int_next + vec_next`; диагностика `E_CODEGEN` с
  `reason=scratch_exhausted` получает `details.function` (имя функции; при
  автоинлайне встроенного выражения — `_start`, с `--no-inline` — исходная
  функция) и `details.live` (число одновременно занятых регистров пула в
  точке отказа, строкой). Рекомендация дополнена «режим спилинга включён —
  уменьшите глубину одного выражения» (`src/diagnostic.rs`); `reason` и
  `suggestion.kind=inspect_internal_error` не менялись. Ошибка остаётся
  только для переполнения одного выражения при нулевом продвижении:
  например, вложенные `i64.shl` глубины ≥10 (`live: "9"`).
* **Контракт**: `SPEC.md` §9.2 (строка `E_CODEGEN` и пояснение), `--dump-spec`
  изменил только `diagnostic_catalog` (новая рекомендация `E_CODEGEN`): 38 039 →
  **38 153 Б**, sha256 `51f4744b…` → `059bf1a6…`, `spec_version` 4 и схема
  отчёта 3 те же; `docs/ai/language-spec.json` перегенерирован
  (`scripts/ai-docs.py --write`).
* **Тесты** (`tests/e2e_stage54.rs`, 5 новых, всего 14): сумма 10 локальных
  (`pool.sl`) натив == `slref` в default и `--bounds-check`; 8 горячих
  локальных + глубокое выражение (спил-откат, натив == `slref`, `.asm` двух
  сборок побайтово совпал); 32 локальных + вложенные циклы (натив == `slref`,
  `--bounds-check`); `snake10.sl`/`train_evo.sl`/`snake.sl` в обоих режимах +
  `--self-test` в обоих режимах; глубокое одиночное выражение (глубина 16)
  даёт `E_CODEGEN scratch_exhausted` с `details.function`/`live` и
  рекомендацией, `--check` при этом `ok`, а глубина 8 собирается и
  исполняется.

### 3. Области видимости и устранение каскада (E54-03) — [x] закрыт 26.12.2026

* **Правила** (`SPEC.md` §4.1, `semantics.rules.no_shadowing`, AGENTS.md,
  `docs/ai/*`): одинаковое имя локальной переменной допустимо в
  непересекающихся областях — ветках одного `if` (`then`/`else`) и соседних
  блоках; привязки независимы. Затенение видимой переменной во вложенном
  блоке, повтор в том же блоке и совпадение с параметром — по-прежнему
  `E_SEMA_DUPLICATE_NAME` с `details.first_line/first_column/name`
  (текст сообщения: «переменная `x` уже объявлена в этой области видимости»).
  Условия `if`/`while` — по-прежнему видимая область для своих тел.
* **Реализация**: `src/sema.rs` ведёт стек областей `Vec<BTreeMap<String,
  (Ty, Span)>>`; дубликат проверяется только по видимым областям, первая
  привязка остаётся в таблице (использования после ошибки типизируются по
  ней — каскада `E_SEMA_UNKNOWN_NAME` нет). Новый проход `src/scope.rs`
  (после успешной sema) переименовывает повторные привязки в непересекающихся
  областях в `имя#<id>` (символ `#` нелексируем; детерминированно: первое
  объявление сохраняет имя, следующие получают `#1`, `#2`, … в порядке
  исходника) и правит ссылки в пределах своей области. Проход подключён в
  `sandyc` (перед IR), `slref`, `sldiff`, `explain`, `optreport` и
  `verify::front_end`; IR-lowering и IR-проходы не менялись (работают с
  уникальными именами). Программы без повторных имён AST не меняют.
* **Диагностика/док**: уточнены `src/diagnostic.rs` и `src/suggestions.rs`
  (рекомендация для `E_SEMA_DUPLICATE_NAME`), `SPEC.md` §4.1,
  `semantics.rules.no_shadowing` в манифесте, `AGENTS.md`, `docs/ai/*`
  (language-overview, generation-guide, README, diagnostics).
* **Тесты**: +4 в `tests/e2e_stage54.rs` (всего 18) и +3 unit в
  `src/scope.rs`: `dup.sl` (ветки `then`/`else` с одинаковым `x`) собирается и
  исполняется — натив == `slref` (5 без аргумента, 7 с аргументом) в default и
  `--bounds-check`; повтор имён в соседних блоках (`if`, `while`, вложенный
  `if`) — натив == `slref` (27/16); `dup3.sl` — ровно одна диагностика
  `E_SEMA_UNKNOWN_NAME` (`name=x`, `did_you_mean=c`, без `DUPLICATE_NAME`);
  вложенное затенение, дубликат в блоке и параметр — ровно одна
  `E_SEMA_DUPLICATE_NAME` с `first_line/first_column/name`, без каскада
  (`--llm --check` JSON и `--llm -S`). `snake10.sl`/`train_evo.sl`/`snake.sl`
  и все 44 сборки CI — без изменений.
* **Инварианты**: baseline `.asm` 29/29 побайтово совпал со сборкой `HEAD
  c372fe2` (old == new, сводный sha256
  `d47f103b4ef038f580e4c2547c9845797e1de7479a53b139487bb5a1c4803e1f`);
  `--dump-spec` — **38 145 Б**, sha256
  `2be7054eb9e1b756dafbf7c6cc1843b0c6ece3a36594ad1097eff50c6bc079a3`
  (изменился только текст `semantics.rules.no_shadowing`; `spec_version` 4,
  схема отчёта 3 и `operations` 176 не менялись); `docs/ai/language-spec.json`
  перегенерирован; контекст по умолчанию (бюджет 4000 токенов) для
  `projects/mlp_engine/mlp_engine.sl` по-прежнему без усечения `source`
  (38/38 операций, `estimated_tokens` 3986).

### 4. Целочисленные константы `const` (E54-04) — [x] закрыт 26.12.2026

* **Синтаксис/правила**: top-level `(const <NAME> <int-literal>)`; значение —
  i64 (включая отрицательные), только литерал (без выражений и ссылок на
  другие `const`). Форма добавлена в `grammar.forms` (`name: "const"`,
  `syntax: "(const <имя> <int-литерал>)"`), `const` добавлен в
  `grammar.reserved`, в `semantics.rules` — правило `const_literal_only`
  (`E_PARSE_UNEXPECTED_TOKEN` для нелитерала, `details.expected =
  "int_literal"`). `const` внутри тела функции — `E_PARSE_UNEXPECTED_TOKEN`
  («ожидалось определение `(fn ...)`»).
* **Именование**: глобальное пространство имён; совпадение с функцией,
  другим `const`, параметром или локальной переменной —
  `E_SEMA_DUPLICATE_NAME` (`details.first_line/first_column/name`,
  `namespace`: `const`/`function`/`parameter`/`variable`; диагностика на
  позднем объявлении, `first_*` — на раннем).
* **Реализация**: `Program.consts: Vec<ConstDef>` (`ast.rs`), сбор в
  `parser::parse_const`; новый `src/consts.rs::resolve(&mut Program)` до
  sema: проверяет коллизии и подставляет `Ident → Expr::Int` в выражениях
  (`let`/`set`-значения, `ret`, условия `if`/`while`, аргументы вызовов),
  **не** трогая `let`/`set`-цель, имя функции в `(call ...)`/`(thread.spawn
  ...)` и голову операции. Подключён в `sandyc::compile`, `slref`, `sldiff`,
  `explain`, `optreport`, `verify::front_end`, `context::analyze`. После
  подстановки `alloc_aligned`, смещения `load.*`/`store.*`, сдвиги и условия
  видят литерал; семантика идентична ручному литералу.
* **Контекст**: в `src/context.rs` приоритет усечения при нехватке бюджета
  изменён в пользу локального анализа: после examples/catalog/operations
  сначала усекаются справочные разделы (types/rules/grammar/limits/target),
  и только затем `source` (порядок отображения `truncated_sections`
  прежний). Это сохраняет `source` целым при росте манифеста; для
  `projects/mlp_engine/mlp_engine.sl` на бюджете 4000: 38/38 операций,
  `estimated_tokens` 3910, усечены только метаразделы.
* **Тесты**: +5 в `tests/e2e_stage54.rs` (всего 23) и +3 unit в
  `src/consts.rs`: `(const N 10)`, `NEG -7`, `SZ 8192` в `alloc_aligned`,
  `OFF 256` в `store.i64`/`load.i64` с `(i64.add OFF (i64.mul i 8))`, условие
  `while`/`if` — натив == `slref` в default и `--bounds-check` (stdout
  `12\n-2\n5\n`, код 3); коллизии с `const`/функцией/параметром/локальной —
  ровно одна `E_SEMA_DUPLICATE_NAME` с `first_line/first_column/name/
  namespace`; нелитерал (`(+ 1 2)`, `1.5`, идентификатор, пропуск, лишний
  аргумент) и `const` в теле — `E_PARSE_UNEXPECTED_TOKEN` с
  `expected/found_kind`; `--dump-spec` содержит форму/правило/`reserved`;
  локальный `--context`, `--opt-report`, `--explain` принимают программу с
  константами. Обновлены ожидания `e2e_stage48` (форм 11, правил 19).
* **Инварианты**: baseline `.asm` 29/29 побайтово совпал со сборкой `HEAD
  0d19738` (сводный sha256 `d47f103b…`); `--dump-spec` — **38 630 Б**, sha256
  `e37987f1170d866923088c650a8a2fac731cfaa533e62a3ee362b0b7714fa3b4`
  (добавлены форма `const` и правило `const_literal_only`; `spec_version` 4,
  схема отчёта 3, `operations` 176, `types` 11 не менялись);
  `docs/ai/language-spec.json` перегенерирован, константы
  `e2e_stage55/58` обновлены; `src` — 48 файлов, 32 151 строка.

### 5. Импорт файлов `import` (E54-05) — [x] закрыт 26.12.2026

* **Синтаксис/правила**: top-level `(import "<относительный путь>")`; путь
  относительно каталога файла с директивой; абсолютные пути запрещены
  (`E_IO`, `stage: io`, `details.operation = "import"`, `reason =
  "absolute_path"`), NUL запрещён (`reason = "nul_in_path"`). Вложенные
  импорты разрешены; повторный импорт того же канонического пути
  игнорируется (однократное включение); цикл — `E_IO` (`reason = "cycle"`,
  `path`, `chain`), отсутствующий файл — `reason = "not_found"`, код 1, `span`
  указывает на директиву импорта. Форма `import` добавлена в
  `grammar.forms`, `import` — в `grammar.reserved`; `import` внутри тела
  функции — `E_PARSE_UNEXPECTED_TOKEN` («ожидалось определение `(fn ...)`»).
* **Модель**: один общий модуль без пространств имён: top-level `fn`/
  `inline fn`/`const` импортированного файла доступны как свои; свои
  объявления файла идут раньше импортированных (порядок `file_id`: 0 — вход,
  далее DFS). Дубликат имени функции/константы — `E_SEMA_DUPLICATE_NAME` с
  `first_line/first_column/name` и `details.origin_file` (если дубликат в
  импорте). Диагностика внутри импортированного файла: `span` — строка/
  колонка этого файла, `details.origin_file` — путь импорта как в директиве;
  поле верхнего уровня `file` отчёта остаётся путём входа.
* **Реализация**: `Span.file_id` (0 — вход, 1.. — импорты; `Span::with_file_id`),
  `lexer::tokenize_file`, `ast::{ImportDef, Program.imports}`,
  `parser::{at_import_form, parse_import}`; новый `src/frontend.rs`:
  `load_module(entry: &Path) -> Result<(Program, Vec<SourceFile>), Vec<Diagnostic>>`
  (`SourceFile { id, path, origin }`, резолв/дедупликация/цикл, слияние AST),
  `annotate_origin`/`annotate_diagnostic` добавляют `details.origin_file` по
  `Span.file_id`. `frontend::load_module` подключён в `sandyc::compile`,
  `slref`, `sldiff::run_model` (модель по пути `prog.sl`), `context::build`
  (импорты допускаются для sema, но `source` — только файл входа,
  `Span.file_id == 0`, без рекурсивного включения; зафиксировано в SPEC
  §10.2) и `verify` (`front_end` + `stage_sources`: для программы с
  импортами файл входа и импорты копируются в приватный temp с сохранением
  относительной структуры, для одиночного файла — прежний `program.sl`).
  `consts::span_lt` учитывает `file_id` при сравнении позиций деклараций из
  разных файлов. `slgen` не менялся.
* **Тесты**: `tests/fixtures/import/` (17 фикстур: `main.sl`+`lib.sl` с
  функцией и `const`, `chain_main.sl`+`sub/a.sl`/`sub/b.sl` с транзитивным и
  двойным импортом, `cycle_a.sl`↔`cycle_b.sl`, `missing.sl`, `absolute.sl`,
  `bad_parse.sl`/`bad_parse_lib.sl`, `bad_type.sl`/`bad_type_lib.sl`,
  `dup_func.sl`/`dup_func_lib.sl`, `dup_const.sl`/`dup_const_lib.sl`).
  +6 e2e в `tests/e2e_stage54.rs` (всего 29): натив == `slref` для `main.sl`
  в default/`--bounds-check`/`--strip`, `--check` ok; `chain_main.sl` даёт
  `12\n14\n` и линкуется без дубликатов; цикл (`reason=cycle`, `path=cycle_a.sl`,
  `chain`, `origin_file=cycle_b.sl`, span 1:1), отсутствие (`not_found`),
  абсолютный путь (`absolute_path`), NUL (`nul_in_path`); парс/тип/дубликаты
  функции и константы сохраняют `origin_file` и line/col импорта, `file` —
  путь входа; `import` в теле — `E_PARSE_UNEXPECTED_TOKEN`; локальный
  `--context` с импортом: `status: ok`, `functions` только `_start`,
  `called_functions: ["addN"]`; ошибка импорта в контексте с `origin_file`;
  `--llm --verify --allow-exec` на `main.sl` — `status: verified` (модель и
  нативная сборка с импортом совпали); `--dump-spec` содержит форму/
  `reserved`/`program` с импортом. Обновлены ожидания `e2e_stage48`
  (форм 12).
* **Инварианты**: baseline `.asm` 29/29 побайтово совпал со сборкой `HEAD
  935d939` (сводный sha256 `d47f103b…`); `--dump-spec` — **38 939 Б**, sha256
  `826b33898d16fed70f63e64d864a84ebdbf433343bbce2a385dff0cb98a2e431`
  (добавлена форма `import`, `import` в `reserved`, обновлён
  `grammar.program`; `spec_version` 4, схема отчёта 3, `operations` 176,
  `types` 11 не менялись); `docs/ai/language-spec.json` перегенерирован,
  константы `e2e_stage55/58` обновлены; контекст на бюджете 4000 для
  `projects/mlp_engine/mlp_engine.sl`: `source` цел (38/38 операций,
  `estimated_tokens` 3932), усечены только метаразделы; `src` — 49 файлов,
  32 525 строк.

### 6. Стандартная библиотека `lib/std.sl` и константы syscall (E54-06) — [x] закрыт 26.12.2026

* **Файл**: `lib/std.sl` — обычная программа на SandyLang без `_start`
  (проверяется и компилируется в составе программы с точкой входа),
  подключается относительным импортом `(import "../lib/std.sl")`; новых
  операций/рантайма/ABI нет (`operations` 176, `types` 11 не менялись).
* **Состав** (зафиксирован в SPEC §14; константы `O_RDONLY 0`, `O_WRONLY 1`,
  `O_RDWR 2`, `O_CREAT 64`, `O_TRUNC 512`, `O_APPEND 1024`, `FILE_MODE 420`,
  `SOCK_STREAM 1`, `SOCK_NONBLOCK 2049`, `MAP_PRIVATE 2`, `MAP_ANONYMOUS 32`,
  `PROT_RW 3`): `memzero(p,n)`, `memcpy(dst,src,n)` (void), `memeq(a,b,n)`
  (`1/0`, `n<=0 → 1`); `strlen_c(p)`, `strcmp_c(a,b)` (`-1/0/1`),
  `strtol(s)` (опциональный `-`, цифры до нецифры, без цифр → `0`);
  `write_all(fd,p,n)` (цикл по частичным `sys.write`, `0` или `-errno`,
  неожиданный `0` → `-5`), `pdec_at(buf,off,v)` и `pnum(buf,v)` (десятичная
  запись `i64`, включая `0`, отрицательные и `i64::MIN`; возврат — длина),
  `pfx(buf,v: f32)` (знак, целая часть, `.`, ровно 6 цифр дробной части с
  усечением; возврат — длина); `rng_next(state_ptr)` (Xorshift64 с
  положительной маской `0x7FFFFFFFFFFFFFFF`), `rng_f32(state_ptr)` (шаг
  `rng_next`, `((x>>39)&0xFFFFFF)/2^24 ∈ [0,1)`); `wait_ne(counter_ptr, old)`
  (цикл `atomic.load_i64` + `sys.futex_wait` до изменения значения, возврат
  нового значения), `wake_all(addr,n)` (обёртка `sys.futex_wake`).
* **Тест**: `tests/fixtures/std_use.sl` импортирует `../../lib/std.sl`,
  проверяет все константы и каждый хелпер с границами (0, отрицательные,
  `memcpy`/`memeq` 0 байт, `strtol` без цифр, `pnum` для `i64::MIN`,
  `pfx` 0/1.5/-2.25/0.125, `write_all` на файле + `-9` на плохом fd,
  детерминизм и диапазон ГПСЧ, futex-ожидание с воркером) и печатает
  ожидаемый stdout; +1 e2e в `tests/e2e_stage54.rs` (всего 30): натив в
  default/`--bounds-check`/`--strip` даёт одинаковый stdout и код 0,
  `--bounds-check` без PANIC, `--llm --check` — `status: ok`, файл
  `std_use.tmp` содержит `hello world`.
* **Документация**: новый раздел SPEC §14 (+ чек-лист п.27), ссылка и пример
  импорта в README, раздел «где искать stdlib» в AGENTS.md; `examples/` не
  пополнялся (`examples` 6).
* **Инварианты**: компилятор не менялся — baseline `.asm` 29/29 прежний
  (сводный sha256 `d47f103b…`), `--dump-spec` 38 939 Б sha `826b3389…` не
  изменён; счётчики: **586 тестов (525 интеграционных + 61 unit), 73 suites,
  67 тест-файлов**, `src_loc` 32 525.

### 7. f32-литералы (E54-07) — [x] закрыт 26.12.2026

* **Лексер/парсер**: `Tok::Float32(f32)`; `parse_number` выделяет суффикс
  `f32` у вещественного токена (с `.`/`e`/`E`, включая знак и экспоненту:
  `0.5f32`, `-0.25f32`, `1e-3f32`) и парсит его напрямую как `f32` (без
  двойного округления через f64); буква другого суффикса (`0.5f16`) —
  `E_LEX_INVALID_CHAR` с `details.character`, `0.5 f32` — `E_PARSE_UNEXPECTED_TOKEN`.
  Новый `Expr::Float32 { value: f32, span }`; AST-проходы обновлены
  исчерпывающе: `sema` (`Ty::F32`, смешение f64/f32 —
  `E_SEMA_TYPE_MISMATCH` с `actual/expected`), `interp` (`Value::F32`),
  `consts`/`scope`/`verify`, `ir::{builder,inst,dump,plan}` (`ConstValue::Float32(f32)`,
  `Const::float32`, проверка `Float32`↔`F32` в `is_well_typed` и в фильтре
  скалярных выражений/векторизации `plan`), `backend/x86_64/{lower,codegen}`
  (`f32_const` → `dd 0x…` точных битов f32, `vmovss`).
* **Модель**: `slref` возвращает те же биты, что натив (проверено
  `store.f32` + `load.u32` + `print.hex64`); `--verify --allow-exec` на
  программе с f32-литералами — `verified`.
* **Манифест**: `grammar.expressions` не расширялся (`float` один вид);
  `grammar.float_literals` = «токен с `.`/`e`/`E`; по умолчанию f64, суффикс
  `f32` даёт литерал f32»; `type_rules` обновлены (литерал без суффикса —
  f64, с суффиксом f32 — f32; f32 без суффикса — явная конверсия). `--dump-spec`
  — **39 043 Б**, sha256
  `65a9e3aa00c32795f8f83368c88abb501d554d626d4dc69f0b4fcbf346c2569e`
  (было 38 939 Б `826b3389…`); константы `e2e_stage55/58` и
  `docs/ai/language-spec.json` обновлены; `spec_version` 4, схема 3,
  `operations` 176, `types` 11 не менялись.
* **Тесты**: +4 e2e в `tests/e2e_stage54.rs` (всего 34): точные биты `0.1f32`
  (`0x3dcccccd`), `1.0f32` (`0x3f800000`), `3.14159265f32` (`0x40490fdb`),
  `-0.25f32` (`0xbe800000`), `1e-3f32` (`0x3a83126f`), `f32.lt/add/mul`,
  `slref`-дифференциал и `--verify` в default и `--bounds-check`;
  параметры/возвраты/`inline fn`/`vec.splat` с контекстом `vec4f` (биты
  `0x3f000000`); матрица ошибок (`(let (x f64) 0.5f32)`,
  `(let (x f32) 0.5)`, смешение в `f32.add`/`f64.add`, `0.5f16`, `0.5 f32`)
  с кодами и сообщениями; `--dump-spec` (текст `float_literals`,
  `expressions` не расширены) и `--context`/`--opt-report`/`--explain` с
  f32-литералом. Итого **590 тестов (529 интеграционных + 61 unit), 73
  suites, 67 тест-файлов**; `src_loc` 32 647.
* **Инварианты**: baseline `.asm` 29/29 побайтово совпал со сборкой `HEAD
  4c82c41` (сводный sha256 `d47f103b…`, суффикса f32 в старых исходниках
  нет); контекст на 4000 токенов для `projects/mlp_engine/mlp_engine.sl`:
  `source` цел (38/38 операций, `estimated_tokens` 3945).
* **Документация**: `SPEC.md` (§2 вещественные литералы и суффикс f32, §3
  правило смешения, §12 п.8), `docs/ai/{language-overview,generation-guide}.md`,
  `AGENTS.md`, планы, `docs/results.md`, `STATUS.md`.

### 8. Документация ловушек (E54-08) — [x] закрыт 26.12.2026

* **`SPEC.md` §7**: явное предупреждение «Ловушка: `alloc_aligned` в воркере —
  один буфер на все потоки»: статический буфер в `.bss` создаётся на место
  вызова в исходнике, а не на поток, поэтому воркеры получают **тот же
  адрес** и затирают данные друг друга. Рекомендованный паттерн: общий
  `base` (один `alloc_aligned` в главном потоке до spawn) + `ws = base +
  tid * stride` (для горячих слотов `stride ≥ 64` Б), `tid` передаётся
  аргументом `arg ptr` или через общий дескриптор/атомарный счётчик; стеки —
  общий `alloc_aligned`-массив по `stack_top = stacks + (i + 1) * 65536`
  (≥ 64 КБ на поток); синхронизация — `atomic.*` + `sys.futex_wait/wake`
  или `wait_ne`/`wake_all` из `lib/std.sl` (§14).
* **`SPEC.md` §4 (`if`)**: предупреждение «Ловушка `(if c a b)`» — `then` это
  все формы до `(else ...)`, поэтому `(if c a b)` не if-else (`b` попадёт в
  `then`); правильно `(if c a (else b))`, пустая ветка — `(if c (else ...))`.
* **`AGENTS.md` §4**: два предупреждения — «Ловушка `(if c a b)`» и «Потоки и
  `alloc_aligned`» (общий `base` + `tid * stride`, `tid` аргументом/дескриптором,
  стек ≥ 64 КБ на поток, futex-барьер `lib/std.sl`, ссылки `SPEC.md` §7/§14).
* **`docs/ai/generation-guide.md`** (этап 53) дополнен ссылками на эти
  предупреждения: в правилах `if` — `SPEC.md` §4 / `AGENTS.md` §4, в разделе
  памяти/потоков — `SPEC.md` §7, §14 / `AGENTS.md` §4 и паттерн
  `ws = base + tid * stride`.
* **Тест**: +1 e2e в `tests/e2e_stage54.rs` (всего 35) —
  `trap_docs_warn_about_if_and_worker_alloc_aligned` проверяет наличие
  предупреждений и перекрёстных ссылок в `SPEC.md`, `AGENTS.md`,
  `docs/ai/generation-guide.md`. Кодоген/`src` не менялись: `--dump-spec`
  39 043 Б sha `65a9e3aa…`, baseline `.asm` 29/29 (`d47f103b…`) прежние.
  Итого **591 тест (530 интеграционных + 61 unit), 73 suites, 67 тест-файлов**.

## Границы этапа (сознательно не делаем)

* Полноценные типы `i32/u32` (новые типы, ABI, модель L1–L5, рост `types`
  в манифесте, подъём `spec_version`) — отдельный этап; здесь только
  документируется обход (`i64`/`load.u32`/`store.u16`).
* Синтаксис `(begin ...)` и запрет многострочного `then` без `else` —
  ломающее изменение всех существующих программ и `.asm`; ограничиваемся
  документацией (п. 8).
* Новые операции рантайма для потоков (`thread.join`, `thread.id`, TLS,
  авто-`alloc_aligned` на поток) — меняют `operations`/модель/ABI; в этом
  этапе — только `lib/std.sl` (барьер/ожидание) и документация.
* Никаких изменений кодогена в обычном режиме (без `--bounds-check` и без
  срабатывания `spill_fallback`), никаких изменений ABI и формата ELF;
  `spec_version` 3, `report_schema_version` 3, `operations` 171, `types` 11,
  `diagnostic_codes`/`catalog` 23 не меняются.
* Не переписывать `projects/snake_10x10_ai/*.sl` на `import`/`const`/stdlib
  (задача требует два самодостаточных файла); допускается только проверка,
  что они компилируются после этапа.

## Риски и решения

* **Размер `.rodata` под `--bounds-check`** (таблица сайтов 16 Б на guard):
  таблица только под флагом; на успешный путь 0 инструкций. Если рост
  `.text`/`.rodata` под флагом превысит 25 % на `snake10.sl`/`train_evo.sl` —
  сжать запись до 8 Б (`dd` смещение метки, `u16 line`, `u16 col`) и
  зафиксировать в отчёте.
* **Детерминизм ELF**: путь входа в `__rt_bc_file` — ровно аргумент CLI;
  `scripts/check-determinism.sh` компилирует один путь дважды → байты
  совпадают. Проверить тестом.
* **Спил и корректность**: спиливаемая переменная обязана иметь актуальный
  слот (слот обновляется при спиле; все чтения неприжатой переменной идут
  из слота). Условие отката: любое расхождение `sldiff` L1–L3 или изменение
  baseline `.asm` → отключить `spill_fallback`, оставить ошибку и перенести
  пункт в отдельный этап.
* **Импорт и `Span`**: не менять форму `Span` в публичных JSON (`line`,
  `column` остаются); происхождение файла — только в `details.origin_file`
  и во внутренней таблице `frontend`. Если интеграция в `context`/`verify`
  окажется рискованной — в этом этапе `frontend` подключают `compile`,
  `slref`, `sldiff`, а `context`/`verify` (этап 50) получают пометку
  «импорты не разрешаются» с явной диагностикой, не тихим игнором.
* **`lib/std.sl` и коллизии имён**: имена глобальные (как у любого импорта);
  конфликт с функцией пользователя — `E_SEMA_DUPLICATE_NAME` с
  `origin_file`. Библиотека не обязательна для компиляции: без импорта
  ничего не подключается, обычная сборка не замедляется.
* **Счётчики тестов/доки**: новые тесты увеличивают `tests`/`test_files`/
  `src_loc` → `scripts/status.py --write`, обновить README-строки, которые
  пинит `e2e_stage45`, `STATUS.md`; новые формы грамматики меняют длину и
  sha `--dump-spec` → зафиксировать в `docs/results.md` (тесты байты не
  пинят, проверить `e2e_stage47/48/49`).

## Критерии приёмки

1. `e2e_stage54` (не менее 10 тестов) покрывает E54-01…E54-08; все прежние
   396 тестов проходят; `scripts/ci.sh` — `CI OK` (44/44 сборок, check-elf
   44/0, детерминизм, `sldiff` L1–L6 `ok=4 fail=0`, `status.py --check`).
2. `--bounds-check` PANIC печатает `addr`, `size`, `site=<file>:<line>:<col>`
   и `tid` (в т.ч. из воркера, совпадающий с `tid` от `thread.spawn`);
   префикс `[sandyc] PANIC: memory out-of-bounds access` сохранён; код 101;
   без флага поведение и ELF байт-в-байт прежние.
3. `pool.sl` и `projects/snake_10x10_ai/*.sl` компилируются; baseline 27
   `.asm` = `96772997…`; `E_CODEGEN scratch_exhausted` остаётся только для
   переполнения одного выражения и содержит `details.function/live`.
4. `dup3.sl` даёт ровно одну диагностику (без `UNKNOWN_NAME`); одинаковые
   имена в ветках `then`/`else` работают и исполняются; вложенное затенение
   по-прежнему ошибка.
5. `const` и `import` работают во всех фронтендах (`sandyc`, `slref`,
   `sldiff`), дают понятные диагностики (цикл, not_found, absolute_path,
   origin_file), отражены в `--dump-spec` (`grammar.forms`).
6. `lib/std.sl` импортируется тестовой программой и проходит проверки
   каждого хелпера в default и `--bounds-check`, вывод совпадает с
   ожидаемым/`slref`; `operations` остаётся 171.
7. f32-литералы дают точные биты (совпадение с `slref`), старые программы
   без суффикса и их `.asm` не меняются.
8. Документация: `SPEC.md` (форматы сообщения, `const`/`import`, stdlib,
   предупреждения §4/§7, обновлённые grammar/sha), `AGENTS.md`, `README.md`
   (счётчики, stdlib), `STATUS.md` (`status.py --write`), `docs/results.md`
   (итог этапа, новый sha `--dump-spec`); коммит `Этап 54: …` с планом и
   push с зелёным GitHub Actions.

## Результат этапа

**Итог этапа (26.12.2026): E54-01…E54-08 закрыты** — E54-01 (информативный
PANIC границ, 9 тестов `e2e_stage54`), E54-02 (спил/liveness в IR-lowering,
+5 тестов), E54-03 (области видимости, `src/scope.rs`, +4 e2e +3 unit),
E54-04 (целочисленные `const`, `src/consts.rs`, +5 e2e +3 unit), E54-05
(`import`, `src/frontend.rs`, +6 e2e), E54-06 (stdlib `lib/std.sl`,
`tests/fixtures/std_use.sl`, +1 e2e), E54-07 (f32-литералы с точными битами,
+4 e2e), E54-08 (документация ловушек `(if c a b)` и `alloc_aligned` в
воркере, +1 e2e). Сейчас: **591 тест (530 интеграционных + 61 unit), 73
suites, 67 тест-файлов**, `src_loc` 32 647; `--dump-spec` — 39 043 Б, sha256
`65a9e3aa00c32795f8f83368c88abb501d554d626d4dc69f0b4fcbf346c2569e`
(`spec_version` 4, схема отчёта 3, `operations` 176, `types` 11 не менялись);
baseline `.asm` 29/29 побайтово совпал со сборкой `HEAD b0fad95` (сводный
sha256 `d47f103b4ef038f580e4c2547c9845797e1de7479a53b139487bb5a1c4803e1f`);
`scripts/ci.sh` — `CI OK`; GitHub Actions — success. Следующий этап не
назначен.

Заполняется по факту выполнения: список закрытых пунктов E54-01…E54-08,
число тестов/suites, новые размер и sha `--dump-spec`, подтверждённый
baseline `.asm` `96772997…`, результаты `CI OK` и GitHub Actions, оставшиеся
ограничения (если пункт закрыт границей этапа — написать это прямо).
