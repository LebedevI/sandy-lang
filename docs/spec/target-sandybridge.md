# Цель сборки: Sandy Bridge (x86-64, AVX 1.0)

Нормативный контракт цели SandyLang (этап 59а, E59-01). Язык описан в
[`SPEC.md`](../../SPEC.md), платформа — в
[`platform-linux-x86_64.md`](platform-linux-x86_64.md).

## 1. Цель и набор инструкций

| Параметр | Значение |
|---|---|
| CPU | Intel Xeon E3-1270 (v1), микроархитектура Sandy Bridge |
| Набор инструкций | `x86-64` базовый, SSE, SSE2, SSE3, SSSE3, SSE4.1, SSE4.2, AVX 1.0, AES-NI, PCLMULQDQ, POPCNT |
| Запрещённые наборы | AVX2, FMA, BMI1, BMI2, AVX-512, VAES |
| Ширина вектора | 256 бит (YMM — только `float`/`double`), 128 бит (XMM) |
| Кэш-линия | 64 байта |
| Синтаксис ассемблера | NASM (`nasm -f elf64`) |

Факты цели заданы один раз — в `src/target/sandybridge.rs`
(`TargetDescription`, этап 55); кодоген, `spec` (`--dump-spec`), `context`,
`sema`, диагностика и справка читают их оттуда. Профиль:
`target.microarchitecture = "sandybridge"`, `target.features =
["x86-64-v2","AVX","SSE4.2","AES-NI","PCLMULQDQ","POPCNT"]`,
`target.forbidden = ["AVX2","FMA","BMI1","BMI2","AVX-512","VAES"]`,
`registers.gpr_pool = 14`, `registers.vec_pool = 16` (списки
`caller_saved`/`callee_saved`/`scratch`/`vec_scratch` — в §3),
`vector_width_bits = 256`, `cache_line_bytes = 64`.

## 2. Что ЗАПРЕЩЕНО (SIGILL на целевом CPU)

| Запрещено | Почему | Пример недопустимого кода |
|---|---|---|
| AVX2 | Нет в Sandy Bridge | 256-битные целочисленные операции на YMM |
| AVX-512 (`zmm`) | Нет в Sandy Bridge | любые `*zmm*` |
| FMA3 / FMA4 | Нет в Sandy Bridge | `vfmadd*` |
| BMI1 / BMI2 | Нет в Sandy Bridge | `pdep`, `pext`, `tzcnt`, `lzcnt`, `shlx`, `shrx` |
| VAES (`vaesenc`, `vaesdec`, ...) | Появились с AVX-512, в Sandy Bridge нет | любые `vaes*` |

**Правило 256 бит:** регистры `YMM` разрешено использовать **только** для
`float`/`double` (типы `vec8f`, `vec4d`). Целочисленных 256-битных векторных
типов в языке нет вообще, поэтому выразить такую операцию невозможно.

**Ловушка, проверенная на железе:** форма `vbroadcastss ymm, xmm`
(с источником в регистре) — это AVX2, она даёт `SIGILL`. Компилятор всегда
генерирует форму с источником в памяти: `vbroadcastss ymm0, dword [rsp]`.

## 3. Лимиты цели

Сводка ограничений, влияющих на генерируемый код; нормативные детали —
по ссылкам.

| Лимит | Значение | Где нормативно |
|---|---|---|
| Параметры функции | не больше 6 целочисленных (`i64`/`u64`/`ptr`) и не больше 8 векторных/плавающих (`f32`/`f64`/`vec4i`/`vec4f`/`vec8f`/`vec4d`) | [`platform-linux-x86_64.md`](platform-linux-x86_64.md) §3 (ABI) |
| Вложенность форм/выражений | 256 (`parser::MAX_NESTING`) | [`SPEC.md`](../../SPEC.md) §4.1 |
| Регистровые пулы цели | 14 GPR (`gpr_pool`: 9 caller-saved + 5 callee-saved, `rsp`/`rbp` не аллоцируются), скретч `rcx`/`r11` → 12 аллоцируемых; 16 XMM/YMM (все caller-saved), скретч `xmm14`/`xmm15` → 14 аллоцируемых | [`platform-linux-x86_64.md`](platform-linux-x86_64.md) §3 |
| Таблица `sys.mmap` (рантайм) | 64 живых записи | [`platform-linux-x86_64.md`](platform-linux-x86_64.md) §4 |
| Выравнивание стека перед `call` | 16 байт | [`platform-linux-x86_64.md`](platform-linux-x86_64.md) §3 |
| Кэш-линия | 64 байта | этот файл, §1 |
| Векторы YMM | только `float`/`double`; целочисленных 256-битных типов нет | этот файл, §2 |

