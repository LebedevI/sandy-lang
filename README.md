# SandyLang (`sandyc`) v1.0.0

**SandyLang** — строго типизированный язык программирования на S-выражениях,
спроектированный для генерации кода нейросетями и компиляции в нативный
машинный код x86-64 строго под микроархитектуру **Intel Xeon E3-1270
(Sandy Bridge)** и **Arch Linux**. Компилятор `sandyc` написан с нуля на
чистом Rust (**ноль внешних зависимостей**), генерирует NASM и собирает
статические 64-битные ELF-бинарники через `nasm` + `ld` — **без libc**.

```lisp
(inline fn addmul ((a i64) (b i64)) i64
  (let (t i64) (i64.mul a b))
  (ret (i64.add t a)))

(fn _start () void
  (print.str "hello from SandyLang\n")
  (print.i64 (call addmul 6 7))   ; 49
  (sys.exit 0))
```

## Обзор и философия проекта

Одна идея: **языковая модель должна уметь писать быстрый код для конкретного
железа, не имея доступа к исходникам компилятора.** Поэтому:

* **Один документ — весь язык.** [`SPEC.md`](SPEC.md) (770 строк, 118 строк
  таблиц операций) описывает грамматику, типы, все 102 встроенные операции с
  сигнатурами и точными x86-инструкциями, модель памяти и выравнивания, ABI и
  чек-лист генератора кода. Компилятор и спецификация сверяются тестами.
* **Ошибка компиляции дешевле SIGILL.** Целевой профиль —
  `x86-64-v2 + AVX 1.0 + SSE4.2 + AES-NI + PCLMULQDQ + POPCNT`; `AVX2`, `FMA`,
  `BMI1/2`, AVX-512 и `VAES` запрещены на уровне семантики. Ловушки реального
  Sandy Bridge (регистровая форма `vbroadcastss`, `vaesenc`) проверены на
  живом железе.
* **Производительность — часть контракта.** Стековый регистровый аллокатор
  (9 GPR + 16 XMM/YMM), AST-инлайнинг `(inline fn ...)`, сквозная промоция
  вложенных циклов, *zero-latency* `vxorps`/`vxorpd`, 64-байтное выравнивание
  (`alloc_aligned`), операнды памяти вместо лишних `vmovups`.
* **Ничего лишнего в рантайме.** Статический ELF без libc: `sys.write`,
  форматированный вывод `i64`/`hex64`/`f64`, строки в `.rodata`,
  многопоточность через `sys.clone` (`0x50F00`) и `sys.futex`, атомики
  `lock xadd`, `pause`, сокеты и файловый ввод-вывод через сырые `syscall`.
  Всё — по System V AMD64 ABI.

## Сводная таблица рекордов (Intel Xeon E3-1270, 4 ядра / 8 потоков, 3.56 ГГц)

| Задача | Результат |
|---|---|
| Микроядро AVX `vec8f` (`bench_dot_v3`, 1 ядро) | эволюция от **509 тактов / 7.15 с** (MVP) до **27.3 такта / 0.383 с** на 50 млн вызовов — **~16.7 GFLOPS**, ускорение **18.6×** |
| Многопоточное AES-128 (`bench_mt`, AES-NI, 4 ядра) | **17.6 ГБ/с** (8 ГБ за **0.465 с**, масштабирование **×3.84**), сверено с NIST FIPS 197 App. B |
| Число π (`bench_pi`, AVX `vec4d` + компенсация Кэхена, 4 ядра) | **100 000 000** интервалов за **0.099 с** (~1 млрд интервалов/с), точность **3.141592653589793** (15 знаков) |
| Нейросетевой инференс — MLP `64→64→8` (`projects/mlp_engine`, 4 ядра) | **8 547 009** инференсов/с (**0.117 µs** на инференс, **78.8 GFLOPS**, IPC 2.24) |
| 4K-рендерер Мандельброта (`projects/mandelbrot`, `3840×2160`, 4 ядра) | **0.121 с** на кадр (**69.1 Mpx/s**, ~5 млрд итераций/с, PPM P6 — 24 883 217 байт) |
| Видео-зум Мандельброта на `vec4d` (`projects/mandelbrot_zoom`, `1920×1080`, 4 ядра) | **3.92 FPS** (**255 мс/кадр**), 180 кадров потоком в `ffmpeg` → H.264 1080p30, 46.9 МБ |
| 3D Ray Tracer Уиттеда (`projects/raytracer`, `1920×1080`, `vec8f`, 4 ядра) | **0.214 с** на кадр (**9.7 MRays/s**, **213 млн** луч-примитив тестов/с, 3 отскока, тени, блики Фонга) |
| HTTP/1.1 сервер на чистых `syscall` (`projects/http_server`, 4 воркера, без libc) | **39 058 RPS** (96 000 запросов за 2.458 с, 0 ошибок, 31.6 МиБ/с); сам сервер при этом 8.6% CPU — упор в клиент |

