# SandyLang (`sandyc`) v3.1.0

**SandyLang** — строго типизированный язык программирования на S-выражениях,
спроектированный для генерации кода нейросетями и компиляции в нативный
машинный код x86-64 под микроархитектуру **Intel Xeon E3-1270
(Sandy Bridge)** и **Arch Linux**. Компилятор `sandyc` написан с нуля на
чистом Rust без внешних crate, генерирует NASM и собирает статические
64-битные ELF-бинарники через `nasm` + `ld` — **без libc**.

Текущая целевая платформа — **Linux x86-64, Sandy Bridge, AVX 1.0** без
AVX2/FMA/BMI. Проект учебно-исследовательский; корректность компилятора
закреплена **738 тестами**: 596 интеграционных (сборка и запуск настоящих ELF, differential-, модельные тесты и стенд), ещё 142 — unit-теста.

```lisp
(inline fn addmul ((a i64) (b i64)) i64
  (let (t i64) (i64.mul a b))
  (ret (i64.add t a)))

(fn _start () void
  (print.str "hello from SandyLang\n")
  (print.i64 (call addmul 6 7))   ; 49
  (sys.exit 0))
```

## Быстрый старт

```bash
git clone https://github.com/LebedevI/sandy-lang.git
cd sandy-lang
sudo pacman -S --needed rust nasm binutils
cargo build --release

./target/release/sandyc examples/02_while_sum.sl -o /tmp/sandy_while_sum
/tmp/sandy_while_sum
echo $?    # 45 — сумма чисел от 0 до 9
```

Для компиляции нужны Rust, NASM и GNU ld; `ffmpeg` требуется только проектам,
которые создают видео или анализируют аудио. Версия Rust закреплена в
[`rust-toolchain.toml`](rust-toolchain.toml) (`1.100.1`, `rustup` подхватит её
автоматически); NASM 2.16 и GNU binutils — из дистрибутива.

## Стандартная библиотека

`lib/std.sl` — обычный файл на SandyLang (константы syscall, память, C-строки,
`pnum`/`pfx`/`write_all`, Xorshift64-ГПСЧ, futex-ожидание/пробуждение); он не
меняет набор операций и подключается относительным импортом:

```lisp
(import "../lib/std.sl")   ; путь от каталога файла с директивой

(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (let (len i64) (call pnum buf 12345))
  (call write_all 1 buf len)   ; 12345
  (print.str "\n")
  (sys.exit 0))
```

