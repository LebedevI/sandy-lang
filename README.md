# SandyLang (`sandyc`) v2.0.0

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

## Суть проекта и ключевые возможности

Одна идея: **языковая модель должна уметь писать быстрый код для конкретного
железа, не имея доступа к исходникам компилятора.** За 19 этапов из этого
выросло следующее.

* **Один документ — весь язык.** [`SPEC.md`](SPEC.md) (828 строк) описывает
  грамматику, типы, все **115** встроенных операций с сигнатурами и точными
  x86-инструкциями, модель памяти и выравнивания, ABI, ограничения Sandy
  Bridge и чек-лист генератора кода. Спецификация и компилятор сверяются
  тестами: каждый документированный пример обязан давать указанный код возврата.
* **Ошибка компиляции дешевле SIGILL.** Целевой профиль —
  `x86-64-v2 + AVX 1.0 + SSE4.2 + AES-NI + PCLMULQDQ + POPCNT`; `AVX2`, `FMA`,
  `BMI1/2`, AVX-512 и `VAES` запрещены на уровне семантики. Ловушки реального
  Sandy Bridge (регистровая форма `vbroadcastss`, `vaesenc`) проверены на
  живом железе и закреплены тестами.
* **Воспроизводимые сборки.** Кодогенерация детерминирована: все таблицы
  компилятора — `BTreeMap`/`BTreeSet`, метки выдаются монотонными счётчиками.
  Два прогона на одном исходнике дают байт-в-байт одинаковый `.asm` и ELF
  (тесты `e2e_stage20`), в том числе с `--bounds-check`.
* **Производительность — часть контракта.** Стековый регистровый аллокатор
  (9 GPR + 16 XMM/YMM), AST-инлайнинг `(inline fn ...)`, сквозная промоция
  вложенных циклов, *zero-latency* `vxorps`/`vxorpd`, 64-байтное выравнивание
  под кэш-линию (`alloc_aligned`), операнды памяти вместо лишних `vmovups`.
* **Нативный рантайм Linux без libc.** Статический ELF, только `syscall`:
  файловый ввод-вывод (`sys.read`/`sys.write`/`sys.close`), потоки
  (`sys.clone` с флагами `0x50F00`) и синхронизация (`sys.futex_wait`/`wake`,
  атомики `lock xadd`, `cpu.pause`), сигналы (`rt_sigaction`), TCP/IPv4
  (`socket`/`setsockopt`/`bind`/`listen`/`accept`). Всё по System V AMD64 ABI.

## Два режима компиляции

| Режим | Флаг | Что делает |
|---|---|---|
| **Боевой** (по умолчанию) | — | Ноль лишних инструкций: ассемблер не отличается от «эталонного» ни на байт, максимальная скорость на кремнии. |
| **Безопасный** | `--bounds-check` | Перед каждым `load.*`/`store.*`/`avx.load_*`/`avx.store_*`/`sse.*`/`atomic.*` вызывается `__rt_check_bounds`: он ищет буфер (из `alloc_aligned` или строковый литерал `.rodata`), в который диапазон `[addr, addr+size)` входит целиком. Выход за пределы → `[sandyc] PANIC: memory out-of-bounds access` в stderr и код возврата **101**. |

Проверка стоит **~14 тактов** (семь инструкций: `push rdi/rsi`, `lea`, `mov`,
`call`, два `pop`) и **не занимает регистров пула** — поэтому даже плотный
`mlp_engine` компилируется с флагом без ошибок «исчерпан пул скретч-регистров».
На микро-тесте 10 млн пар `store+load` это 0.004 с → 0.083 с (≈21×); без флага
оверхед ровно нулевой — ни хелпера, ни таблицы, ни одного лишнего байта.

```bash
./target/release/sandyc prog.sl -o prog                    # боевой режим
./target/release/sandyc prog.sl --bounds-check -o prog_db  # с проверкой границ
```

## Сводная таблица рекордов (Intel Xeon E3-1270, 4 ядра / 8 потоков, 3.56 ГГц)