Методика: `taskset -c 0-3` (физические ядра 0–3, не HT-соседи), минимум из
5–7 прогонов, `perf stat` для тактов/инструкций; для одиночных бенчмарков —
`taskset -c 0`. Разброс времени — из-за Hyper-Threading соседа.

## Структура репозитория

```
src/lexer.rs      токены: числа (0x/0b), строки с escape, комментарии `;`
src/ast.rs        типы (i64/u64/f32/f64/ptr/vec4i/vec4f/vec8f/vec4d) и узлы AST
src/parser.rs     рекурсивный разбор S-выражений, до 5 ошибок за прогон
src/sema.rs       builtin_sig(): 102 операции — единственный источник правды
src/inline.rs     встраивание (inline fn ...) на AST, уникальные имена __inl_*
src/codegen.rs    NASM-кодогенератор: аллокатор, промоция, VEX, рантайм-хелперы
src/main.rs       CLI, вызов nasm и ld
tests/            e2e по этапам 1–17 + регрессия примеров (87 тестов)
SPEC.md           спецификация языка (770 строк) — документация для LLM
bench_*.sl        бенчмарки: dot product (3 версии), AES, потоки, π
projects/         прикладные проекты (см. ниже)
```

## Каталог `projects/` — 5 прикладных проектов

Все проекты — обычные `.sl`-программы: собираются `sandyc` и запускаются как
статические ELF. Бинарники, `.ppm` и `.mp4` в git не попадают (`.gitignore`).

### 1. `projects/mlp_engine` — инференс MLP `64 → 64 → 8`

Детектор 8 геометрических признаков на сетке 8×8: 4608 весов `f32`, слой
считается блоком из 8 нейронов (8 независимых аккумуляторов `vec8f`), ReLU —
`avx.max_ps`, argmax — сравнение через масштабирование. 4 потока по 250 000
инференсов (общие веса read-only, свои блоки активаций).

```bash
./target/release/sandyc projects/mlp_engine/mlp_engine.sl -o projects/mlp_engine/mlp_engine
taskset -c 0-3 ./projects/mlp_engine/mlp_engine
```

### 2. `projects/mandelbrot` — 4K-рендер фрактала (`f32`, `vec8f`)

3840×2160, `max_iter = 256`, маска выживших через `avx.cmp_lt_ps` +
`avx.movemask_ps`, ранний выход без ветвления, 4 потока по чересстрочным
строкам (строка 11 520 байт = 180 кэш-линий). Вывод — PPM P6 в stdout.

```bash
./target/release/sandyc projects/mandelbrot/mandelbrot.sl -o projects/mandelbrot/mandelbrot
taskset -c 0-3 ./projects/mandelbrot/mandelbrot > mandelbrot_4k.ppm
ffmpeg -y -i mandelbrot_4k.ppm mandelbrot_4k.png     # посмотреть
```

### 3. `projects/mandelbrot_zoom` — глубокий зум 180 кадров (`f64`, `vec4d`)

1920×1080, центр `-0.7436438870371587 + 0.1318259042053119i`,
`half_h ×= 0.9` за кадр (увеличение ~1.7·10⁸), `max_iter = 256 + 3·frame`.
4 постоянных воркера с барьерами кадров на futex, циклическая LUT-палитра,
`sqrt`-гамма. Поток PPM кадрами — прямо в `ffmpeg`.