## 4. Стоимость инструкций и микроархитектурные ограничения

Численные оценки сняты на целевом Xeon E3-1270 (Sandy Bridge); абсолютные
замеры — в [`docs/results.md`](../../docs/results.md) и
[`bench/vs_c/RESULTS.md`](../../bench/vs_c/RESULTS.md).

* **Нулевой broadcast** (`0`, `0.0`, `(i64.to_f32 0)`, `(i64.to_f64 0)`) —
  xor-идиома `vxorps`/`vxorpd`/`vpxor` регистра с самим собой: на Sandy Bridge
  распознаётся на переименовании, **0 тактов**, без обращения к памяти и без
  исполнительного порта ([`SPEC.md`](../../SPEC.md) §6.8).
* **Копии 256-битных векторов.** `vmovaps`/`vmovups` на Sandy Bridge делят
  один исполнительный порт с векторными операциями; лишняя копия удваивает
  время горячего цикла (**8 тактов вместо 16**). Поэтому аккумуляция на месте
  (`(set v (op ... v ...))`) обязательна ([`SPEC.md`](../../SPEC.md) §6.6а).
* **Границы `--bounds-check`.** Guard — вызов `__rt_check_bounds`: адрес и
  длина считаются через скретч `r11`/`rcx` (аргументы `rdi`/`rsi`),
  задействованные в инструкции caller-saved регистры-операнды на время вызова
  сохраняются `push`/`pop`, выравнивание `rsp` перед вызовом добивается
  локально. Точка guard входит в клоббер-точки аллокатора, поэтому живые через
  неё значения в caller-saved не размещаются. На микро-тесте этапа 38 (10 млн
  пар `store+load`) — 0.004 с → 0.083 с (≈21×, **~14 тактов на проверку**).
  Рантайм-контракт — [`platform-linux-x86_64.md`](platform-linux-x86_64.md) §4.
* **Отсутствие FMA/AVX2** означает раздельные умножение и сложение (FMA) и
  только 128-битные целочисленные векторы (AVX2); 256-битные YMM-операции
  допустимы только для `float`/`double`.
* **Регистровые пулы и глобальный аллокатор (E61-01…E61-04).** Целочисленный
  пул — 14 GPR, векторный — 16 XMM/YMM; скретч-резерв не выдаётся аллокатору
  (E61-02, `--dump-spec` → `registers`):

| Пул | Состав | Скретч-резерв (не аллоцируется) | Аллоцируемых |
|---|---|---|---|
| Целочисленный (14 GPR) | caller-saved: `rax`, `rcx`, `rdx`, `rsi`, `rdi`, `r8`–`r11` (9); callee-saved: `rbx`, `r12`–`r15` (5); `rsp`/`rbp` не аллоцируются | `rcx` (`cl` переменного сдвига и клоббер `syscall`), `r11` (клоббер `syscall`, guard и параллельные пересылки) | 12 (7 caller-saved + 5 callee-saved) |
| Векторный/float (16 XMM/YMM) | `xmm0`–`xmm15` (`ymm0`–`ymm15` для 256-битных); все caller-saved по System V AMD64; скалярные float и `vec*` делят пул | `xmm14`, `xmm15` | 14 |

  Исторический пул 9 целых (`INT_POOL`) и 16 векторных регистров заменён:
  liveness и Live Intervals на IR (`src/ir/liveness.rs`) → расширение
  Poletto–Sarkar с «дырами» (IR не SSA) и spill
  (`src/backend/x86_64/regalloc.rs`) → `RegAllocMap` → эмиттер
  (`src/backend/x86_64/emit_ra.rs`); `lower.rs` применяет `ir::opt::optimize` и
  порядок блоков (`compute_layout`). Прежние `CAP_SCHEDULE`, продвижение слотов,
  LIFO-скретч-пул и `save_live_for_call`/`restore_live` удалены (E61-04b).