| Задача | Результат |
|---|---|
| Микроядро AVX `vec8f` (`bench_dot_v3`, 1 ядро) | эволюция от **509 тактов / 7.15 с** (MVP) до **27.3 такта / 0.383 с** на 50 млн вызовов — **~16.7 GFLOPS**, ускорение **18.6×** |
| Многопоточное AES-128 (`bench_mt`, AES-NI, 4 ядра) | **17.6 ГБ/с** (8 ГБ за **0.465 с**, масштабирование **×3.84**), сверено с NIST FIPS 197 App. B |
| Число π (`bench_pi`, AVX `vec4d` + компенсация Кэхена, 4 ядра) | **100 000 000** интервалов за **0.099 с** (~1 млрд интервалов/с), точность **3.141592653589793** (15 знаков) |
| Нейросетевой инференс — MLP `64→64→8` (`projects/mlp_engine`, 4 ядра) | **8 547 009** инференсов/с (**0.117 µs** на инференс, **78.8 GFLOPS**, IPC 2.24) |
| 4K-рендерер Мандельброта (`projects/mandelbrot`, `3840×2160`, 4 ядра) | **0.109 с** на кадр (**76.1 Mpx/s**, ~5.5 млрд итераций/с, PPM P6 — 24 883 217 байт; 2.33 млрд инструкций вместо 2.89 млрд после Этапа 25) |
| Видео-зум Мандельброта на `vec4d` (`projects/mandelbrot_zoom`, `1920×1080`, 4 ядра) | **3.92 FPS** (**255 мс/кадр**), 180 кадров потоком в `ffmpeg` → H.264 1080p30, 46.9 МБ |
| 3D Ray Tracer Уиттеда (`projects/raytracer`, `1920×1080`, `vec8f`, 4 ядра) | **0.188 с** на кадр (**11.0 MRays/s**, **243 млн** луч-примитив тестов/с, 3 отскока, тени, блики Фонга) |
| HTTP/1.1 сервер на чистых `syscall` (`projects/http_server`, 4 воркера) | **39 058 RPS** (96 000 запросов за 2.458 с, 0 ошибок, 31.6 МиБ/с); сам сервер при этом 8.6% CPU — упор в клиент |
| Обучение MLP `64→64→8` с нуля (`projects/mlp_train`, backprop + mini-batch SGD, 4 ядра) | **16 000** примеров за **0.040 с** (**400 000** примеров/с, **7.8 GFLOPS**); точность **12.5% → 100%** (8/8), MSE **0.537 → 0.00047**; с `--bounds-check` тот же результат за 0.20 с |
| Векторный поиск по файлу (`projects/fastgrep`, mmap + `vpcmpeqb` + 4 ядра) | **256 МиБ за 0.034 с = 7.9 ГБ/с** (246 950 совпадений — ровно как `grep -c`; у `grep` 0.162 с = 1.66 ГБ/с, то есть **4.8×**), IPC 2.13, 305 тыс. промахов кэша |
| ML-рантайм (`projects/ml_runtime`, обучение → файл `model.slm` → инференс из mmap) | экспорт **0.044 с** (18 752 байта, CRC32C `0x316d9cc8`), инференс **1 000 000 проходов за 0.122 с** (**8.2 млн проходов/с, 75 GFLOPS**, 3909 млн инструкций); порча одного бита ловится за ~1 мс с кодом 2 |
| Векторный аудиосинтезатор (`projects/synth`, 4 партии + дилей, `vec8f`) | **16 секунд** стерео 48 кГц / 16 бит за **78–88 мс** (**180–205× реального времени**), WAV 3 072 044 байта; гармония проверена спектрально (55 Гц в Am в **47×** сильнее, чем вне его) |
| Самоизмеряемый бенчмарк (`projects/self_bench`, `time.now_ns` внутри программы) | 20 млн итераций векторного ядра: **45–48 мс**, **52.7–56 GFLOPS** (8 независимых аккумуляторов `vec8f`, 128 FLOP на итерацию) — время и GFLOPS считает сама программа, без `time`/`perf`; после in-place аккумуляции (Этап 25) вдвое быстрее прежних 96 мс / 26.5 GFLOPS |

Методика: `taskset -c 0-3` (физические ядра 0–3, не HT-соседи), минимум из
5–7 прогонов, `perf stat` для тактов/инструкций; для одиночных бенчмарков —
`taskset -c 0`. Разброс времени — из-за Hyper-Threading соседа. В таблице —
лучшие прогоны на незагруженной машине; при фоновой нагрузке те же тесты дают
на 5–10 % хуже (например, `bench_mt` 0.50–0.53 с вместо 0.465 с, `bench_pi`
0.102–0.108 с вместо 0.099 с).

## Структура репозитория