```bash
./target/release/sandyc projects/mandelbrot_zoom/mandelbrot_zoom.sl -o projects/mandelbrot_zoom/mandelbrot_zoom
taskset -c 0-3 ./projects/mandelbrot_zoom/mandelbrot_zoom \
  | ffmpeg -y -f image2pipe -vcodec ppm -r 30 -i - -c:v libx264 -pix_fmt yuv420p -crf 18 mandelbrot_zoom.mp4
```

### 4. `projects/raytracer` — трассировщик лучей Уиттеда (`vec8f`)

1920×1080, пакет из 8 лучей (SoA: origin/dir/color — векторы), 3 сферы
(хром `reflect=0.85`, рубин `0.35`, изумруд `0.45`) и шахматный пол `y=-1`
(`0.30`), 3 отскока отражений, теневые лучи, блик Фонга, градиентное небо,
гамма через `avx.sqrt_ps`, нормали — `avx.rsqrt_ps` + шаг Ньютона.

```bash
./target/release/sandyc projects/raytracer/raytracer.sl -o projects/raytracer/raytracer
taskset -c 0-3 ./projects/raytracer/raytracer > scene.ppm
ffmpeg -y -i scene.ppm scene.png                     # посмотреть
```

### 5. `projects/http_server` — HTTP/1.1 сервер на чистых syscall

IPv4 TCP на `0.0.0.0:8080`, `SO_REUSEADDR`, backlog 128, 4 воркера по
`sys.accept` (у каждого свой буфер 1 МиБ), никакого libc — только
`sys.socket/bind/listen/accept/read/write/close` и `rt_sigaction(SIG_IGN)`.

| Маршрут | Ответ |
|---|---|
| `GET /` | HTML-страница статуса, счётчик запросов на `atomic.add_i64` |
| `GET /api/stats` | JSON: `requests`, `crc32c` строки запроса (SSE4.2), `dot64` (AVX `vec8f`) = 192 |
| `GET /image.ppm` | 512×512 PPM (786 432 Б), фрактал на `vec8f` рисуется на лету в буфер потока |
| прочее | `404 Not Found` |

```bash
./target/release/sandyc projects/http_server/http_server.sl -o projects/http_server/http_server
taskset -c 0-3 ./projects/http_server/http_server &
curl -s http://127.0.0.1:8080/api/stats
curl -s http://127.0.0.1:8080/image.ppm -o /tmp/http.ppm
```

## Быстрый старт (Arch Linux)

Зависимости:

```bash
sudo pacman -S --needed rust nasm binutils ffmpeg
```

Сборка, тесты и прогон:

```bash
cargo build --release          # бинарник: target/release/sandyc
cargo test                     # 87 тестов: реальный ELF, код возврата и stdout

./target/release/sandyc demo_report.sl && ./demo_report
./target/release/sandyc bench_pi.sl    && taskset -c 0-3 ./bench_pi
./target/release/sandyc bench_mt.sl    && taskset -c 0-3 ./bench_mt
```

CLI:

```
sandyc <файл.sl> [-o <исполняемый>] [-S] [-v] [--bounds-check]
```

| Опция | Значение |
|---|---|
| `-o <path>` | имя выходного ELF (по умолчанию — имя файла без `.sl`) |
| `-S` | только сгенерировать `.asm` рядом с исходником, не вызывать nasm/ld |
| `-v` | печать этапов компиляции (лексер → парсер → sema → inline → кодоген → asm/ld) |
| `--bounds-check` | проверка границ каждого обращения к памяти: выход за буфер — `PANIC` в stderr и код 101; без флага оверхед нулевой |
| `-h` | справка |

Пайплайн: `.sl` → лексер → парсер (AST) → семантический анализ →
встраивание `inline fn` → NASM `.asm` → `nasm -f elf64` → `ld` →
статический ELF без libc.

## Документация для LLM

[`SPEC.md`](SPEC.md) — исчерпывающая спецификация: грамматика, типы, все
операции с сигнатурами и точными инструкциями, модель памяти и выравнивания,
ABI, ограничения Sandy Bridge, чек-лист генератора кода и 20 правил, которым
обязан следовать код на SandyLang. По ней любая языковая модель пишет
валидный и быстрый код без доступа к исходникам компилятора.

## Лицензия

Проект учебно-исследовательский, распространяется как есть.
