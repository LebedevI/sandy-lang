# Обзор языка SandyLang для агента

Сжатая карта языка и контрактов. Полные правила — [`SPEC.md`](../../SPEC.md)
и машинный манифест [`language-spec.json`](language-spec.json)
(`sandyc --dump-spec`, схема 5); контракты цели и платформы —
[`docs/spec/target-sandybridge.md`](../spec/target-sandybridge.md) и
[`docs/spec/platform-linux-x86_64.md`](../spec/platform-linux-x86_64.md).

## Платформа и запреты ISA

* Цель — Intel Xeon E3-1270 (Sandy Bridge), Linux x86-64, System V AMD64 ABI,
  статический ELF без libc (`nasm -f elf64`, `ld`).
* Разрешено: базовый x86-64, SSE–SSE4.2, AVX 1.0, AES-NI, PCLMULQDQ, POPCNT.
* **Запрещено (SIGILL)**: AVX2, FMA3/FMA4, BMI1/BMI2 (`tzcnt`, `lzcnt`, `pdep`,
  `pext`, `shlx`, `shrx`), AVX-512, VAES; 256-битные целочисленные векторы
  (`ymm` — только `f32`/`f64`: `vec8f`, `vec4d`).
* Факты цели — единственный источник `src/target/sandybridge.rs`
  (`--dump-spec.target`, `unsupported.instruction_sets`); готовый ELF
  проверяется `scripts/check-elf.py`.

## Типы (`--dump-spec.types`)

| Тип | Класс | Размер | Комментарий |
|---|---|---|---|
| `i64`, `u64` | scalar | 8 | разные типы, неявных приведений нет |
| `f32`, `f64` | scalar | 4 / 8 | литерал без суффикса — `f64`, суффикс `f32` (`0.5f32`) — `f32` |
| `ptr` | pointer | 8 | адрес; строковый литерал — `ptr` |
| `vec4i` | vector | 16 | 4×i32, только XMM (SSE2/SSE4.1) |
| `vec4f` | vector | 16 | 4×f32 |
| `vec8f` | vector | 32 | 8×f32 на `ymm` (AVX 1.0) |
| `vec4d` | vector | 32 | 4×f64 на `ymm` (AVX 1.0) |
| `void` | void | 0 | только тип возврата |
| `!` | never | 0 | внутренний (расходящийся поток) |

Целый литерал `>= 0` допустим в позиции `u64`/`ptr`; остальное — только
явными конверсиями (§6.3 `SPEC.md`): `i64.to_f64`, `i64.to_f32`,
`f64.to_f32`, `f32.to_f64`, `f32.to_i64`, `f64.to_i64`, `u64.*`.

## Формы (`--dump-spec.grammar.forms`)

* `(fn <имя> ((<параметр> <тип>)...) <тип> <stmt>*)` — функция;
  `_start () void` обязательна.
* `(inline fn ...)` — встраиваемая функция (ограничения — ниже).
* `(let (<имя> <тип>) <expr>)`, `(set <имя> <expr>)`, `(ret <expr>?)`.
* `(if <expr> <stmt>* (else <stmt>*)?)` — альтернатива только `(else ...)`.
* `(while <expr> <stmt>*)`.
* `(call <имя> <expr>*)` — вызов пользовательской функции.
* `(import "<относительный путь>")` — подключение другого файла в общий
  модуль (функции и константы импорта доступны как свои; путь относительно
  каталога файла; цикл/отсутствие/абсолютный путь — `E_IO` с
  `details.operation = "import"`).
* `(const <имя> <int-литерал>)` — целочисленная константа верхнего уровня
  (только литерал; подставляется в выражения до sema, включая `alloc_aligned`
  и смещения `load.*`/`store.*`); имя не может совпадать с функцией, другой
  константой, параметром или локальной переменной.
* `(<операция> <expr>*)` — вызов встроенной операции (176 операций,
  `--dump-spec.operations` с сигнатурами и категориями: `int` 18, `float` 20,
  `conversion` 6, `memory` 16, `vector` 76, `io` 10, `string` 2, `syscall` 10,
  `atomic` 3, `sync` 3, `thread` 1, `time` 2, `crc` 1, `aes` 5, `runtime` 3).

Комментарий — `;` до конца строки; escapes в строках: `\n`, `\t`, `\r`,
`\\`, `\"`.

## Правила sema (что чаще всего ломает генерацию)