```
src/lexer.rs      токены: числа (0x/0b), строки с escape, комментарии `;`
src/ast.rs        типы (i64/u64/f32/f64/ptr/vec4i/vec4f/vec8f/vec4d) и узлы AST
src/parser.rs     рекурсивный разбор S-выражений, до 5 ошибок за прогон
src/sema.rs       builtin_sig(): 115 операций — единственный источник правды
src/inline.rs     встраивание (inline fn ...) на AST, уникальные имена __inl_*
src/codegen.rs    NASM-кодогенератор: аллокатор, промоция, VEX, рантайм-хелперы
src/main.rs       CLI, вызов nasm и ld
tests/            e2e по этапам 1–20 + регрессия примеров (103 теста)
SPEC.md           спецификация языка (828 строк) — документация для LLM
bench_*.sl        бенчмарки: dot product (3 версии), AES, потоки, π
projects/         прикладные проекты (см. ниже)
```

5630 строк Rust без единой внешней зависимости.

## Каталог `projects/` — 10 прикладных проектов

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

### 6. `projects/mlp_train` — обучение MLP `64 → 64 → 8` с нуля

Полный цикл обучения на SandyLang без фреймворков: forward на `vec8f`,
MSE-лосс, backprop (`δ2 = ŷ − y`, `dW2 += δ2·h1`, `g = W2ᵀδ2`,
`δ1 = g ⊙ [z1 > 0]`, `dW1 += x·δ1`) и mini-batch SGD. 8 классов паттернов
8×8, вход зашумляется LCG (12.5 % пикселей, доля шума затухает к 500-й эпохе),
батч 32 = 4 потока × 8 примеров, у каждого свой блок градиентов (19 КБ,
целиком в кэше), барьер эпохи на `futex`, суммирование градиентов и шаг
`W ← W − η/32·ΣdW` — векторами на главном потоке.

```bash
./target/release/sandyc projects/mlp_train/mlp_train.sl -o projects/mlp_train/mlp_train
taskset -c 0-3 ./projects/mlp_train/mlp_train
# то же с контролем границ памяти (результат идентичен, ~5x медленнее):
./target/release/sandyc projects/mlp_train/mlp_train.sl --bounds-check -o /tmp/mlp_train_db
taskset -c 0-3 /tmp/mlp_train_db
```

Вывод: `Epoch 0 … 500` с loss и accuracy; 12.5 % (1/8) на старте → 100 % (8/8)
к 100-й эпохе, MSE 0.00047 к 500-й.

### 7. `projects/fastgrep` — поиск подстроки по файлу на 7.9 ГБ/с

`./fastgrep <pattern> <file>`: `sys.open` + `sys.fstat` + `sys.mmap` (файл не
копируется), 4 потока делят файл на чанки и сканируют по 16 байт за итерацию —
`sse.broadcast_u8` первого и последнего байта искомой строки,
`vpcmpeqb`+`vpand`+`vpmovmskb`, кандидаты перебираются через `bsf` (`i64.ctz`)
и проверяются побайтово. Совпадение на стыке чанков считается ровно один раз.

```bash
./target/release/sandyc projects/fastgrep/fastgrep.sl -o projects/fastgrep/fastgrep
./projects/fastgrep/fastgrep SandyBridge /tmp/test_corpus.txt
grep -c SandyBridge /tmp/test_corpus.txt      # сверка: числа совпадают
```

### 8. `projects/ml_runtime` — обучение → файл модели → инференс из mmap

Две автономные программы: `export_model` учит сеть `64 → 64 → 8` с нуля и
пишет бинарный файл модели, `ml_infer` читает его с диска, проверяет
целостность и гоняет инференс прямо из отображённой страницы.

```bash
./target/release/sandyc projects/ml_runtime/export_model.sl -o projects/ml_runtime/export_model
./target/release/sandyc projects/ml_runtime/ml_infer.sl     -o projects/ml_runtime/ml_infer
./projects/ml_runtime/export_model /tmp/model.slm     # 18 752 байта, crc32c = 0x316d9cc8
./projects/ml_runtime/ml_infer    /tmp/model.slm      # 8/8 классов, 1 000 000 проходов
```

Формат `model.slm` (18 752 байта = ровно 293 кэш-линии):

```
0..8     magic 0x4D4C535F59444E53 ("SNDY_SLM")
8..16    размер блока весов = 18 720
16..24   CRC32C блока весов (аппаратный sse4.crc32_u64, Castagnoli)
24..32   резерв (0)
32..     W1[64][64] f32 (16 384) | B1[64] (256) | W2[8][64] (2 048) | B2[8] (32)
```