* **Spill, `crosses_call` и кадр.** Точки клоббера — `Call`, `Spawn`, `sys.*`,
  `print.*`, `atomic.*`, `thread.spawn`, `time.now_ns`,
  futex/mmap/munmap-хелперы и guard `--bounds-check`; консервативная модель
  затирает все caller-saved GPR и все XMM/YMM. Целочисленный интервал, живой
  через клоббер-точку, получает приоритетно callee-saved (`rbx`, `r12`–`r15`),
  избыток и все XMM/YMM через вызов уходят в слот кадра целиком (интервал не
  «спасается» save/restore вокруг вызова). Слоты кадра: 8 Б (скаляры и
  указатели), 16 Б (`vec4i`/`vec4f`), 32 Б (`vec8f`/`vec4d`); выравнивание
  кадра `FRAME_ALIGN = 16`, смещения относительно `rbp` кратны 16. В прологе
  сохраняются только реально использованные callee-saved (по фиксированным
  адресам под кадром), `rsp` кратен 16 в теле функции (перед `call` ABI
  соблюдён; у `_start` резервируются дополнительно 8 Б, так как входной `rsp`
  кратен 16). 32-байтные векторы в кадре читаются/пишутся невыровненными
  `vmovups`/`vmovdqu` — выравнивание по 32 не делается.
* **Пересылки, свёртка и ограничения.** Фиксированные ограничения инструкций —
  в `src/backend/x86_64/abi.rs`; циклы параллельных пересылок в фиксированные
  регистры разрешаются скретчами класса (`rcx`/`r11`, `xmm14`/`xmm15`),
  константы материализуются в целевой регистр, копии `Copy`/аргументов/
  результатов вызова коалесцируются. В `emit_ra.rs` (E61-04a, `f1c36ac`) есть
  точечная локальная свёртка одноразовых чистых временных слотов внутри блока
  и адресов `[base+index*scale+disp]` (включая memory-операнды FP/vector);
  под `--bounds-check` свёртка адресов/загрузок отключена, чтобы не обходить
  guard. Спец-понижения `Select` → `cmov`/CF-чётность, `MulAddConst` → `lea`,
  нулевые аккумуляторы и `defer_latch_increment` сохранены.

## 5. Переносимые операции `vec.*` (E59-02, ADR-001)

Слой 1 языка (`vec.add`, `vec.mul`, `vec.load`, `vec.store`, `vec.splat`,
[`SPEC.md`](../../SPEC.md) §6.15) не зависит от регистров; на Sandy Bridge он
понижается в архитектурные инструкции без накладных расходов:

| `vec.*` + `T` | Понижение на Sandy Bridge |
|---|---|
| `vec.add` | `vec4i` → `vpaddd` (`sse.add_epi32`), `vec4f` → `vaddps`, `vec8f` → `vaddps ymm`, `vec4d` → `vaddpd` |
| `vec.mul` | `vec4i` → `vpmulld` (SSE4.1), `vec4f` → `vmulps`, `vec8f` → `vmulps ymm`, `vec4d` → `vmulpd` |
| `vec.load`/`vec.store` | `vec4i` → `vmovdqu`, `vec4f`/`vec8f`/`vec4d` → `vmovups` (`ymm` для 256-битных), выравнивание не требуется |
| `vec.splat` | `vec4i` → `vmovd d`+`vpshufd 0` (`sse.broadcast_epi32`), `vec4f` → `vbroadcastss xmm`, `vec8f` → `vbroadcastss ymm`, `vec4d` → `vbroadcastsd ymm` (только форма с памятью — см. §2) |

`vec8f`/`vec4d` на этой цели — один `ymm`-регистр (256 бит); на 128-битной
цели они легализуются расщеплением на два 128-битных регистра
([`ADR-001`](../architecture/adr-001-vec-types-and-128bit-target.md)).
Операции слоя 2 (`sse.*`/`avx.*`/`aes.*`/`sse4.crc32c`) остаются
архитектурными расширениями этой цели и не эмулируются на других.