* Имена функций уникальны. Имя локальной переменной уникально в видимой
  области: повтор в том же блоке и затенение (включая параметры) запрещены
  (`E_SEMA_DUPLICATE_NAME`); одинаковые имена в непересекающихся ветках `if`
  (`then`/`else`) и соседних блоках допустимы. Имена `const` глобальны и
  не могут совпадать с функциями, параметрами и локальными переменными;
  значение `const` — только целочисленный литерал (`E_PARSE_UNEXPECTED_TOKEN`,
  `details.expected = "int_literal"`). Импорт — общий модуль без пространств
  имён: дубликат имени функции/константы в импортированном файле —
  `E_SEMA_DUPLICATE_NAME` с `details.origin_file`; диагностики импорта несут
  `origin_file` и позицию своего файла.
* Условия `if`/`while` строго `i64`; `let` только с инициализатором.
* Код после `ret`/`sys.exit`/расходящейся ветви недостижим
  (`E_SEMA_INVALID_CONTROL_FLOW`).
* Функция с не-`void` возвратом обязана заканчиваться `ret` или расходящейся
  конструкцией; `_start` — без параметров и `void`.
* `inline fn`: не `_start`, не рекурсивна (граф вызовов), ровно один `ret`
  последним оператором, без `alloc_aligned`, вызов недопустим в условии
  `while`, из `thread.spawn`; префиксы `__inl_`/`__vec_` зарезервированы.
* Не более 6 целочисленных и 8 векторно-float параметров на функцию (ABI).
* Вложенность форм/выражений ≤ 256 (`E_PARSE_INVALID_FORM` с `details.depth`).
* Нет замыканий, структур, generics, массивов, GC, warnings (только `error`).

## Память

* `(alloc_aligned size align)` — статический буфер в `.bss` (размер ≥
  выравнивания, выравнивание — степень двойки, оба аргумента — целые
  константы > 0), привязан к месту вызова в AST; в воркере общий на все
  потоки (дели `base + tid * stride`). Адресация — `load.*`/`store.*` с
  байтовым смещением, `ptr.add`.
* `sys.mmap`/`sys.munmap` — динамическая память; `argv`/`argc` — через
  `sys.argc`/`sys.argv` (проверяй `argc` до чтения).
* `--bounds-check` — диагностический режим: нарушение → `PANIC` в stderr и
  код 101; замедляет и отключает автовекторизацию/`cmov`. Модель проверки —
  «адрес внутри любого зарегистрированного буфера» (`SPEC.md` §7.2).

## Автовекторизация (`--dump-spec.vectorization`)

Только `f32`/`f64`, верхнеуровневый `while`, формы `elementwise`, `masked`,
`reduction`; редукции сумм — только с `--vec-reduce` (меняет порядок
округления). 12 причин отказа (`optimization_reasons`), категории `applied`,
`unsafe`, `unsupported`, `not_implemented`. Формы `vec.*` (`vec.add`/`vec.mul`/
`vec.load`/`vec.store`/`vec.splat`) переносимы; `sse.*`/`avx.*`/`aes.*` —
низкоуровневые (SPEC §6.6–§6.11).

## Диагностика и CLI/JSON-контракты

| Что | Флаг | Схема | `kind` |
|---|---|---|---|
| манифест языка | `--dump-spec` | 5 | — |
| контекст для LLM | `[файл] --llm --context [--token-budget N]` | 1 | `context` |
| возможности | `--dump-capabilities` | 1 | `capabilities` |
| check/сборка | `--llm --check`, `--llm` | 3 | отчёт сборки (`diagnostics`, `artifact`, `optimizations`) |
| верификация | `--llm --verify [--allow-exec]` | 1 | `verification` |
| отчёт оптимизаций | `--llm --opt-report` | 1 | `optimization_report` |
| объяснение оптимизаций | `[файл] --llm --explain` | 1 | `explain` |

* Входной `.sl` — жёсткий лимит 2 МиБ (всегда, `E_IO` `reason: "too_large"`);
  не более 5 ошибок парсера за прогон; коды возврата компилятора: 0 успех
  (для `--verify` — только `verified`), 1 ошибка исходника/IO/кодогена/
  инструмента, 2 ошибка CLI; `-h`/`--help` — всегда stdout и код 0.
* Ошибки: 22 кода (`E_CLI_*`, `E_IO`, `E_LEX_*`, `E_PARSE_*`, `E_SEMA_*`,
  `E_TOOL_*`), поля диагностики и `suggestions` —
  [`diagnostics.md`](diagnostics.md) и `--dump-spec.diagnostic_catalog`.
  Внутренняя ошибка кодогенерации (`E_CODEGEN`, вне публичного каталога)
  возможна только при нарушении инварианта IR; глубокие выражения компилируются
  (аллокатор спиливает значения в кадр).
* Эталонная модель семантики — L1–L5 (`slref`, `slgen` L1–L6, `sldiff`);
  см. [`verification.md`](verification.md) и `SPEC.md` §13.
* MCP-обёртка над теми же контрактами — [`agent-integration.md`](agent-integration.md).