Смещение 32 кратно размеру `vec8f`, поэтому `avx.load_ps` читает веса прямо из
`mmap` — копирования в `.bss` нет. Заголовок пишется последним, CRC считается
по готовому блоку весов. `ml_infer` отвергает файл с кодом 2, если не сошёлся
размер, magic или CRC32C (один испорченный бит — уже отказ).

### 9. `projects/self_bench` — бенчмарк, который меряет себя сам

```bash
./target/release/sandyc projects/self_bench/self_bench.sl -o projects/self_bench/self_bench
taskset -c 0 ./projects/self_bench/self_bench
```

```
vec8f kernel: 8 accumulators x (mul+add), 128 FLOP per iteration
iterations: 20000000
elapsed_ns: 46000000
elapsed_ms: 46
GFLOPS: 55.652
checksum: 2632
```

Время берётся `time.now_ns` (CLOCK_MONOTONIC через syscall 228), GFLOPS
программа считает сама: `FLOP / нс` — это и есть ГФЛОПС, потому что 1e9 нс = 1 с.

Горячий цикл — ровно две инструкции на аккумулятор:
`vmulps ymm2, ymm2, ymm0` и `vaddps ymm2, ymm2, ymm1`, ни одного `vmovaps`.
До Этапа 25 кодоген считал `(set acc (op ... acc ...))` через временный регистр
с копией обратно; 256-битные перемещения делят один порт, и цикл занимал 16
тактов вместо 8 — отсюда прежние 26.5 GFLOPS и 96 мс.

### 10. `projects/synth` — векторный аудиосинтезатор (16 секунд стерео)

```bash
./target/release/sandyc projects/synth/synth.sl -o projects/synth/synth
./projects/synth/synth                     # -> projects/synth/track.wav
ffprobe projects/synth/track.wav           # pcm_s16le, 48000 Hz, 2 ch, 16.00 s
```

```
peak: 27179
rms: 6842
synth: 16.000 s stereo @ 48000 Hz / 16 bit, 120 BPM, 32 beats
synthesis_ms: 78
synthesis_us: 78099
synthesis_ns: 78099047
realtime_factor: 204
written_bytes: 3072044
```

Четыре партии (Am–F–C–G, 32 доли): бас «пила + суб-синус», пэд из трёх нот по две
расстроенные пилы (`f` и `f*1.006`) с однополюсным ФНЧ, частота среза которого
качается LFO 0.25 Гц, бочка — синус со свипом 150→45 Гц, хай-хэт — шум Xorshift64
с огибающей 40 мс. Дальше стерео-дилей 18 000 сэмплов (3/8 доли) с перекрёстной
обратной связью, лимитер `avx.max_ps`/`avx.min_ps` в [-0.95, 0.95] и квантование
в `i16` через `store.u16`.

Как считается звук: фаза голоса живёт скаляром, а на блок из 8 сэмплов
раскладывается вектором — `pk = p + [0..7]*d`, `r = round(pk)` через магическое
`2^23`, `frac = pk - r` (это и есть фаза в долях периода). Пила = `2*frac`,
синус — полином Тейлора до `x^13` (макс. ошибка 2.1e-5 ≈ −93 дБ, в тестах
сверяется с `math.sin`). Фазу обязательно держать в `[0,1)`: при ~300 периодах
f32 теряет проценты точности, и бас к пятому такту уезжает по высоте — на этом
я и попался, пока не прогнал спектральный анализ по тактам.

## Быстрый старт (Arch Linux)

Зависимости:

```bash
sudo pacman -S --needed rust nasm binutils ffmpeg
```

Сборка, тесты и прогон:

```bash
cargo build --release          # бинарник: target/release/sandyc
cargo test                     # 103 теста: реальный ELF, код возврата и stdout

./target/release/sandyc demo_report.sl && ./demo_report
./target/release/sandyc bench_pi.sl    && taskset -c 0-3 ./bench_pi
./target/release/sandyc bench_mt.sl    && taskset -c 0-3 ./bench_mt

# то же, но с контролем границ памяти
./target/release/sandyc projects/mlp_engine/mlp_engine.sl --bounds-check -o /tmp/mlp_db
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
операции с сигнатурами и точными инструкциями, модель памяти и выравнивания
(включая §7.1 — модель `--bounds-check`), ABI, ограничения Sandy Bridge,
чек-лист генератора кода и 20 правил, которым обязан следовать код на
SandyLang. По ней любая языковая модель пишет валидный и быстрый код без
доступа к исходникам компилятора.

## Лицензия

Проект учебно-исследовательский, распространяется как есть.