Полный контракт — [`SPEC.md` §14](SPEC.md#14-стандартная-библиотека-libstdsl-e54-06),
пример проверки всех хелперов — `tests/fixtures/std_use.sl`.

## 1. Обзор и архитектура компилятора

Одна идея: **языковая модель должна уметь писать быстрый код для конкретного
железа, не имея доступа к исходникам компилятора.** За 50 этапов из этого
выросло следующее.

### Модули

| Файл | Строк | Что делает |
|---|---|---|
| `src/target/mod.rs` | — | описание цели сборки (этап 55): `TargetDescription`, `Registers`, `PhysReg`, `RegClass` (E61-01), `active()`, `display()`; модуль `sandybridge` — единственное место с фактами цели |
| `src/target/sandybridge.rs` | — | профиль Sandy Bridge: `SANDYBRIDGE` (features/forbidden, 256 бит, кэш-линия 64 Б, ABI, NASM, заголовок `.asm`) и регистровые пулы: `PhysReg` с формами 64/32/16/8, `GPR_ALL` (14: 9 caller-saved + 5 callee-saved), скретч `GPR_SCRATCH` (`rcx`/`r11`), `VEC_CALLER_SAVED`/`VEC_SCRATCH` (`xmm14`/`xmm15`), исторический `INT_POOL*` (9 caller-saved) |
| `src/lexer.rs` | — | токены: числа (`0x`/`0b`), строки с escape, комментарии `;` |
| `src/ast.rs` | — | типы и узлы AST |
| `src/parser.rs` | 535 | рекурсивный разбор S-выражений; восстановление по балансу скобок (одна диагностика на битую форму) |
| `src/diagnostic.rs` | 747 | общий `Diagnostic`, коды/`kind`/`severity`, `recommendation_for`, JSON-рендер схемы 3 (включая `suggestions`) |
| `src/suggestions.rs` | 792 | структурированные исправления (этап 49): `SuggestionKind` (21 вид), `suggestions_for(code, details)`, `nearest`/`did_you_mean`, примеры конверсий из `BUILTIN_OPS` |
| `src/sema.rs` | 2 185 | отсортированная `BUILTIN_OPS`: **176** операций (171 архитектурная + 5 переносимых `vec.*`), бинарный поиск в `builtin_sig()`; `expr_ty_hint`/вывод `T` для `vec.*` (E59-02); лимиты ABI `MAX_INT_PARAMS`/`MAX_VEC_PARAMS`; полные `details` и устранение каскадов |
| `src/vec.rs` | 162 | переносимые операции `vec.*` (E59-02, ADR-001): имена, арность, `ELEM_TYPES`, `concrete_sig`, схема `params`/`result`, `elem(T)` |
| `src/spec.rs` | 897 | versioned JSON-манифест схемы 5: типы, операции с категориями (у `vec.*` — параметрический вид `T`/`elem(T)`, `type_parameter`/`type_arguments`), каталоги, грамматика, семантика, память, лимиты (включая `verification`), автовекторизация, неподдерживаемое, `capabilities`, регистровые пулы цели (`registers`); `pub(crate)`-построители секций |
| `src/context.rs` | 735 | контекстная помощь LLM (этап 48): глобальный и локальный контекст `--context` (схема 1), 5 проверяемых примеров (пример `vec8f_loop` — на переносимых `vec.*`), бюджет токенов `ceil(len/4)` и усечение, `--dump-capabilities` |
| `src/ir/` | 12 644 | типизированное IR (этап 58): `types.rs`/`inst.rs`/`block.rs`/`builder.rs`/`verify.rs`/`dump.rs` — `AST → IR` (явное присваивание, CFG, `if`/`while`/`Spawn`), верификатор (типы, определённость, достижимость, арность, запрещённые целью операции; `verify_func_known` для проверки одной функции по сигнатурам модуля), детерминированный дамп; `liveness.rs` (E61-01) — liveness и Live Intervals на IR (сегменты с «дырами», `crosses_call`, точки клобберов, `RegClass` цели); `opt.rs` (E58-03, E62-02a/b, E62-03a/b) — IR-проходы `vec_swap`/`mul_scale`/`left_spine_only`/`cmov_rombus`/`zero_add_arms` (`Select`/`MulAddConst`, подъём инвариантов цикла, `defer_latch_increment`), `constant_folding` (блочная свёртка `i64`-констант через `interp::eval`), `algebraic_simplification` (тождества `x+0`/`x*1`/`x|0`/`x^0`/`x&-1`/`x<<0`/`x>>0`/`x/1` → `Copy(x)`, `x%1` → `Const 0`), `copy_propagation` (локальное в блоке распространение копий `dst = Copy(src)` с инвалидацией при записи и подстановкой в `Branch`/`Ret`), `dead_code_elimination` (итеративное удаление мёртвых чистых `Assign` с нечитаемым `dst`; `Eval`/`Call`/`Spawn`/`load.*`/`div`/`rem` не удаляются) и реестр `run_named_pass`; `pipeline.rs` (E62-01) — единый явный конвейер (`PASS_ORDER` — 10 стабильных ID в порядке `commutative_canonicalization`, `mul_add_fusion`, `left_spine_coalescing`, `select_diamond`, `loop_invariant_hoisting`, `latch_increment_deferral`, `constant_folding`, `algebraic_simplification`, `copy_propagation`, `dead_code_elimination`; `PipelineOptions` с `bounds_check`/`disabled`/`verify_each_pass`; `optimize_module` вызывается явно в `main`, а `--llm --explain` и `ir::opt::optimize*` идут через тот же конвейер, `lower` оптимизации не запускает); `inline.rs` (E58-04) — встраивание функций на IR; `loops.rs` + `plan.rs` (E58-05) — анализ естественных циклов по CFG, выбор стратегии по цели (12 причин/точные `span`) и lowering плана в IR-блоки с `avx.*`-операциями; журналы объяснений (E51-01): `loops::analyze_explained`/`run_explained` (`LoopExplanation`: `affected`/`target_forms`/`alias`/`alias_checked`), `inline::run_logged` (`InlineSite`), `opt::optimize_logged` (`PassSite`, 10 стабильных id IR-проходов) |
| `src/backend/mod.rs` | 58 | граница «frontend → backend» (этап 56): трейт `Backend` (`name`, `target`, `emit`, `emit_ir`), `Artifact`, `EmitOptions`, `active()` |
| `src/backend/x86_64/mod.rs` | 46 | backend `x86_64` (этап 56): `X86_64Backend`/`X86_64`, делегация в `codegen::lower::generate_ir` (единственный путь кодогена, E58-07) |
| `src/backend/x86_64/codegen.rs` | 369 | эмиссия операций/рантайма для IR-lowering (AST-кодоген удалён в E58-07; старый механизм `CAP_SCHEDULE`/продвижение слотов/LIFO-скретч-пул удалён в E61-04b): `eval_op` (171 архитектурная операция + понижение 5 переносимых `vec.*` в sse/avx), VEX/SSE/AES, рантайм-хелперы, `reason`-теги ошибок кодогенерации |
| `src/backend/x86_64/lower.rs` | 215 | вход в IR-lowering (E61-04, E62-01): `compute_layout` (тело цикла перед заголовком), `ir::verify` и вызов эмиттера `emit_ra::emit_module_ra`; оптимизации IR-проходов применяются явно в `main` конвейером `ir::pipeline`, `lower` их не запускает; старый путь понижения удалён в E61-04b |
| `src/backend/x86_64/regalloc.rs` | 3 451 | глобальный аллокатор регистров (E61-03): Linear Scan с «дырами» (active/inactive, сегменты `[start,end]`, IR не SSA), отдельные проходы GPR/XMM, `crosses_call` → callee-saved/спил, фиксированные ограничения и параллельные пересылки через скретч, `RegAllocMap`/`InstPlan` (`entry`/`pre`/`post`), `FRAME_ALIGN = 16`, детерминированный дамп |
| `src/backend/x86_64/emit_ra.rs` | 4 955 | эмиттер по `RegAllocMap` (E61-04a): операнды из регистров/кадров, `pre`/`post`/`entry`-пересылки, пролог/эпилог с сохранением только использованных callee-saved, `rsp` кратен 16, guard `--bounds-check` на скретчах, сохранение/восстановление `rdi`/`rsi` в `guard`, спец-понижения (`Select`/CF-чётность, `MulAddConst`), точечная свёртка одноразовых временных и адресов `[base+index*scale+disp]` |
| `src/backend/x86_64/abi.rs` | 58 | System V AMD64 и фиксированные ограничения (E61-02): `ARG_REGS`, `XMM_REGS`, `INT_RETURN`/`VEC_RETURN`, `DIV_LOW`/`DIV_HIGH`, `SHIFT_COUNT`, `ATOMIC_FIXED_REGS`, `SYSCALL_ARG_REGS`/`SYSCALL_RETURN`/`SYSCALL_CLOBBERS`, `SPAWN_REGS`/`SPAWN_CLOBBERS`, консервативные `CALL_GPR_CLOBBERS`/`CALL_VEC_CLOBBERS` |
| `src/backend/x86_64/registers.rs` | 52 | классификация векторных операций: `vec_mnemonic` |
| `src/backend/x86_64/runtime.rs` | 682 | asm-шаблоны рантайм-хелперов (`RT_CHECK_BOUNDS_HEAD`, `RT_PRINT_*`, `RT_MMAP_TABLE`, `MMAP_CAP`) |
| `src/platform/mod.rs` | 9 | платформенный слой (этап 56): ОС/ABI-зависимые части отдельно от backend |
| `src/platform/linux_x86_64.rs` | 118 | тулчейн linux/x86-64: `find_assembler`/`find_linker` (`SANDY_NASM`/`SANDY_LD`), `assemble` (`nasm -f elf64`), `link` (`ld`, `--strip`), `ToolRun` |
| `src/codegen.rs` | 10 | совместимый реэкспорт `backend::x86_64::codegen` (этап 56) |
| `src/main.rs` | 1 468 | CLI (`--llm`, `--context`, `--dump-capabilities`, `--diagnostics=json`, `--strip`, `--verify`, `--opt-report`, `--explain`, `--opt-disable`), справка в stdout, единый text/JSON-отчёт, `details` CLI/IO/TOOL; конвейер `sema → ir::build → ir::inline → ir::loops → ir::pipeline::optimize_module → backend::active().emit_ir` (флаг `--ir` удалён в E58-07), тулчейн — `platform::linux_x86_64` |
| `src/lib.rs` | 36 | библиотека компилятора: общие модули для CLI и эталонной модели |
| `src/interp.rs` | 1 388 | эталонная модель семантики: L1 (`eval`) и интерпретатор AST L2–L5 (`run_program`, `eval_hint` для `vec.*`, лимиты шагов и вывода) |
| `src/memory.rs` | 165 | модель памяти L3: регионы, `alloc_aligned` по месту вызова, read-only литералы, `MAX_MEMORY` |
| `src/simd.rs` | 769 | модель SIMD L4: `vec*` (включая `eval_vec` для слоя 1 `vec.*`), `sse.*`/`avx.*`/`aes.*`/`sse4.crc32_u64` |
| `src/limits.rs` | 303 | лимиты недоверенного ввода (этап 50): `read_source_limited` (жёсткий предел 2 МиБ, `E_IO` с `reason`), приватный `TempDir` (0700, RAII), `safe_stem`, `write_new` (без перезаписи/симлинков) |
| `src/verify.rs` | 1 907 | верификация и общий движок (этап 50): `run_elf_limited` (rlimit/таймаут/лимит вывода), `run_elf_io_limited` (argv/stdin, E63-01), `run_model_limited`, `compare_observables`, `collect_coverage`, отчёт схемы 1 `--llm --verify` с политикой `--allow-exec` и repro |
| `src/optreport.rs` | 249 | отчёт об оптимизациях (этап 57): `--llm --opt-report` схема 1 `kind: "optimization_report"` — `build`/`Options`, `strategy` (`avx_256`/`masked`/`reduction`/`scalar`), `estimated_speedup: null`; заметки — из `ir::loops::analyze` (E58-05/E58-07, `span`/причины прежние) |
| `src/explain.rs` | 554 | объяснение оптимизаций (этап 51, E51-02): `--llm --explain [<файл.sl>]` схема 1 `kind: "explain"` — `catalog()` (12 видов, 12 причин, 6 ограничений, `target`) и `build()`/`Options` (кандидаты с `affected`/`target_forms`/`alias`/`constraints`, `passes[]` со `sites` инлайна/IR, `constraints_for` — исчерпывающий маппинг 12 причин) |
| `src/bin/slref.rs` | 171 | CLI эталонного интерпретатора `slref` (L1–L5, `-- арг…`) |
| `src/slgen.rs` | 1 481 | генератор типизированных случайных программ (L1–L6; L4 включает переносимые `vec.*`) |
| `src/bin/slgen.rs` | 141 | CLI генератора `slgen` (`--seed`, `--level`, `--out`) |
| `src/bin/sldiff.rs` | 971 | differential-стенд `sldiff`: slgen L1–L6 → sandyc × 6 встроенных вариантов и пользовательских `--extra-variant` (pass-differential через `--opt-disable`) → ELF vs модель (общие примитивы `verify`), repro и минимизация (`.min.sl`) |
| `src/bin/slcmp.rs` | 2 205 | парный компаратор `slcmp` (этап 63, E63-01): baseline vs candidate на явных/сгенерированных входах (`--cases` JSON, `--inputs`/`--seed`), двойной прогон baseline, `--stderr-policy`, опциональный `--model` (сверка с `slref`), `--bounds-check`, отчёт схемы 1 `kind: "pair_compare"` (`full_equivalence: false`, `equivalence_basis: "tested_inputs"`), repro-пакет |
| `mcp/sandy-mcp` | — | MCP-сервер (этап 52, вне ядра компилятора): исполняемый stdlib-скрипт Python 3, JSON-RPC 2.0 stdio (`initialize`/`ping`/`tools/list`/`tools/call`), инструменты `dump_spec`/`context`/`check`/`compile`/`verify`/`explain` поверх CLI `sandyc` без изменения JSON, корень путей `--root`, политика `--allow-exec` только на сервере, таймаут/лимиты/коды ошибок (SPEC §10.7, `docs/ai/agent-integration.md`) |
| `docs/ai/` | — | каталог документации для AI-агента (этап 53, ARCH.md §11): `README.md` (индекс и компактный системный промпт), `language-overview.md`, генерируемые `language-spec.json`/`capabilities.json` (`scripts/ai-docs.py --write/--check`), `generation-guide.md`, `diagnostics.md`, `verification.md`, `optimization.md`, `agent-integration.md` и исполняемые `examples/` с `manifest.json` (7 корректных + 4 некорректных) |
| `tests/` | — | e2e по этапам 2–64, аудит, регрессия примеров, модель L1–L5 (`model_l1..l5`) и стенд (**596** интеграционных + 142 unit-тестов) |
| `SPEC.md` | — | языковой контракт и JSON-контракты — документация для LLM (цель — [`docs/spec/target-sandybridge.md`](docs/spec/target-sandybridge.md), платформа — [`docs/spec/platform-linux-x86_64.md`](docs/spec/platform-linux-x86_64.md)) |

Пайплайн (единственный, E58-07): `.sl` → лексер → парсер (AST) →
семантический анализ → **выход для `--check`** → построение и проверка
типизированного IR (`ir::build`+`ir::verify`) → `ir::inline` → `ir::loops`
(автовекторизация) → `ir::pipeline::optimize_module` (единый явный конвейер
10 IR-проходов в порядке `PASS_ORDER`; `--opt-disable <id,...>` отключает
перечисленные проходы) → NASM `.asm`
→ `nasm -f elf64` → `ld` → статический ELF без libc. Генерация `.asm` —
backend `x86_64` (`sandyc::backend`, `active().emit_ir`), вызов `nasm`/`ld` —
платформенный слой `src/platform/linux_x86_64.rs`. Старый AST-кодоген и
AST-оптимизации (`src/inline.rs`, `src/vectorize.rs`, `peephole.rs`, флаг
`--ir`) удалены в E58-07; `--ir` теперь неизвестная опция (код 2).

### Переносимые операции `vec.*` (E59-02, ADR-001)

Слой 1 языка — `vec.add`, `vec.mul`, `vec.load`, `vec.store`, `vec.splat` с
семантикой **по типу** (`vec4i`/`vec4f`/`vec8f`/`vec4d`), а не по регистру:
покоординатные сложение/умножение (у `vec4i` — по модулю 2^32), невыровненные
чтение/запись 16/32 байт, заполнение скаляром элемента. Слой 2 (`sse.*`/
`avx.*`/`aes.*`/`sse4.crc32c`) сохранён как архитектурное расширение. Тип `T`
определяется по векторному операнду и ожидаемому типу контекста (`let`/`set`/
`ret`/аргумент); в IR операция остаётся `vec.*`, на Sandy Bridge понижается в
те же `sse`/`avx`-инструкции без накладных расходов. На 128-битном target
`vec8f`/`vec4d` не запрещаются, а легализуются расщеплением на два 128-битных
регистра (`ir::types::requires_split`) — решение зафиксировано в
[`ADR-001`](docs/architecture/adr-001-vec-types-and-128bit-target.md).
`--dump-spec` поднят до схемы 4 (176 операций, `type_parameter`/
`type_arguments`); см. `SPEC.md` §6.15.

### Ключевые гарантии и оптимизации

* **Защита от `SIGILL`.** Целевой профиль — `x86-64-v2 + AVX 1.0 + SSE4.2 +
  AES-NI + PCLMULQDQ + POPCNT`; `AVX2`, `FMA`, `BMI1/2`, AVX-512 и `VAES`
  запрещены на уровне семантики. Отсюда побайтовый поиск идёт 128-битными
  `vpcmpeqb`, переменный сдвиг — только через `cl` (никаких `shlx`/`shrx`),
  индекс младшего бита — `bsf` вместо `tzcnt`, AES — `aesenc` вместо `vaesenc`.
  Ловушки реального Sandy Bridge (регистровая форма `vbroadcastss`, `vaesenc`)
  проверены на живом железе и закреплены тестами.
* **Глобальный аллокатор регистров (Linear Scan):** 14 GPR (9 caller-saved
  `rax`, `rcx`, `rdx`, `rsi`, `rdi`, `r8`–`r11` и 5 callee-saved `rbx`,
  `r12`–`r15`; скретч `rcx`/`r11` → 12 аллоцируемых) и 16 XMM/YMM (все
  caller-saved; скретч `xmm14`/`xmm15` → 14 аллоцируемых). Liveness и Live
  Intervals на типизированном IR (`src/ir/liveness.rs`), Linear Scan с «дырами»
  и spill (`src/backend/x86_64/regalloc.rs`, `RegAllocMap`), эмиттер
  `src/backend/x86_64/emit_ra.rs`. Живые через вызов целые интервалы
  получают callee-saved (пролог сохраняет только реально использованные),
  избыток и все XMM/YMM через вызов спиливаются в слоты кадра; `rsp` кратен 16
  перед `call`; старые `CAP_SCHEDULE`, промоция/пиннинг и LIFO-скретч-пул
  удалены (E61-04b).
* **До 98.3 % пика кремния** на одном ядре: 2 × 256-битных FP-операции за такт
  (порты 0 и 1) без FMA — 56.96 GFLOPS при 3.56 ГГц; замеренный максимум
  `projects/self_bench` — 52.7–56.0 GFLOPS.
* **Оптимизации:** инлайнинг `inline fn` и автоинлайнинг на IR, **in-place
  векторная аккумуляция** (`(set acc (op ... acc ...))` считается прямо в
  регистр `acc`, без `vmovaps` — это дало ×2 на горячем цикле `self_bench`),
  свёртка `imm32` и операндов памяти в одну инструкцию (точечная свёртка
  одноразовых временных и адресов `[base+index*scale+disp]` в `emit_ra.rs`,
  под `--bounds-check` отключена), `(i64.xor x x)` → `xor reg, reg`,
  *zero-latency* `vxorps`/`vxorpd`, выравнивание под кэш-линию 64 Б
  (`alloc_aligned`).
* **Автовекторизация элемент-wise циклов `f64`/`f32`:** скалярные циклы без
  перекрёстных зависимостей переписываются на IR в `vec4d`/`vec8f` (AVX 1.0)
  плюс скалярный хвост на `0..3`/`0..7` итераций. Преобразование бит-точное,
  инвариантные broadcast-ы выносятся до цикла, смещения `i*2/4/8` сворачиваются
  в `[base+idx*scale]`. Отключается флагом `--no-vec` и автоматически при
  `--bounds-check`.
* **Безопасность памяти по запросу:** `--bounds-check` вставляет проверку
  границ перед каждым `load.*`/`store.*`/`avx.load_*`/`avx.store_*`/`sse.*`/
  `atomic.*` (таблица `__rt_bufs`: буферы `alloc_aligned`, строковые литералы,
  точные диапазоны `argv` — таблица указателей и строки, `mmap`-регионы,
  заголовок стека `thread.spawn`, аргументы-буферы системных вызовов и futex).
  Выход за границу → `[sandyc] PANIC: memory
  out-of-bounds access` в stderr и код возврата **101**. Проверка стоит ~14
  тактов и не занимает регистров пула; без флага ассемблер байт-в-байт прежний.
* **100 % детерминизм:** все таблицы компилятора — `BTreeMap`/`BTreeSet`, метки
  выдаются монотонными счётчиками. Два прогона на одном исходнике дают
  байт-в-байт одинаковый `.asm` и ELF (тест `e2e_stage20`), в том числе с
  `--bounds-check`.
* **Нативный рантайм Linux** (19 системных вызовов + потоки и атомики, всё по
  System V AMD64 ABI): файловый ввод-вывод (`open`/`fstat`/`mmap`/`munmap`/
  `read`/`write`/`close`), аргументы командной строки (`argc`/`argv`),
  наносекундный таймер (`clock_gettime` + быстрый `time.now_ns`),
  потоки (`thread.spawn` = `clone`) и синхронизация (`futex_wait`/`wake`,
  атомики `lock xadd`, `cpu.pause`), сигналы (`rt_sigaction`, обязательный
  `SIGPIPE → SIG_IGN` для сокетов) и TCP/IPv4 (`socket`/`setsockopt`/`bind`/
  `listen`/`accept`).

## 2. Сводная таблица рекордов (Intel Xeon E3-1270, 4 ядра / 8 потоков, 3.56 ГГц)

| Задача | Результат |
|---|---|
| **Самоизмеряемое AVX-микроядро** `projects/self_bench`, `vec8f`, 1 ядро | **52.7–56.0 GFLOPS** за **45–48 мс** на 20 млн итераций — **98.3 %** теоретического пика одного ядра Sandy Bridge без FMA; время и GFLOPS считает сама программа через `time.now_ns` |
| **AES-128 на 4 ядрах** (`bench_mt`, AES-NI) | **17.6 ГБ/с** (8 ГБ за **0.465 с**), масштабирование **×3.84**, сверено с NIST FIPS 197 App. B |
| **Поиск подстроки по файлу** `projects/fastgrep` (SSE2 `vpcmpeqb` + `mmap`, 4 ядра) | **7.9 ГБ/с**: 256 МиБ за **0.034 с**, **в 4.8 раза** быстрее GNU `grep` (0.162 с); число совпадений совпадает с `grep -c` |
| **Интегрирование π** (`bench_pi`, `vec4d` + компенсация Кэхена, 4 ядра) | **100 000 000** интервалов за **0.099 с** (~1 млрд/с), точность **3.141592653589793** (15 знаков) |
| **Инференс MLP `64→64→8`** `projects/mlp_engine` (4 ядра) | **8 547 009** инференсов/с (**0.117 µs** на инференс, **78.8 GFLOPS**, IPC 2.24) |
| **ML-рантайм** `projects/ml_runtime`: обучение → `model.slm` → инференс из `mmap` | экспорт **0.039–0.044 с** (18 752 байта, CRC32C `0x316d9cc8`), инференс **1 000 000 проходов за 0.122 с** (**8.2 млн/с, 75 GFLOPS**) zero-copy из отображённой страницы; порча одного бита → `exit 2` за ~1 мс |
| **Обучение MLP с нуля** `projects/mlp_train` (backprop + mini-batch SGD, 4 ядра) | **400 000** примеров/с (**0.040 с** на 16 000), MSE **0.537 → 0.000466**, точность **12.5 % → 100 %** |
| **4K-рендерер Мандельброта** `projects/mandelbrot` (`3840×2160`, 4 ядра) | **0.109 с** на кадр (**76.1 Mpx/s**, 602 972 374 итерации, PPM P6 — 24 883 217 байт) |
| **Видео-зум Мандельброта** `projects/mandelbrot_zoom` (`1920×1080`, `vec4d`, 4 ядра) | **3.92 FPS** (**255 мс/кадр**), 180 кадров потоком в `ffmpeg` → H.264 1080p30 |
| **3D-трассировщик Уиттеда** `projects/raytracer` (`1920×1080`, `vec8f`, 4 ядра) | **0.188 с** на кадр (**11.0 MRays/s**, **242 млн** тестов пересечения/с, 3 отскока, тени, блики Фонга) |
| **HTTP/1.1 сервер** `projects/http_server` (голые сокеты, 4 воркера) | **39 058 RPS** (96 000 запросов за 2.458 с, 0 ошибок, 31.6 МиБ/с) при **8.6 % CPU** сервера — упор в клиента |
| **Аудиосинтезатор** `projects/synth` (`vec8f`, 4 партии + LFO-фильтр + стерео-дилей) | **74–88 мс** на 16-секундный стереотрек 48 кГц / 16 бит — **204× быстрее реального времени**, WAV 3 072 044 байта |
| **N-body: столкновение галактик** `projects/nbody` (2048 тел, `vec4d`, 4 ядра) | **5 033 164 800** взаимодействий за **13.6 с** (**0.37 GInteractions/s**, **7.0 GFLOPS**), дрейф энергии **2.8·10⁻⁴** за 1200 шагов Velocity Verlet; 300 кадров 1280×720 потоком в `ffmpeg` → mp4 10 с |

Методика: `taskset -c 0-3` (физические ядра 0–3, не HT-соседи), минимум из 5–7
прогонов, `perf stat` для тактов и инструкций; `self_bench` однопоточный —
`taskset -c 1`. При фоновой нагрузке те же тесты дают на 5–10 % хуже.

### Этап 30: скалярный кодоген против gcc

Регрессионный стенд `bench/vs_c` (3 бенчмарка против gcc -O2/-O3/-novec,
`check.py` не пускает кодоген, ставший хуже эталона). Скалярный целочисленный
цикл после складки `and`+`cmp` → `test`, записи результата прямо в регистр
переменной, отложенного инкремента счётчика и `shl`/`lea` вместо `imul`:
**паритет с gcc -O2 по тактам** (b1_int: 401 млн против 403 млн, 0.1089 с
против 0.1099 с); ветвистый b3_collatz — с 2.18× до **1.63×** отставания
(9.87 → 6.88 инструкции на шаг). Векторный код не изменился, fastgrep −4 %
инструкций. Полные таблицы: [`docs/results.md`](docs/results.md);
исторический отчёт этапа 30 — [`bench/vs_c/RESULTS.md`](bench/vs_c/RESULTS.md),
актуальный стенд — генерируемый `bench/vs_c/REPORT.md`.

### Этап 31: автовекторизация `f64`/`f32` против gcc

Скалярные циклы `y = a*x + y` (64К `f64`, 3000 проходов) и `y = a*x + b`
(128К `f32`, 3000 проходов) без единого ручного `vec4d`/`vec8f` в исходнике
обгоняют `gcc -O2` по тактам (`taskset -c 2`, минимум из 7 прогонов):

| Бенчмарк | SandyLang (такты / время) | `gcc -O2` | `gcc -O3 -march=sandybridge` |
|---|---|---|---|
| `b4_axpy_f64` | **388 млн / 0.1071 с** | 412 млн (Sandy быстрее на **6 %**) | 585 млн (Sandy быстрее на **34 %**) |
| `b5_scale_f32` | **342 млн / 0.0947 с** | 369 млн (Sandy быстрее на **7 %**) | 372 млн (Sandy быстрее на **8 %**) |

Вывод SandyLang совпал бит-в-бит со всеми тремя вариантами gcc на b1–b5;
AVX2/FMA/BMI в сгенерированном коде нет.

### Этап 32: редукции сумм (`--vec-reduce`) и ветвления через AVX-маски

В язык добавлены скалярные сравнения `f64.lt|le|gt|ge|eq|ne` и `f32.*`
(`vcomisd/ss` + `setcc` + `movzx`, строгое IEEE-754 для NaN/±0.0/±inf) и
AVX-интринсики `avx.blendv_pd`, `avx.max_pd`/`min_pd`, `avx.or_ps/pd`,
`avx.xor_ps/pd`, `avx.all_ones_ps/pd`, `avx.cmp_eq/ne/le/ge_*`.

`vectorize` переписывает `if` с float-условиями в `vcmppd/ps` + `vblendvpd/ps`
(бит-точно, по умолчанию), а суммы и скалярные произведения — в 4 независимых
YMM-аккумулятора под флагом `--vec-reduce` (разрешает реассоциацию сложения float):

| Бенчмарк | SandyLang (такты / время) | `--no-vec` | `gcc -O2` | `gcc -O3 -march=sandybridge` |
|---|---|---|---|---|
| `b6_dot_f64` (`--vec-reduce`) | **330 млн / 0.0937 с** | 598 млн (ускорение **1.81×**) | 593 млн (Sandy быстрее на **44 %**) | 592 млн |
| `b7_mask_f32` (по умолчанию, бит-точно) | **398 млн / 0.1134 с** | 3 494 млн (ускорение **8.77×**) | 1 637 млн (Sandy быстрее на **76 %**) | 1 643 млн |

### Этап 33: автоинлайнинг и безветвистый выбор через `cmov`

Малые целочисленные функции без рекурсии и `thread.spawn` встраиваются
автоматически за несколько проходов с ограничением роста тела; явные
`inline fn` работают как раньше. Автоинлайнинг отключается флагом
`--no-inline`. Простые ромбы `(if c (set x a) (else (set x b)))` с чистыми
целочисленными ветвями компилируются через `cmov`; деление, обращения к памяти
и `--bounds-check` оставляют обычные переходы. Для проверки чётности со сдвигом
`x >>= 1` используется CF после `shr`, а `3n+1` вычисляется одной `lea`.

| Бенчмарк | SandyLang (такты / время) | `gcc -O2` | Sandy / gcc |
|---|---|---|---|
| `b3_collatz` | **713 888 840 / 0.2014 с** | 615 667 589 | **1.160×** |

Регрессионный стенд b1–b7 прошёл `check.py`; полные цифры и проверки проектов —
в [`docs/results.md`](docs/results.md) и генерируемом `bench/vs_c/REPORT.md`
(история — [`bench/vs_c/RESULTS.md`](bench/vs_c/RESULTS.md)).

### Этапы 36–37: аудит корректности и исправление P1-дефектов

Аудит ([`docs/audit-stage-36.md`](docs/audit-stage-36.md)) подтвердил пять
дефектов; четыре критических закрыты регрессиями этапа 37:

* `int_bin` при исчерпании пула GPR (тогда 9 caller-saved) вычислял
  `and/or/xor` как вычитание;
* свёрнутые memory-операнды обходили `--bounds-check` — под флагом
  складка загрузок в арифметику/векторные инструкции отключена;
* автовекторизация считала разные имена указателей независимыми — теперь
  учитывается происхождение (`alloc_aligned` + `ptr.add`) и пересечение
  диапазонов, иначе отказ `possible_alias`;
* условие векторного цикла `N - lanes` переполнялось при `N` около `i64::MIN`.

A36-05 (окно argv 128 КБ) перенесён в этап 38 и закрыт там: под `--bounds-check`
argv регистрируется точно (таблица указателей `[rsp0, rsp0+8·(argc+1))` и
диапазон строк `[min, max+strlen+1)`), валидный argv любого размера проходит
(`2×100 000` байт), а чтение за концом строки — PANIC 101
(`tests/e2e_stage38.rs`, 8 тестов). Быстрый режим не изменился: `.asm` и ELF
b1–b7 совпадают с этапом 37 байт-в-байт; под `--bounds-check` инструкции b1–b7
изменились на ≤0.00002 %, такты в шуме. В этапе 37 инструкции b1–b7 в быстром
режиме отличались на ≤0.03 %, такты в пределах шума; `--bounds-check` на
`b2_dot` стал на 91.7 % дороже по инструкциям (закрыты 8 свёрнутых загрузок),
выводы всех режимов совпадают.

В этапе 38 (пункт 2) аудит `--bounds-check` закрыл пробелы: проверяются
указатели-буферы `sys.write`/`read`/`fstat`/`getdents64`/`bind`/`connect`/
`setsockopt`/`accept` и futex, заголовок стека `thread.spawn`, диапазон
`sys.munmap` внутри живого отображения; таблица `mmap` получила спинлок,
seqlock и id записей (ABA при переиспользовании адреса ядром) — параллельные
`mmap`/`munmap` больше не дают ложный PANIC. Гарантии и ограничения
зафиксированы в `SPEC.md` §7.2; 26 регрессий `tests/e2e_stage38.rs` и стресс
в `tests/audit_concurrency.rs`. Быстрый режим b1–b7 совпал с этапом 37
байт-в-байт; под флагом цена seqlock на горячем mmap (`fastgrep`) — +3.0 %
инструкций.

В этапе 38 (пункт 3) проверены атомарные операции, порядок доступа, futex и
потоки: подтверждённых дефектов не найдено, контракты зафиксированы в
`SPEC.md` §6.14 (`thread.spawn` возвращает `tid > 0` или `-errno`, join и
детекции завершения нет, `sys.exit` в воркере и в главном — `exit_group`;
futex возвращает `-errno`, слово 32-битное с выравниванием по 4, `val`
усекается до 32 бит; `guard`/`align_guard` не расходуют пул). Тесты:
`tests/e2e_stage38.rs` — 31, `tests/audit_concurrency.rs` — 13 (стресс-тесты
×10 повторов с внешним сторожем 20 с на прогон); всего 313 тестов.

Этап 38 завершён приёмочным прогоном: 40/40 сборок проектов и примеров в двух
режимах, выводы fast и bc совпали на ключевых проектах, `audit_concurrency`
130/130 (13 × 10), `bench/vs_c` (build, check, run_bench) без регрессий,
детерминизм `.asm`/ELF и 0 запрещённых инструкций Sandy Bridge.

Этап 39 (завершён 20.12.2026): зафиксирована семантика эталонной
модели (`SPEC.md` §13), компилятор вынесен в библиотеку `sandyc`
(`src/lib.rs`); модель L1 (`interp::eval`) сверена с Rust-эталоном и нативным
исполнением 2305 выражений (`tests/model_l1.rs`), интерпретатор `slref`
(L2: `let`/`set`, `if`/`else`, `while`, функции, `ret`, `inline fn`,
`print.*`, `sys.exit`) совпадает с нативным выводом и кодом возврата, trap
даёт `SIGFPE`, лимит шагов и неподдерживаемые операции — отдельные коды
(`tests/model_l2.rs`). Генератор `slgen` (L1–L2) и стенд `sldiff` сверяют
программы с моделью и вариантами компиляции (`default`, `--no-vec`,
`--no-inline`, `--vec-reduce`, `--bounds-check`) по 150 seed-ам на уровень
без расхождений; стенд нашёл реальный дефект кодогена — встроенные
`__inl_*`-временные оставались прижатыми до конца функции, и 7 вызовов
малой функции исчерпывали пул скретч-регистров (исправлено, регрессии в
`tests/e2e_stage39.rs`).

Пункт 4 этапа 39 расширил модель и генератор на L3–L5: память
(`src/memory.rs`: регионы, `alloc_aligned` по месту вызова, read-only
литералы; `tests/model_l3.rs`), SIMD/AES/CRC32C (`src/simd.rs`;
`tests/model_l4.rs`, включая порядок `aes.dec` `InvMixColumns →
AddRoundKey` как у CPU и `avx.rsqrt_ps` = `Unsupported`) и однопоточные
`atomic.*` (`tests/model_l5.rs`). `sldiff` сохраняет минимизированный
failing case (`seed-<S>-L<L>.min.sl` — ddmin по функциям и строкам);
150 seed-ов × 5 уровней × 5 вариантов — 0 расхождений. Модель L3 нашла ещё
один дефект: автоинлайнинг функции с `alloc_aligned` размножал статический
буфер (default `42 0` против `--no-inline` `42 42`) — такие функции больше
не встраиваются, явный `inline fn` с `alloc_aligned` отвергается sema
(регрессия `inline_does_not_duplicate_static_buffers`).

Закрытие этапа 39 (приёмка): `cargo fmt --check` чист, `cargo test` —
**321 passed**, 0 failed, 48 suites (2 unit + 319 интеграционных, ~16.5 с;
ограниченный differential-прогон L1–L5 внутри `cargo test` — `e2e_stage39`,
~1.9 с); расширенный прогон `scripts/diff-fuzz.sh` — 150 seed-ов × 5 уровней ×
5 вариантов компиляции, 0 расхождений; 40/40 сборок проектов и примеров в двух
режимах; `.asm` `examples/03_vec8f.sl` и `--dump-spec` (md5
`5513233ceef03ce3048e3af86c261167`) побайтово совпали с `1de57cd`; модель
(`interp.rs`/`memory.rs`/`simd.rs`) не обращается к `codegen`/`vectorize`/
`inline`. A36-06 из аудита этапа 36 закрыт; каталог репро —
`docs/repro/stage39/README.md`.

Этап 40 (завершён 21.12.2026): обязательные проверки автоматизированы —
`rust-toolchain.toml` (Rust 1.100.1), `scripts/ci.sh`, `scripts/check-elf.py`
(ELF64 `EXEC` без libc + 0 запрещённых инструкций Sandy Bridge),
`scripts/check-determinism.sh` (`.asm` и ELF двух прогонов на `fastgrep` и
`mlp_engine` в обоих режимах), `scripts/check-sandybridge.sh` (гейт по флагам
CPU + полный прогон), `.github/workflows/ci.yml` (push/PR, артефакт `ci-repro`
при падении) и `docs/ci.md`. Чистый клон проходит `scripts/ci.sh`: **326
passed**, 0 failed, 49 suites; 40/40 сборок, ELF/ISA — нарушений 0,
детерминизм подтверждён, ограниченный differential L1–L5 — 0 расхождений;
первый прогон в GitHub Actions — success за 1 мин 09 с (ubuntu-24.04,
Rust 1.100.1, NASM 2.16.01); A36-08 закрыт.

Этап 41 (завершён 21.12.2026): стенд `bench/vs_c` стал переносимым и
воспроизводимым — единая команда `python3 bench/vs_c/run_all.py` (входы →
сборка 7 × 6 → замер → гейт), вариант `gcc -O2 -march=sandybridge` добавлен
к `-O3 -march=sandybridge`; для каждой пары (бенчмарк, вариант) измеряются
раздельно время компиляции, время исполнения, размер ELF, инструкции/такты
(`perf stat` по одному событию), IPC и пиковый RSS (`VmHWM`), с медианой,
min/max и разбросом; условия запуска (CPU, ядро, версии инструментов,
git-ревизия) и проверка совпадения вывода — в `results.json` и `REPORT.md`.
`check.py` покрывает все 7 бенчмарков, `baseline.json` переснят на текущем
компиляторе. Фактический прогон с чистого дерева (`35095cd`): 208.7 с,
вывод всех 42 бинарников совпал с `c_O2` (b6 — допуск 1e-12), гейт пройден;
`tests/e2e_stage41.rs` — 3 теста; всего 329 тестов, 50 suites. A36-10 закрыт.

Этап 42 (завершён 21.12.2026): оптимизации кодогена Sandy Bridge — свёртка
константной границы векторного цикла (O1), складка загрузок в VEX-арифметику
через scaled-индекс (O2), прямые `vextractf128`/`vcvtss2sd` без 256-битных
`vmovaps` (O3), один нулевой вектор на цикл для отложенных аккумуляторов (O4).
Итог по медианам относительно этапа 41: инструкции b4 `492.2M → 295.5M`
(паритет с gcc), b5 `443.5M → 296.1M` (паритет), b2 `319.8M → 287.0M`
(−10.3 %), b6 `307.6M → 184.8M`, b7 `640.2M → 541.8M`; такты не хуже
(±1 %), b4/b5/b2/b1 в паритете с `gcc -O2 -march=sandybridge` (0.988–1.007×),
b3_collatz без изменений (1.160× — peeling Collatz специфичен, зафиксировано
как отрицательный результат). Выводы проектов старого и нового компилятора
совпали (PPM, WAV, stdout, модель `ml_runtime`); `tests/e2e_stage42.rs` —
5 тестов, всего 334 теста, 51 suite; `baseline.json` переснят.

Этап 43 (завершён 21.12.2026): аудит и укрепление
автовекторизации. Пункт 1: исправлены спекулятивные загрузки в условных
ветвях маски (новая причина отказа `conditional_load`, ранее SIGSEGV при
рабочем `--no-vec`) и условная редукция с лишними операциями в ветви (молча
теряла слагаемые); `tests/e2e_stage43.rs` — 5 тестов (3 из 5 падают на
`1949ccb`). Пункт 2: знак нуля редукций (`-0.0` как аддитивная единица
вектора, `blendv` для неактивных ланок маски, `is_const_zero` по битам),
`affine`-умножение двух инвариантов больше не свёртывается в сложение
(раньше адрес уезжал), trap-конверсии `i64.div/rem` и инвариантные загрузки
не выносятся до цикла (не падают SIGFPE/SIGSEGV при нуле итераций/ложной
ветви), хвост редукции `0..step-1` и невыровненные базы описаны в SPEC §8.1;
`tests/e2e_stage43_semantics.rs` — 9 тестов (4 из 9 падают на `e1d411a`).
Добавлены `docs/audit-stage-43.md`, `docs/plans/stage-43.md`, репро в
`docs/repro/stage43/`; причина `conditional_load` в `--dump-spec`/SPEC §9.3
(тогда стабильных причин стало 10; пункт 4 добавил ещё две). Пункт 3: `slgen` уровень L6 (маски, редукции, хвосты,
алиасы, границы N), в `sldiff` вариант `no-vec-reduce` (`--no-vec
--vec-reduce`) и 6 вариантов по умолчанию; целевые прогоны
`tests/e2e_stage43_diff.rs` (пять вариантов против модели на масках/редукциях/
хвостах/алиасах/граничных N), мутационная проверка L6 на `e1d411a` (минимизация
183→19 строк, `docs/repro/stage43/sldiff-old-e1d411a/`); `sldiff --level 6`
— 0 расхождений (30 seed-ов × 6 вариантов). Пункт 4: в заметки
`optimizations` добавлены смысловая категория (`applied`/`unsafe`/
`unsupported`/`not_implemented`), точный `span` операции/выражения внутри
цикла и `loop_span` самого `while`; добавлены коды
`not_implemented_integer_elementwise` и `not_implemented_float_to_int`,
стабильные 10 причин и схема JSON v1 сохранены (`--dump-spec` — 4 категории/
12 причин); `tests/e2e_stage43_diag.rs` — 2 теста (на `3f0f163` оба падают).
Пункт 5: новых видов векторизации за этап не добавлялось — набор применённых
причин заморожен (3 `applied_*`, 9 причин отказа; инвариант
`point5_no_new_vectorization_kinds` в `e2e_stage43_diag.rs`), целочисленные
циклы и float→int остаются скалярными с кодами `not_implemented_*`. Итог
приёмки: 354 теста, 55 suites; `scripts/ci.sh` — `CI OK` (40/40 сборок,
ELF/ISA 0, детерминизм, `sldiff` L1–L6), `audit_concurrency` 13×10=130/130,
`run_all.py` 226.1 с — `check.py` все 7 бенчмарков в допуске (инструкции
1.000×, такты 1.004–1.024× к baseline); GitHub Actions run 50866231635
(`8e7f8a5`) — success.

Этап 44 (завершён 22.12.2026): стабилизация машинного интерфейса для LLM.
Схема JSON-отчёта обновлена до версии 2: у диагностики появились `kind`
(19 семантических типов, отображение `code → kind` зафиксировано), явное
перечисление `severity`, `details` с машинным контекстом (builtin и
пользовательские ошибки типов, арность, неизвестные имена/операции,
запрещённые инструкции с `feature`, аргументы, лексер/парсер/инструменты) и
непустая `recommendation`, вычисляемая из `code` и `details`
(`recommendation_for`), а не из текста сообщения; порядок полей — `code`,
`kind`, `severity`, `stage`, `message`, `span`, `details`, `recommendation`.
Добавлен флаг `--llm` (то же, что `--diagnostics=json` для сборки; конфликты с
`--diagnostics=text` и `--dump-spec` — `E_CLI_CONFLICT`, ошибки CLI — один
JSON-объект и код 2). Справка `-h`/`--help` печатается в stdout с кодом 0 в
любом режиме. Манифест `--dump-spec` версии 2: `spec_version` 2,
`report_schema_version` 2, `diagnostic_catalog` (23 записи:
`code`/`kind`/`severity`/`stage`/`recommendation`) и `optimization_catalog`
(12 пар `reason`/`category`). Поля `optimizations` и текстовый режим не
менялись; кодоген и векторизация не тронуты — `.asm` 27 исходников
(`examples/`, `projects/`, b1–b7) побайтово совпал с `726a2c7`.
`tests/e2e_stage44.rs` — 6 тестов, всего 363 теста (358 интеграционных +
5 unit), 56 suites; `scripts/ci.sh` — `CI OK` (40/40 сборок, ELF/ISA 0,
детерминизм, `sldiff` L1–L6), `check.py` — 7/7 в допуске, GitHub Actions
run 51065160532 (`b5f1c92`) — success.

Этап 45 (завершён 22.12.2026): документация, статус и контрольный релиз
`v3.0.0`. Созданы [`STATUS.md`](STATUS.md) (возможности, ограничения, техдолг,
покрытие, приоритеты) и `scripts/status.py` (`--write` перегенерирует
детерминированные блоки `facts`/`bench`, `--check` сверяет `facts` с
`--dump-spec` и списком тестов и включён шагом в `scripts/ci.sh`); синхронизированы
ссылки и исторические пометки в `README.md`, `docs/README.md`,
`docs/technical-audit.md`, `docs/ci.md`, `bench/vs_c/RESULTS.md`, исправлены
`AGENTS.md`; закрыт документационный долг `A36-09` (сверка `SPEC.md` §7.1–7.2,
§8.1, §9, §10, §11 с кодом и тестами — расхождений не найдено). Версия `3.0.0`
синхронна в `Cargo.toml`, `Cargo.lock`, справке `-h` и заголовке README;
аннотированный тег `v3.0.0` — на релизном коммите. `tests/e2e_stage45.rs` —
5 тестов, всего 368 тестов (363 интеграционных + 5 unit), 57 suites;
`scripts/ci.sh` — `CI OK` (40/40 сборок, ELF/ISA 0, детерминизм, `sldiff` L1–L6,
`status.py --check`), `check.py` — 7/7 в допуске, `.asm` 27 исходников
побайтово совпал с `3a7c344` (кодоген не менялся).

Этап 46 (завершён 22.12.2026): аудит AI-native соответствия
[`ARCH.md`](ARCH.md) §4–§12 и реестр пробелов `A46-01…A46-12` (4 P1, 6 P2,
2 P3) — отчёт [`docs/audit-stage-46.md`](docs/audit-stage-46.md). Baseline
`v3.0.0` воспроизведён: `--dump-spec` 20 643 Б sha256 `2661a756…`, 27 `.asm`
sha256 `96772997…`, `scripts/ci.sh` — `CI OK`, `check.py` — 7/7. Подтверждены
живыми пробами: отсутствие `--verify`/`--explain`/`--context`/
`--dump-capabilities`/`--compile` (код 2, `E_CLI_USAGE`), конфликт
`--llm --dump-spec`, пустые `details` у части диагностик и каскады, а также
SIGABRT компилятора на 50 000 вложенных выражений. Зафиксированы политика
схем 2 → 3 и последовательность этапов 47–53; кодоген, ABI и JSON-схемы не
менялись. `tests/e2e_stage46.rs` — 3 теста, всего 371 тест (366
интеграционных + 5 unit), 58 suites.

Этап 47 (завершён 22.12.2026): полная машиночитаемая спецификация —
`--dump-spec` схемы 3 (`spec_version` 3): старые 12 ключей и порядок
сохранены, добавлены `grammar`, `semantics`, `memory`, `limits`,
`vectorization`, `unsupported`, `capabilities`; у операций появилась
`category`, у каталога диагностик — `stages` (`assemble`+`link` для
`E_TOOL_*`). `--llm --dump-spec` разрешён (A46-11). Единый источник истины —
структуры и константы компилятора (`parser::MAX_NESTING`, `sema::MAX_*_PARAMS`,
`codegen::MMAP_CAP`, `interp::DEFAULT_MAX_STEPS`/`MAX_CALL_DEPTH`,
`spec::DEFAULT_SLDIFF_*`); согласованность с компилятором и `SPEC.md`
проверяет `tests/e2e_stage47.rs` (5 тестов), всего 377 тестов (372
интеграционных + 5 unit), 59 suites. Кодоген, ABI и JSON-отчёт схемы 2 не
менялись; `.asm` 27 исходников побайтово совпал с baseline `96772997…`.

Этап 48 (завершён 23.12.2026): контекстная помощь для LLM — `--llm --context
[<файл.sl>] [--token-budget N]` (схема 1: 12 разделов глобального контекста
`target`/`limits`/`grammar`/`types`/`rules`/`memory`/`vectorization`/
`unsupported`/`diagnostics_catalog`/`operations`/`examples`/`source`, локальный
`source` с функциями, переменными, `used_operations`, `relevant_operations`,
`called_functions` и явными `unknown_operations`, 5 встроенных исполняемых
примеров) и `--dump-capabilities` (схема 1, совпадает с
`--dump-spec.capabilities`). Формула оценки токенов — `ceil(len_utf8(JSON)/4)`,
диапазон `256..=200000` (по умолчанию 4000),
детерминированное усечение по 13 приоритетам с `truncated_sections`. Манифест
`--dump-spec` схемы 3 сохранил структуру: изменились только
`capabilities.context`/`dump_capabilities` (`true`) и `unsupported.ai_commands`
— 37 145 Б, sha256 `45e5d93b…`. Закрыты `A46-02`, `A46-09`, частично
`A46-10`; новый `src/context.rs` и `tests/e2e_stage48.rs` (7 тестов), всего
384 теста (379 интеграционных + 5 unit), 60 suites; `.asm` 27 исходников
побайтово совпал с `96772997…` (кодоген не менялся).

Этап 49 (завершён 23.12.2026): схема отчёта 3 (`report_schema_version` 3) —
у каждой диагностики массив структурированных `suggestions` (`kind`,
`description`, `safe`, `certainty`, `example`; 21 вид `SuggestionKind`;
`safe=true` только для снятия `inline`), вычисляемый из `code` и `details`
без чтения `message`; у всех 22 кодов непустые `details` (`reason`-теги,
`option`/`argument`/`value`, `flag`/`conflicts_with`, `operation`/`path`,
`prefix`, `expected`/`found_kind`/`found`, `did_you_mean`, `first_line`/
`first_column`, `after_line`/`after_column`, `env`). Каскады устранены:
ошибки типизации не считаются завершением потока, `void`/зарезервированные
объявления не порождают вторичных ошибок, на битую форму верхнего уровня —
одна синтаксическая диагностика (независимые ошибки сохранены). Новый
`src/suggestions.rs`; `--dump-spec` сохранил структуру и каталоги
(`spec_version` 3, `report_schema_version` 3, 37 145 Б, sha256 `f1a68f04…`;
A/B-дифф — две замены `2`→`3`); закрыт `A46-05`, частично `A46-10`; новый
`tests/e2e_stage49.rs` (7 тестов), всего 394 теста (386 интеграционных +
8 unit), 61 suite; `.asm` 27 исходников побайтово совпал с `96772997…`.

Этап 58, E58-01 (закрыт 25.12.2026): ядро типизированного IR `src/ir/`
(7 файлов: `mod.rs`, `types.rs`, `inst.rs`, `block.rs`, `builder.rs`,
`verify.rs`, `dump.rs`). `Module`/`Func`/`Slot`/`Const`/`Operand`/`Rvalue`/
`InstKind`, `Block`/`Term` и CFG-обходы; `build` — `AST → IR` с сохранением
порядка вычислений и trap-поведения (`if`/`while` → блоки, `Eval`+
`Unreachable` для `!`, удаление недостижимых блоков); `verify` — 21 код
ошибки (типы, арность, неизвестные/запрещённые целью операции, терминаторы,
достижимость, определённость чтения); `dump` — детерминированный дамп.
`sema::unsupported_feature` — обёртка над `hint_unsupported`; `check_ir()` в
`src/main.rs` после `inline`/`vectorize` перед `backend::active().emit`
(ошибка IR → внутренняя ошибка кодогенерации с `details.reason`
`ir_build_failed`/`ir_verify_failed`; `E_CODEGEN` исключён из публичного
каталога в E61-04a).

Этап 58, E58-02 (закрыт 25.12.2026): понижение IR → x86_64 и флаг `--ir`.
`src/backend/x86_64/lower.rs` (`codegen::lower::generate_ir`) читает
`ir::Module` и эмитит NASM: `Assign`/`Eval` вычисляют `Rvalue` в скретч-пул
(та же эмиссия 171 операции, рантайм-хелперы и `alloc_aligned`, что у
AST-кодогена), слоты IR — в кадре `[rbp-N]` (векторные слоты выровнены на 16
байт — это нужно legacy-форме `aesenc xmm, m128`), блоки — метки
`__ir_bb_<fn>_<id>`, терминаторы `jmp`/`jnz`/`leave; ret`, `Unreachable`
после `sys.exit` без эпилога. `Backend::emit_ir` + `--ir` в CLI (конфликты —
как у прочих флагов кодогена). Побайтовый baseline пути `--ir` и измеренный
оверхед (стек вместо прижатых регистров и промоции циклов: `b2_dot` 9.7×,
`b6_dot_f64` 5.9× — предмет E58-03…E58-06) — `docs/results.md`;
`tests/e2e_stage58.rs` (13 тестов) + 8 unit-тестов `src/ir`; всего 475 теста
(447 интеграционных + 28 unit), 68 suites, `src` — 42 файла.

Этап 58, E58-03 (закрыт 25.12.2026): AST-оптимизации кодогена → IR-проходы.
`src/ir/opt.rs` (`pub mod opt`, `optimize(&mut Module) -> Stats`) переносит в
типизированное IR аналоги `vec_swap` (`canonicalize_commutative` — приёмник
коммутативной векторной операции слева), `mul_scale` (`fuse_mul_add`:
`i64.mul`+`i64.add` с `3/5/9` → `Rvalue::MulAddConst`), `left_spine_only`
(`coalesce_left_spine` — цепочка через темп в in-place присваивания),
`int_pure`/`cmov_rombus` (`select_diamonds`: чистый целочисленный ромб
`if/else` → `Rvalue::Select`), `zero_add_arms` (`hoist_loop_invariants` —
подъём цикло-инвариантных чистых нетрапящих инструкций, включая нулевой
broadcast, в preheader). Верификатор/дамп/lowering знают `Select` и
`MulAddConst` (`test`+`cmovnz`, `lea` с масштабом), `generate_ir` прогоняет
`optimize` и повторный `verify`. Путь по умолчанию (AST-кодоген) байт-в-байт
не изменился (`.asm` 29/29 = `0cc6fde1…`), `--dump-spec` 37 389 Б
`89ee73d8…`; `--ir` с проходами даёт то же поведение (29/29); сводный sha256
`.asm` `--ir` 29 файлов — `00d033f1…` (20/29 файлов изменились, `02_while_sum`
и `03_vec8f` golden прежние). `tests/e2e_stage58.rs` (15 тестов) + 13
unit-тестов `src/ir`; всего 482 теста (449 интеграционных + 33 unit),
68 suites, `src` — 43 файла.

Этап 58, E58-04 (закрыт 25.12.2026): `inline` → IR-инлайн. `src/ir/inline.rs`
(`ir::inline::run(&mut Module, Options { auto_inline }) -> usize`) раскрывает
`Rvalue::Call` уже в типизированном IR: явные `inline fn` встраиваются всегда
и удаляются, автоинлайнинг малых функций повторяет правила AST-версии
(не `_start`, не воркеры `thread.spawn`, не рекурсивные, без
`thread.spawn`/`alloc_aligned`, целочисленная сигнатура, ≤ одного `ret`,
оценка `body_cost ≤ 20`, бюджет роста `2×`). Клоны слотов/блоков получают
префикс `__inl_<id>_`, параметры — копии аргументов, `Term::Ret` заменяется
копией возврата и переходом в блок продолжения; недостижимые продолжения
после функций без возврата удаляются с перенумерацией. На пути `--ir`
AST-инлайн пропускается (`main.rs`), IR-инлайн выполняется после `check_ir`
и повторно верифицируется; путь по умолчанию (AST-инлайн + AST-кодоген)
байт-в-байт не изменился (`.asm` 29/29 = `0cc6fde1…`, `--dump-spec` 37 389 Б
`89ee73d8…`). `--ir` эквивалентен по поведению (29/29 исходников, `sldiff`
L1–L6 24/24), изменились 12/29 `.asm` `--ir` (только программы с
встраиванием; остальные 17 — прежние), сводный sha256 — `9de8c003…`.
`tests/e2e_stage58.rs` (17 тестов) + 17 unit-тестов `src/ir`; всего 488
тестов (451 интеграционный + 37 unit), 68 suites, `src` — 44 файла.

Этап 58, E58-05 (закрыт 25.12.2026): `vectorize` → `ir::loops` + `ir::plan` +
lowering. `src/ir/loops.rs` находит естественные циклы по CFG IR, восстанавливает
тело в `Val`/`StmtIr` и раскладывает план в IR-блоки (`vec_enter`/`vec_header`/
`vec_body`/`vec_exit`/финализация редукции, broadcast-ы и guard в preheader);
`src/ir/plan.rs` выбирает стратегию по ширине вектора цели
(`TargetDescription`), повторяет валидацию, алиас-анализ и все 12 причин отказа
с теми же `span`. `Inst` получил `stmt_span`/`arg_spans` для точных позиций
заметок. На `--ir` AST-векторизация пропускается (`ir::loops::run` после
`ir::inline` с повторным `verify`), `--opt-report` строит заметки через
`ir::loops::analyze` и побайтово прежний. Путь по умолчанию не изменился
(`.asm` 29/29 = `0cc6fde1…`, `--dump-spec` 37 389 Б `89ee73d8…`), `--ir`
эквивалентен по поведению (29/29 verify, `sldiff` L1–L6 24/24), сводный sha256
`.asm` `--ir` — `56e36acb…`. `tests/e2e_stage58.rs` (21 тест) + 42 unit-теста;
всего 497 тестов (455 интеграционных + 42 unit), 68 suites, `src` — 46 файлов.

Этап 58, E58-06 (закрыт 25.12.2026): текстовые пепхолы оставлены явно
помеченным временным этапом только AST-кодогена. `peephole.rs`
(`line_rw`/`deferred_insert_offset`/`stmt_blocks_deferred`) обслуживает
единственную оптимизацию `try_deferred_increment`, опирается на промотированные
регистры и имена NASM; на `--ir` не используется, удалить/заменить при E58-07.
Замер отключения на пути по умолчанию: `b1_int` такты 400 834 919 → 493 983 661
(+23 %), остальные бенчмарки в шуме; пробный IR-проход перестановки инкремента
на стековом `--ir`-lowering выигрыша не дал (`b1_int` 1 632 735 267 →
1 711 804 685 тактов). Пометки добавлены в `peephole.rs`/`codegen.rs`/`mod.rs`/
`lower.rs`, поведение и `.asm` не изменились; `tests/e2e_stage58.rs` (22 теста)
+ 42 unit-теста; всего 498 тестов (456 интеграционных + 42 unit), 68 suites,
`src` — 46 файлов.

Этап 58, E58-07 (закрыт 25.12.2026): IR-путь стал единственным и по
умолчанию. Удалены `src/inline.rs`, `src/vectorize.rs`,
`src/backend/x86_64/peephole.rs` и AST-кодоген в `codegen.rs` (осталась
эмиссия операций/рантайма для `lower.rs`), флаг `--ir` убран из CLI, а
`--llm --opt-report` строит заметки только через `ir::loops::analyze`.
`src/optnote.rs` вынес типы заметок из удалённого `vectorize`. Исправлены
семантические и качественные дефекты lowering (чистота свёрток, `load` под
`--bounds-check`, планировщик, промоция, `defer_latch_increment`). Golden
`.asm` пути по умолчанию: `02_while_sum` `a2c910f1…`, `03_vec8f` `304c14ed…`,
сводный sha256 29 файлов `66220289…`; `--dump-spec` 37 389 Б `89ee73d8…`.
`bench/vs_c/check.py` — все 7 бенчмарков в допуске (инструкции ≤ 1.002×,
такты 0.971–1.003×), `sldiff` L1–L6 24/24, CI OK; 498 тестов (456
интеграционных + 42 unit), 68 suites, `src` — 44 файла.

Этап 59а, E59-01 (закрыт 25.12.2026): `SPEC.md` разделён на три контракта —
язык (`SPEC.md`), цель ([`docs/spec/target-sandybridge.md`](docs/spec/target-sandybridge.md))
и платформа ([`docs/spec/platform-linux-x86_64.md`](docs/spec/platform-linux-x86_64.md));
перенесены §1/1.1 (ISA, запреты, лимиты, стоимость), §6.9 (syscall), §7.1–7.2
(`--bounds-check`) и §8 (ABI/кодогенерация, без §8.1); в `SPEC.md` остались
заголовки-указатели с прежними номерами, поэтому ссылки `SPEC.md §N` не
изменились. Код компилятора, `.asm` и `--dump-spec` не тронуты;
`tests/e2e_stage47.rs` сверяет лимиты и запреты с суммой контрактов, добавлены
8 тестов `tests/e2e_stage59.rs`; 506 тестов (464 интеграционных + 42 unit),
69 suites, CI OK.

Этап 59б, E59-02 (закрыт 25.12.2026): принят
[ADR-001](docs/architecture/adr-001-vec-types-and-128bit-target.md) (`vec8f`/
`vec4d` на 128-битном target — легализация расщеплением, не запрет и не два
`vec4f` в типах; слой 1 — `vec.add`/`vec.mul`/`vec.load`/`vec.store`/
`vec.splat`, слой 2 сохранён) и реализованы переносимые операции: `src/vec.rs`,
`sema` (вывод `T` по операнду/контексту `expr_ty_hint`, 176 операций),
`simd::eval_vec`, `interp::eval_hint` + векторная память, IR/верификатор/
lowering (операция остаётся `vec.*`, на Sandy Bridge — те же `sse`/`avx`),
`--dump-spec` схема 4 (`operations` 176, 38 126 Б, sha256 `c4f54d7f…`),
`context` (пример на `vec.*`), `slgen` L4 (все четыре типа), `ir::types::
requires_split`; golden `.asm` и ELF прежних программ не изменились.
Тесты: `tests/e2e_stage59b.rs` (10 тестов) + 3 unit-теста; всего 519 тестов
(474 интеграционных + 45 unit), 70 suites, `src` — 45 файлов, 30 233 строки,
CI OK.

Этап 51, E51-01 (закрыт 26.12.2026): additive-журналы объяснений оптимизаций
(без изменения `.asm`/ELF и поведения) — `ir::loops::{analyze_explained,
run_explained}` возвращают `LoopExplanation` (заметка + `affected` — операции
тела цикла с точными `span` без каркаса индукции, `target_forms` — реально
созданные `avx.*`/`sse.*`-операции понижения, `alias`/`alias_checked` —
результат проверки независимости load/store, `Plan.alias_checked`);
`ir::inline::run_logged` — `InlineSite { function, span, callee, kind ∈
explicit|auto }`; `ir::opt::optimize_logged` — `PassSite { function, pass,
span }` с 6 стабильными id (`commutative_canonicalization`, `mul_add_fusion`,
`left_spine_coalescing`, `select_diamond`, `loop_invariant_hoisting`,
`latch_increment_deferral`), `sites.len()` равен сумме `Stats`; `run`,
`analyze`, `optimize`, `optimize_opts` делегируют и сохраняют сигнатуры.
5 unit-тестов (`opt` 2, `inline` 1, `loops` 2); всего 524 теста (474
интеграционных + 50 unit), 70 suites, `src` — 45 файлов, 30 826 строк,
`.asm` 29/29 побайтово совпали с HEAD `d7ee9bf`.

Этап 51, E51-02 (закрыт 26.12.2026): модуль `src/explain.rs` (`pub mod
explain` в `lib.rs`) — библиотечная часть `--llm --explain [<файл.sl>]`,
схема 1 `kind:"explain"`, два `scope`: `catalog()` (JSON каталога без файла:
8 видов оптимизаций с `strategies`/`reasons` у `auto_vectorization`, словарь
6 ограничений, `target`) и `build(path, Options)` (конвейер `lexer → parser →
sema → ir::build → verify → inline::run_logged → verify → loops::run_explained
→ verify → opt::optimize_logged → verify`; кандидаты в порядке заметок,
`affected`/`target_forms`/`alias`/`constraints`/`estimated_speedup: null`,
`passes[]` — 7 проходов со `sites`, `summary` с `passes_applied`,
`diagnostics` схемы 3; ошибки — `status:"error"`, пустые `candidates`/
`passes`, код 1); `CONSTRAINTS` (6), `OPTIMIZATIONS` (8), `constraints_for` —
исчерпывающий `match` по 12 причинам; 5 unit-тестов; поведение, `.asm` 29/29
и `--dump-spec` (38 126 Б, `c4f54d7f…`) не изменились; всего 529 тестов (474
интеграционных + 55 unit), 70 suites, `src` — 46 файлов, 31 376 строк.

Этап 51, E51-03 (закрыт 26.12.2026): CLI-флаг `--explain` (`Options::explain`)
— только в JSON-режиме (`--llm` или `--diagnostics=json`); конфликты
`E_CLI_CONFLICT` с `-o`, `-S`, `--check`, `--dump-spec`, `--context`,
`--dump-capabilities`, `--token-budget`, `-v`, `--bounds-check`, `--strip`,
`--verify`, `--opt-report` и без файла с `--no-inline`/`--no-vec`/
`--vec-reduce` (`conflicts_with: "input"`); место проверки — после
`--opt-report` и до `--dump-spec`; без файла печатается `explain::catalog()`,
с файлом — `explain::build(...)`, один JSON-объект в stdout, код 0/1,
артефактов нет; справка (`USAGE_BODY`) дополнена `sandyc [<файл.sl>] --llm
--explain` и описанием опции. `src/spec.rs`: `capabilities.explain: true`
(по-прежнему 19 полей), `unsupported.ai_commands` — `MCP-сервер (этап 52)` и
`docs/ai/* (этап 53)`; `--dump-spec` — 38 099 Б, sha256 `b235aa4b…` (новые
`SPEC_BYTES`/`SPEC_SHA256` в `e2e_stage55`/`e2e_stage58`); `SPEC_VERSION` 4 и
`REPORT_SCHEMA_VERSION` 3 не менялись; `e2e_stage46` — A46-06 (`--explain`
реализован); всего 529 тестов (474 интеграционных +
55 unit), 70 suites, `src` — 46 файлов, 31 490 строк.

Этап 51, E51-04 (закрыт 26.12.2026): тесты `tests/e2e_stage51.rs` (9 тестов:
каталог и детерминизм; применённые стратегии и `target_forms`; все 12 причин
с точными `span`/`loop_span`/`affected`/`alias`/`constraints` и `--no-vec`/
`--no-inline`; сайты 7 IR-проходов и инлайна с `callee`/`kind`; реальные
программы, `bench/vs_c/b*.sl` и `slgen --level 6 --seed 1..3`; ошибки IO/
лексер/sema без артефактов; CLI-конфликты, справка, `capabilities.explain`,
`ai_commands` и эталоны `--opt-report`/отчёта сборки схемы 3 sha256; сверка
`target_forms` с `.asm`; SPEC §9.3/§10.6 и смоук CI). `scripts/ci.sh` —
шаг «Объяснение оптимизаций» (`$WORK/explain-src`, схема 1, `kind:"explain"`,
без артефактов), отражён в `docs/ci.md`. SPEC: `--explain` в §10, §10.1/
§10.3/§10.5, таблица «причина → alias/constraints/target_forms» в §9.3 и
новый §10.6. Всего 538 тестов (483 интеграционных + 55 unit), 71 suites,
65 тест-файлов, `src` — 46 файлов, 31 490 строк.

Этап 51 завершён (26.12.2026): `sandyc [<файл.sl>] --llm --explain` — схема 1
`kind:"explain"` (каталог и файловый отчёт с `affected`/`target_forms`/
`alias`/`constraints` и 7 проходами), закрыт `A46-06`; `--opt-report` и отчёт
сборки схемы 3 не изменились (эталоны sha256 `f25dbe9c…`/`09503ae1…`
относительно `d7ee9bf`), `.asm` 29/29 совпали с `d7ee9bf`, `--dump-spec`
38 099 Б sha256 `b235aa4b…`; SPEC §9.3/§10/§10.6, README/STATUS/results/
ci/планы/ROADMAP-AI (`Первый следующий этап: **52**`); 539 тестов (484
интеграционных + 55 unit), 71 suites, 65 тест-файлов.

Этап 52 завершён (26.12.2026): MCP-сервер `mcp/sandy-mcp` — отдельный
опциональный stdlib-скрипт (Python 3, без зависимостей и без изменений ядра
компилятора): JSON-RPC 2.0 stdio (`initialize`/`ping`/`tools/list`/
`tools/call`), 6 инструментов поверх CLI (`dump_spec`, `context`, `check`,
`compile`, `verify`, `explain`) возвращают JSON `sandyc` без изменений
(`structuredContent` + `content[0].text`); пути ограничены корнем `--root`
(`path_outside_root`/`invalid_path`), произвольные флаги не принимаются,
таймаут/лимит вывода (`timeout`/`output_too_large`/`invalid_output`/
`sandyc_not_found`/`spawn_failed`), `verify` исполняет ELF только при
`--allow-exec` у сервера (политика этапа 50) и не имеет такого аргумента;
`capabilities.mcp: true` (19 полей), `unsupported.ai_commands` =
`["docs/ai/* (этап 53)"]`, `--dump-spec` 38 065 Б sha256
`e38770df5158c4d53efe9f3c764c6730769db9675e0a58065694dd2bb66b39af`
(`spec_version` 4, `report_schema_version` 3 не менялись); SPEC §10.7,
`docs/ai/agent-integration.md`, смоук CI «MCP-сервер (`mcp/sandy-mcp`)»,
`tests/e2e_stage52.rs` (11 тестов); 550 тестов (495 интеграционных + 55
unit), 72 suites, 66 тест-файлов.

Этап 53 завершён (26.12.2026): каталог `docs/ai/*` по ARCH.md §11 —
`README.md` (индекс и компактный системный промпт), `language-overview.md`,
`generation-guide.md` (рецепты, корректные и некорректные примеры, конверсии,
память, SIMD, syscall'ы), `diagnostics.md` (все 22 кода), `verification.md`,
`optimization.md`, `agent-integration.md` (MCP, этап 52); генерируемые
`language-spec.json`/`capabilities.json` — побайтовые копии `--dump-spec`/
`--dump-capabilities` (`scripts/ai-docs.py --write/--check`, шаг CI
«AI-документация и примеры»); исполняемые `examples/` (7 корректных + 4
некорректных, `manifest.json`); `capabilities.docs_ai: true` (19 полей),
`unsupported.ai_commands: []` (пустой), `--dump-spec` 38 039 Б sha256
`51f4744bf75b073f8fa20f4ba18a724476432ec1e471928aecd85f30508f355c`,
версия `3.1.0`; сквозной сценарий ARCH.md §18 автоматизирован в
`tests/e2e_stage53.rs` (9 тестов), AGENTS.md согласован с компактным
промптом, релиз **v3.1.0** (аннотированный тег); 559 тестов (504
интеграционных + 55 unit), 73 suites, 67 тест-файлов.

Этап 57 (завершён 24.12.2026): отчёт об оптимизациях и измерительный контур
для LLM. `sandyc <файл.sl> --llm --opt-report` — схема 1 `kind:
"optimization_report"` (`src/optreport.rs`): `target` из профиля, `options`
(`inline`/`vectorize`/`vec_reduce`), `summary`, записи `optimizations[]`
(`function`, `optimization: "auto_vectorization"`, `status`, `reason`,
`category`, `strategy` `avx_256`/`masked`/`reduction`/`scalar`, `span`,
`loop_span`, `target`, `estimated_speedup: null`), `diagnostics` схемы 3;
артефактов не создаёт, `nasm`/`ld` не запускает; `capabilities.opt_report:
true` (19 полей). Контур `scripts/opt-loop.sh` (`scripts/opt_loop.py`, схема 2,
`schema_version: 2`, `kind: "optimization_loop"`): компиляция ELF, парный
семантический гейт `slcmp` на десятках входов (по умолчанию 24
сгенерированных + `--cases`/`prog_args`; эквивалентность только на тестовых
входах, `full_equivalence: false`), опциональный `--compiler-sldiff` (по
умолчанию выключен), честный замер `instructions` (`perf stat`) / `wall_ns`
под `taskset` с шумовым контролем (`--min-wall-ms`, `--max-spread`,
`--noise-factor`); коды 0 (`accepted`/`measured`), 1 (`rejected`/
`measured_noisy`), 2 (ошибка CLI/IO), 3 (`gate_failed`); контракт —
`docs/optimization-loop.md` и `SPEC.md` §13.8. Новых
преобразований и операций нет (`operations` 171); `--dump-spec` 37 389 Б,
sha256 `89ee73d8…` (добавлено только `capabilities.opt_report`), `.asm` 29
исходников `c21538bd…`; `tests/e2e_stage57.rs` (8 тестов) + 2 unit-теста;
всего 475 теста (447 интеграционных + 28 unit), 68 suites, `src` — 42 файла.

Этап 56 (завершён 24.12.2026): граница «frontend → backend → platform →
тулчейн». Кодогенератор перенесён 1:1 в `src/backend/x86_64/codegen.rs`
(`git mv`), из него выделены `abi.rs` (ARG_REGS/XMM_REGS), `registers.rs`
(`vec_mnemonic` и классификация векторных операций), `runtime.rs` (`RT_*`,
`MMAP_CAP`), `peephole.rs` (`line_rw`, `deferred_insert_offset`, …); появился
трейт `sandyc::backend::Backend` (`name`, `target`, `emit`) с `EmitOptions`,
`Artifact` и `active()`, `src/codegen.rs` оставлен совместимым реэкспортом.
Тулчейн (`find_tool`, `nasm -f elf64`, `ld`, `--strip`, `SANDY_NASM`/`SANDY_LD`)
вынесен из `main.rs` в `src/platform/linux_x86_64.rs` (`ToolRun`,
`assemble`/`link`). Логика не менялась: `--dump-spec` побайтово (37 371 Б,
`8a546eb9…`), `.asm` всех 29 исходников совпал с baseline (`c21538bd…`),
тексты диагностик и справка те же. `tests/e2e_stage56.rs` (8 тестов): контракт
трейта, baseline `.asm`, стражи границы backend'а и платформы, round-trip
nasm+ld/`--strip`, `E_TOOL_NOT_FOUND`, детерминизм. Всего 444 теста
(426 интеграционных + 18 unit), 66 suites, `src` — 33 файла.

Этап 55 (завершён 24.12.2026): `TargetDescription` — единый источник истины
о цели сборки. Новый `src/target/` (`mod.rs`, `sandybridge.rs`): ОС, архитектура,
микроархитектура, разрешённые/запрещённые наборы ISA, ширина вектора (256),
кэш-линия (64), ABI (`System V AMD64 ABI`), синтаксис (`NASM`), регистровые пулы
(E61-02: 14 GPR / 16 XMM-YMM, скретч `rcx`/`r11` и `xmm14`/`xmm15`) и
строка-заголовок `.asm`; `active()` — единственная точка
выбора профиля. Кодоген (пулы и заголовок), `spec` (`target`,
`unsupported.instruction_sets`, правило `unsupported_instruction`), `sema`,
диагностика, `suggestions`, `simd` и справка читают профиль; тексты сообщений и
`--dump-spec` не изменились побайтово (37 371 Б, sha256 `8a546eb9…`), `.asm` всех
29 исходников совпал с baseline. Тест-страж `tests/e2e_stage55.rs` (8 тестов)
запрещает некомментарные литералы цели вне `src/target/`; unit-тесты модуля (3).
Всего 436 тестов (418 интеграционных + 18 unit), 65 suites, `src` — 24 файла.

Этап 50 (завершён 23.12.2026): верификация программ и безопасность
недоверенного ввода — `sandyc <файл.sl> --llm --verify [--allow-exec]`:
отчёт схемы 1 (`schema_version: 1`, `kind: "verification"`) со статусами
`verified`/`mismatch`/`unsupported`/`nondeterministic`/`denied`/`timeout`/
`limit`/`error`, сравнением с эталонной моделью L1–L5 по `exit_status`/
`stdout`/`stderr` (`full_equivalence: false`, `memory_effects: not_compared`),
покрытием модели (`levels_used`, `operations`, `nondeterministic`/
`external_effects`/`unsupported` с позициями) и repro при расхождении/таймауте/
лимите. Политика исполнения по умолчанию запретительная (`--allow-exec` —
осознанное согласие запускать ELF под лимитами, не песочница ОС); лимиты:
вход 2 МиБ (всегда, `E_IO` с `details.reason`), компиляция 10 с/512 МиБ, ELF
5 с/256 МиБ/1 МиБ вывода, модель 5 млн шагов/1 МиБ вывода; приватный
`TempDir` (0700, RAII), `safe_stem`/`write_new` (без перезаписи/симлинков).
Новые `src/limits.rs` и `src/verify.rs`; `sldiff` переведён на общие
примитивы (`run_elf_limited`/`run_model_limited`/`compare_observables`) без
изменения CLI и протокола; `interp::Outcome::OutputLimit` и
`Options::max_output_bytes`; `--dump-spec` сохранил схему 3
(`limits.compiler.source_bytes` 2097152, `limits.verification` — 8 ключей,
`capabilities.verify` true, `unsupported.ai_commands` без `--verify`;
37 371 Б, sha256 `8a546eb9…`); закрыты `A46-03`, `A46-04`, частично
`A46-10`; новый `tests/e2e_stage50.rs` (13 тестов), всего 425 тестов
(410 интеграционных + 15 unit), 64 suites; `.asm` 27 базовых исходников
побайтово совпал со сборкой HEAD до изменений (sha256 `38866c22…`; прежний
эталон `96772997…` относился к `projects/snake/snake.sl` до коммита `d64a618`).

## 3. Проекты и инструменты

### Тесты и CLI

```bash
cargo test    # 738 теста: 596 интеграционных (ELF, differential, модель L1–L5, стенд) + 142 unit
python3 scripts/status.py --check     # сверить STATUS.md с фактами сборки (шаг scripts/ci.sh)
cargo run -q --bin slref -- prog.sl   # эталонный интерпретатор L1–L5 (код 3 = SIGFPE)
cargo run -q --bin slref -- prog.sl -- alpha beta   # sys.argv[1..] = alpha, beta
cargo run -q --bin slgen -- --seed 1 --level 3 --out prog.sl   # генератор программ (L1–L6)
scripts/diff-fuzz.sh 2 100 1          # расширенный differential-прогон (вне cargo test)
scripts/opt-loop.sh candidate.sl baseline.sl   # схема 2: парный гейт slcmp + честный замер instructions/wall (JSON, SPEC §13.8)
scripts/opt-driver.sh --baseline base.sl --candidate-dir cands --run-dir /tmp/opt-run --max-iters 10   # внешний драйвер итераций: бюджеты, sha256-дедуп, журнал JSONL
cargo run -q --bin slcmp -- --baseline base.sl --candidate cand.sl --sandyc ./target/release/sandyc   # парное сравнение на наборе входов (JSON, SPEC §13.7)

sandyc prog.sl --llm --check          # то же, что --check --diagnostics=json (схема 3)
sandyc prog.sl --llm                  # полная сборка, JSON-отчёт с artifact
sandyc prog.sl --check --diagnostics=json
sandyc prog.sl --llm --verify         # верификация: только модель, натив не запускается (схема 1)
sandyc prog.sl --llm --verify --allow-exec   # + сборка и запуск ELF под лимитами (status verified)
sandyc prog.sl --llm --verify --allow-exec --repro-dir /tmp/repro   # repro при mismatch/timeout/limit
sandyc prog.sl --llm --opt-report      # отчёт об оптимизациях (схема 1): reason/strategy/span, без артефактов
sandyc prog.sl --llm --explain         # объяснение оптимизаций (схема 1): кандидаты, target_forms, проходы
sandyc prog.sl -S --opt-disable select_diamond,latch_increment_deferral   # отключить IR-проходы конвейера
sandyc --llm --explain                 # каталог: 12 видов оптимизаций, 12 причин, 6 ограничений цели
sandyc --dump-spec                    # манифест схемы 5: грамматика, семантика, лимиты, capabilities, registers
sandyc --llm --context                # глобальный контекст для LLM (схема 1, бюджет 4000 токенов)
sandyc --llm --context prog.sl --token-budget 8000   # + локальный анализ файла
sandyc --dump-capabilities            # машинный ответ возможностей (схема 1)
sandyc prog.sl --diagnostics=json
mcp/sandy-mcp --sandyc ./target/release/sandyc --root .   # MCP-сервер (JSON-RPC 2.0 stdio, этап 52)
```

CLI: `sandyc <файл.sl> [-o <исполняемый>] [-S] [-v] [--check] [--diagnostics=text|json] [--llm] [--bounds-check] [--no-inline] [--no-vec] [--vec-reduce] [--opt-disable <id,...>] [--strip]`; `sandyc <файл.sl> --llm --verify [--allow-exec] [--repro-dir DIR] [лимиты]`; `sandyc <файл.sl> --llm --opt-report`; `sandyc [<файл.sl>] --llm --explain`; `sandyc --llm --context [<файл.sl>] [--token-budget N]`; `sandyc [--llm] --dump-capabilities`; `sandyc --dump-spec`. Контур замера для LLM-цикла — `scripts/opt-loop.sh` (`docs/optimization-loop.md`).

| Опция | Значение |
|---|---|
| `-o <path>` | имя выходного ELF (по умолчанию — имя файла без `.sl`) |
| `-S` | только сгенерировать `.asm` рядом с исходником, не вызывать nasm/ld |
| `--check` | остановиться после sema; не запускать оптимизации и не создавать артефакты |
| `--diagnostics=text\|json` | человекочитаемая диагностика или один JSON-отчёт схемы 3 в stdout |
| `--llm` | машинный режим для LLM: то же, что `--diagnostics=json`; совместим с `--check`, `-S`, `-o`, флагами оптимизаций, `--dump-spec`, `--context`, `--dump-capabilities`, `--verify`; несовместим с `--diagnostics=text` |
| `--dump-spec` | вывести JSON-манифест возможностей схемы 5 (`spec_version` 5, `report_schema_version` 3, 176 операций с параметрическими `vec.*`, каталоги, `grammar`/`semantics`/`memory`/`limits`/`vectorization`/`unsupported`/`capabilities`, `registers` — пулы цели: 14 GPR / 16 XMM/YMM, скретч `rcx`/`r11`, `xmm14`/`xmm15`) без входного `.sl`; `--llm --dump-spec` — то же |
| `--context` | машинный контекст для LLM (схема 1): глобальный без файла или глобальный + локальный по файлу; вывод всегда JSON, артефакты не создаются; конфликты — `SPEC.md` §10.2 |
| `--token-budget N` | бюджет токенов контекста (только с `--context`): целое `256..=200000`, по умолчанию 4000 |
| `--dump-capabilities` | машинный ответ возможностей (схема 1), совпадает с `capabilities` из `--dump-spec`; допустим с `--llm` и без него |
| `--verify` | верификация (только с `--llm`/`--diagnostics=json`, §10.4): отчёт схемы 1 `kind: "verification"`, код 0 только при `status: "verified"`; без `--allow-exec` натив не компилируется и не запускается (`denied`) |
| `--opt-report` | отчёт об оптимизациях (только с `--llm`/`--diagnostics=json`, §10.5): схема 1 `kind: "optimization_report"` — заметки `vectorize` с `reason`/`category`/`strategy`/`span`/`loop_span`, `target`, `summary`, `estimated_speedup: null`; артефактов нет; несовместим с `-o`, `-S`, `--check`, `--dump-spec`, `--context`, `--dump-capabilities`, `--bounds-check`, `--strip`, `--verify`, `-v` |
| `--explain` | объяснение оптимизаций (только с `--llm`/`--diagnostics=json`, `SPEC.md` §10.6): схема 1 `kind: "explain"`; без файла — каталог (`scope: "catalog"`: 12 видов, 12 причин, 6 ограничений, `target`), с файлом — кандидаты (`affected`/`target_forms`/`alias`/`constraints`, `estimated_speedup: null`) и `passes[]` (11 проходов со `sites`: 10 IR-проходов и `inline` с `callee`/`kind`), `summary`; артефактов нет; несовместим с `-o`, `-S`, `--check`, `--dump-spec`, `--context`, `--dump-capabilities`, `--token-budget`, `-v`, `--bounds-check`, `--strip`, `--verify`, `--opt-report`, а без файла — с `--no-inline`/`--no-vec`/`--vec-reduce` |
| `--opt-disable <id,...>` | отключить перечисленные IR-проходы единого конвейера (`SPEC.md` §10): стабильные ID через запятую, пробелы вокруг элементов допускаются, повтор флага объединяет множество; ID в порядке `PASS_ORDER`: `commutative_canonicalization`, `mul_add_fusion`, `left_spine_coalescing`, `select_diamond`, `loop_invariant_hoisting`, `latch_increment_deferral`, `constant_folding`, `algebraic_simplification`, `copy_propagation`, `dead_code_elimination`. Для отладки и pass-differential (`sldiff --extra-variant`); совместим с `-S`, `-o`, `--bounds-check`, `--llm`/`--diagnostics=json`, `-v`; несовместим с `--check`, `--verify`, `--opt-report`, `--explain`, `--context`, `--dump-spec`, `--dump-capabilities` (код 2, `E_CLI_USAGE` `missing_value`/`invalid_value`/`unknown_opt_pass` или `E_CLI_CONFLICT`, подробности — `SPEC.md` §10) |
| `--allow-exec` | разрешить компиляцию и запуск ELF под лимитами (rlimit, таймаут, приватный cwd, `env_clear`, `argv[0]="prog"`); не песочница ОС; только с `--verify` |
| лимиты `--verify` | `--compile-timeout-ms` (1..=600000, 10000), `--compile-memory-bytes` (1..=8589934596, 536870912), `--timeout-ms` (1..=600000, 5000), `--memory-bytes` (1..=8589934596, 268435456), `--max-steps` (1..=1000000000, 5000000), `--max-output-bytes` (1..=67108864, 1048576); `--repro-dir DIR` — repro при `mismatch`/`timeout`/`limit` |
| `-v` | печать этапов компиляции в text-режиме |
| `--bounds-check` | проверка границ каждого обращения к памяти; выход за буфер — `PANIC` в stderr и код 101; без флага оверхед нулевой; отключает автовекторизацию и `cmov`-выбор |
| `--no-inline` | отключить автоинлайнинг малых функций; явные `inline fn` встраиваются всегда |
| `--no-vec` | отключить автовекторизацию элемент-wise циклов `f64`/`f32` |
| `--vec-reduce` | разрешить реассоциацию сумм `f64`/`f32` в редукциях (меняет порядок округления; при `--no-vec`/`--bounds-check` игнорируется) |
| `--strip` | минимальный ELF: `ld -s -z noseparate-code` — без таблицы символов и без раздельных страниц кода/данных (поведение прежнее; символы для отладки пропадают; с `-S`/`--check` не действует) |
| `-h`, `--help` | справка в stdout, код 0, в любом режиме (включая JSON/`--llm`/`--dump-spec`); JSON при этом не печатается |

JSON-отчёт схемы 3 (`--diagnostics=json`/`--llm`) описан в `SPEC.md` §9.1:
поля верхнего уровня `schema_version`, `status`, `file`, `artifact`,
`diagnostics`, `optimizations`; диагностика — `code`, `kind`, `severity`,
`stage`, `message`, `span`, `details`, `recommendation`, `suggestions`
(`kind`/`description`/`safe`/`certainty`/`example`, 21 вид, только
рекомендации — исходник не меняется, `--fix` нет); таблица `code → kind`,
отображение `code → suggestions` и `details` — §9.2. Манифест `--dump-spec`
схемы 5 — §10.1; контекст для LLM (`--context`, схема 1) — §10.2, машинный
ответ возможностей (`--dump-capabilities`, схема 1) — §10.3, отчёт
верификации (`--llm --verify`, схема 1) — §10.4, отчёт об оптимизациях
(`--llm --opt-report`, схема 1) — §10.5, объяснение оптимизаций
(`--llm --explain`, схема 1) — §10.6, MCP-сервер (`mcp/sandy-mcp`, JSON-RPC
2.0 stdio; документация интеграции — `docs/ai/agent-integration.md`) — §10.7.

Короткий машинный цикл для LLM: `--dump-capabilities` / `--dump-spec` →
`--llm --context [<файл.sl>]` → генерация `.sl` → `--llm --check` (или
`--check --diagnostics=json`) → исправление по стабильным
`code`/`kind`/`details`/`recommendation`/`suggestions` → обычная сборка `--llm` →
запуск ELF → `--llm --verify [--allow-exec]` (отчёт схемы 1; `verified` —
совпадение `exit_status`/`stdout`/`stderr`, память не сравнивается).
В `optimizations` возвращаются применённые виды векторизации либо стабильные
причины отказа для float-циклов-кандидатов. Отчёт `--llm --opt-report` даёт
то же отдельным документом (со `strategy` и `estimated_speedup: null`), а
кандидат на ручную оптимизацию проверяется и измеряется контуром
`scripts/opt-loop.sh`: парный гейт `slcmp` на наборе входов (эквивалентность
только на тестовых входах, `full_equivalence: false`), опциональный
`--compiler-sldiff`, честный замер `instructions` (`perf stat`) / `wall_ns`
под `taskset` с шумовым контролем (`--min-wall-ms`, `--max-spread`,
`--noise-factor`), коды 0/1/2/3 (`docs/optimization-loop.md`, `SPEC.md` §13.8).
Внешний цикл отбора кандидатов — драйвер `scripts/opt-driver.sh`
(`scripts/opt_driver.py`, без LLM API внутри): источники кандидатов (список,
`--candidate-dir`, `--generator`), бюджеты `--max-iters`/`--time-budget-s`/
`--per-attempt-timeout-s`, sha256-дедупликация, единый набор входов судьи на
все попытки, недоверчивая проверка `accepted` (нужен зелёный `gates.pair`
в валидном отчёте схемы 2) перед выбором победителя `best.sl`; `report.json`
(`kind: "optimization_driver"`, схема 1, `full_equivalence: false`) и
`journal.jsonl` с событиями `start`/`attempt`/`finish`; коды 0/2/130
(`docs/optimization-loop.md` §5).

### CI и воспроизводимость

Обязательные проверки — те же локально и в GitHub Actions (`ubuntu-24.04`,
`.github/workflows/ci.yml`):

```bash
scripts/ci.sh                  # fmt, build, cargo test, 44/44 сборок, ELF/ISA, детерминизм, diff L1–L6, verify-smoke
scripts/check-sandybridge.sh   # гейт по флагам CPU Sandy Bridge + scripts/ci.sh
scripts/check-elf.py target/ci-work/default/*   # статический EXEC + 0 запрещённых инструкций
scripts/check-determinism.sh   # побайтовое совпадение .asm и ELF двух прогонов
```

`scripts/ci.sh` собирает все 22 программы (`projects/` и `examples/`) в
`default` и `--bounds-check` во временный каталог, проверяет структуру ELF и
отсутствие AVX2/FMA/BMI/AVX-512/VAES, детерминизм на `fastgrep` и `mlp_engine`,
ограниченный differential-прогон `sldiff` L1–L6 (repro — в `target/ci-repro`,
в Actions при падении уходит артефактом `ci-repro`) и быстрый смоук
верификации `--llm --verify --allow-exec` на `examples/exit42.sl` (схема 1,
`status: "verified"`, без временных каталогов). Расширенный прогон —
`scripts/diff-fuzz.sh`, детали и процедура на физическом Sandy Bridge —
[`docs/ci.md`](docs/ci.md).

### Прикладные проекты (`projects/`)

Все проекты — обычные `.sl`-программы: собираются `sandyc` и запускаются как
статические ELF. Бинарники, `.ppm`, `.mp4` и `.wav` в git не попадают.

| Проект | Что внутри | Запуск |
|---|---|---|
| `mlp_engine` | инференс MLP `64→64→8` с аналитическими весами, 4 потока | `./projects/mlp_engine/mlp_engine` |
| `mlp_train` | обучение той же сети с нуля: backprop, mini-batch SGD, барьер на futex | `./projects/mlp_train/mlp_train` |
| `ml_runtime` | `export_model` (обучение → `model.slm` с CRC32C) и `ml_infer` (mmap + валидация + инференс) | `./projects/ml_runtime/export_model /tmp/m.slm && ./projects/ml_runtime/ml_infer /tmp/m.slm` |
| `mandelbrot` | 4K-рендер Мандельброта, 8 пикселей на `vec8f`, ранний выход по маске | `./projects/mandelbrot/mandelbrot > frame.ppm` |
| `mandelbrot_zoom` | 180-кадровый зум на `vec4d` (f64-ядро), LUT-палитра, PPM-поток | `./projects/mandelbrot_zoom/mandelbrot_zoom \| ffmpeg -f image2pipe -vcodec ppm -r 30 -i - -c:v libx264 -pix_fmt yuv420p out.mp4` |
| `raytracer` | трассировщик 3 сфер и плоскости: тени, отражения, небо, 8 лучей на `vec8f` | `./projects/raytracer/raytracer > scene.ppm` |
| `http_server` | HTTP/1.1 на 4 потока: `/`, `/api/stats` (JSON + CRC32C), `/image.ppm` (512×512 AVX) | `./projects/http_server/http_server` (порт 8080) |
| `fastgrep` | поиск подстроки: `mmap` + 16 байт за итерацию + 4 потока | `./projects/fastgrep/fastgrep <шаблон> <файл>` |
| `self_bench` | бенчмарк, который сам меряет себя: `time.now_ns` и GFLOPS внутри программы | `./projects/self_bench/self_bench` |
| `synth` | векторный аудиосинтезатор: бас, пэд, бочка, хай-хэт, дилей, лимитер → WAV | `./projects/synth/synth` (пишет `projects/synth/track.wav`) |
| `x11_window` | живое окно X11 «сырым» протоколом: рукопожатие с MIT-MAGIC-COOKIE-1, CreateWindow, заливки, шрифт `fixed` | `./projects/x11_window/x11_window` |
| `snake` | змейка 24×24 в X11: стрелки/WASD, `R` — заново, `Esc` — выход; самопроверка логики через `--self-test` | `./projects/snake/snake` |
| `snake_10x10_ai` | нейроэволюция змейки 10×10: `snake10.sl` (среда 12×12, O(1)-шаг, 32 признака, `--self-test`, `--gui` с весами) и `train_evo.sl` (MLP 32→64→4 на `vec8f`, 256 агентов × 3 эпизода, 4 потока, элитизм 16, мутация N(0,0.08); сохраняет `/tmp/snake10_best.bin`) | `./target/release/sandyc projects/snake_10x10_ai/snake10.sl -o /tmp/snake10 && /tmp/snake10 --self-test` |
| `nbody` | столкновение двух спиральных галактик: O(N²) на `vec4d`, Velocity Verlet, 4 потока, шлейфы и свечение | `./projects/nbody/nbody 300 raw \| ffmpeg -f rawvideo -pix_fmt rgb24 -s 1280x720 -r 30 -i - -c:v libx264 -pix_fmt yuv420p -crf 18 projects/nbody/galaxy_collision.mp4` |

Сборка какого-либо проекта (пример для `synth`, у остальных так же):

```bash
./target/release/sandyc projects/synth/synth.sl -o projects/synth/synth
./projects/synth/synth
ffprobe projects/synth/track.wav      # pcm_s16le, 48000 Hz, 2 ch, 16.00 s
```

Минимальный ELF (без таблицы символов и без раздельных страниц кода/данных):

```bash
./target/release/sandyc --strip projects/snake/snake.sl -o projects/snake/snake
./projects/snake/snake --self-test    # для snake: 37 248 -> 12 536 байт
```

`--strip --no-inline` для `snake` даёт 11 776 байт (автоинлайнинг `expect`
в самопроверке дублирует его тело 12 раз).

### Проверка границ

```bash
./target/release/sandyc projects/http_server/http_server.sl --bounds-check -o /tmp/http_bc
/tmp/http_bc        # те же ответы, ни одного ложного PANIC
```

Микро-тест 10 млн пар `store+load`: 0.004 с → 0.083 с (≈21×), без флага
оверхед ровно нулевой — ни хелпера, ни таблицы, ни одного лишнего байта.

### Примеры и бенчмарки

`examples/` — маленькие программы по темам (`exit42`, `02_while_sum`,
`03_vec8f`, `04_vec4d`, `05_vec4i`) и демонстрация вывода `demo_report.sl`.

`bench/micro/` — автономные микробенчмарки: `bench_mt.sl` (AES на 4 потоках),
`bench_pi.sl` (π на `vec4d`), `bench_dot*.sl` (эволюция dot product от 509 до
27.3 такта), `bench_crypto.sl` и исходный `dot_product.sl`.

Сравнительный стенд с GCC — `bench/vs_c/` (без зависимостей от абсолютных
путей, 7 бенчмарков × 6 вариантов: `sandy`, `sandy_novec`, `c_O2`,
`c_O2_sb` = `gcc -O2 -march=sandybridge`, `c_O3` = `gcc -O3 -march=sandybridge`,
`c_novec`). Одна команда:

```bash
python3 bench/vs_c/run_all.py   # входы → сборка → замер → гейт по baseline.json
```

Стенд измеряет раздельно время компиляции, время исполнения, размер ELF,
инструкции/такты (`perf stat`, если доступен), IPC и пиковый RSS, сохраняет
медиану и разброс в `results.json` и `REPORT.md`, сверяет вывод всех вариантов
и проверяет регрессионный гейт по `baseline.json`. Методика и свежие таблицы —
[`docs/results.md`](docs/results.md) и генерируемый `bench/vs_c/REPORT.md`
(исторический отчёт 10.12.2026 — [`bench/vs_c/RESULTS.md`](bench/vs_c/RESULTS.md)).

Расширенный набор (этап 64) запускается отдельно:

```bash
python3 bench/vs_c/run_all.py --suite extended
```

Он содержит 9 категорий (`x1_branch`, `x2_mem_stream`, `x3_ptr_chase`,
`x4_sort`, `x5_fnv1a`, `x6_aes`, `x7_crc32`, `x8_abi`, `x9_syscall`) × 5
вариантов (`sandy`, `sandy_novec`, `c_O2`, `c_O2_sb`, `c_O3`), пишет отдельные
`bench/vs_c/extended_results.json` и `bench/vs_c/extended_REPORT.md` (gitignored),
собирает дополнительные необязательные события `perf` (`branch-misses`,
`cache-misses`, `page-faults`; недоступность — `null` с причиной) и принимает
явный `--baseline PATH` для extended-гейта (`check.py --suite extended --baseline
PATH`; репозиторный extended baseline не создаётся). Core `b1–b7` и его
`baseline.json` не меняются; extended-набор в обязательный CI не входит.

## 4. Документация для LLM

Спецификация разделена на три контракта (этап 59а, E59-01):
[`SPEC.md`](SPEC.md) — язык: грамматика, типы, операции с сигнатурами,
семантика, модель памяти, диагностика, CLI, примеры и чек-лист;
[`docs/spec/target-sandybridge.md`](docs/spec/target-sandybridge.md) — цель
сборки: ISA, лимиты, запреты (SIGILL) и стоимость инструкций;
[`docs/spec/platform-linux-x86_64.md`](docs/spec/platform-linux-x86_64.md) —
платформа: System V AMD64 ABI, syscall, ELF, рантайм и `--bounds-check`.
Нумерация разделов `SPEC.md` и ссылки `SPEC.md §N` сохранены. По ним любая
языковая модель пишет валидный и быстрый код без доступа к исходникам
компилятора. Машинные ответы для LLM: `--dump-spec` (схема 5,
§10.1), `--context` (схема 1, §10.2), `--dump-capabilities` (схема 1, §10.3),
`--llm --verify` (схема 1, §10.4), `--llm --explain` (схема 1, §10.6),
MCP-сервер `mcp/sandy-mcp` (§10.7, [`docs/ai/agent-integration.md`](docs/ai/agent-integration.md))
и JSON-отчёт сборки (схема 3, §9.1). Для AI-агентов собран отдельный каталог
[`docs/ai/`](docs/ai/README.md) (этап 53): компактный системный промпт,
обзор языка, руководство по генерации, диагностика, верификация, оптимизации,
MCP-интеграция, генерируемые `language-spec.json`/`capabilities.json` и
исполняемые примеры.

Общая навигация находится в [`docs/README.md`](docs/README.md).
Там собраны [`STATUS.md`](STATUS.md), [планы этапов](docs/plans/README.md),
[результаты проверок](docs/results.md),
[технический аудит](docs/technical-audit.md) и
[исходное задание](docs/original-prompt.md).

## Итог

53 этапа: от парсера S-выражений до автоинлайнинга, `cmov`, автовекторизации
редукций и масок, трассировщика лучей, HTTP-сервера, ML-рантайма с CRC32C,
аудиосинтезатора, стабильного машинного JSON-интерфейса для LLM
(`--dump-spec` схемы 5, `--context` и `--dump-capabilities` схемы 1, отчёт
схемы 3 со `suggestions` и полными `details`, верификация `--llm --verify`
схемы 1 с запретительной политикой исполнения), лимитов недоверенного ввода
и опубликованного `STATUS.md`
с машинной сверкой фактов — всё на одном языке, одним компилятором без
зависимостей, с детерминированной сборкой, обязательным CI, MCP-сервером
`mcp/sandy-mcp`, каталогом `docs/ai/*` с компактным системным промптом и
автоприёмкой ARCH.md §18, релизом v3.1.0 (591 тестами на момент релиза) и 738 тестами, включая 596 проверок
настоящих ELF-бинарников.

## Лицензия

Проект учебно-исследовательский, распространяется **как есть**, без каких-либо
гарантий. Лицензия — [MIT](LICENSE): код можно свободно использовать,
модифицировать и распространять при сохранении уведомления об авторстве.

