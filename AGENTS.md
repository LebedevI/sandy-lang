<!-- rtk-instructions v2 -->
# RTK

Prefix external programs with `rtk`: `rtk git status`, `rtk cargo test`,
`rtk npm run build`, `rtk ls src/`; keep prefixes inside chains such as `rtk git add . &&
rtk git commit -m "msg"`. Programs without an RTK filter run as-is, so prefixing from `PATH`
is safe. Do not prefix shell builtins or keywords: `test`, `[`, `read`, `cd`, `echo`, `export`,
`eval`, `source`, `printf`, or shadowed `env`; run the native command directly when needed.

# Command output

Command output here is condensed to save tokens, keeping every signal and
dropping costly noise. Treat it as the complete result: run commands
normally, and batch related commands into one call to avoid extra turns.
Truncated results state their recovery path in their own output. Re-run a
command as `rtk bypass <cmd>` only when its result is unusable: empty when
output was clearly expected, contradicting its exit code, or garbled.

## About RTK

RTK (Rust Token Killer) is a CLI proxy that filters command output to save tokens; behavior and exit code are unchanged.

- `rtk gain` / `rtk gain --history` — token savings, overall and per command.
- `rtk bypass <cmd>` — run a command unfiltered, still tracked.
- `RTK_DISABLED=1 <cmd>` — skip RTK for one command.
- `rtk discover` — find past commands RTK could have condensed.
<!-- /rtk-instructions -->

# SandyLang — постоянные инструкции для AI-агентов

Репозиторий: https://github.com/LebedevI/sandy-lang. Компилятор SandyLang
(`sandyc`) на Rust, цель — Intel Xeon E3-1270 (Sandy Bridge, x86-64-v2, AVX 1.0).

Источник истины по языку — `SPEC.md`; машинные факты сборки — `STATUS.md`
(сверяется `scripts/status.py --check`); каталог документации для агентов —
[`docs/ai/README.md`](docs/ai/README.md): компактный системный промпт (раздел
«Системный промпт для агента»), обзор языка, руководство по генерации,
диагностика, верификация, оптимизации, MCP-интеграция и исполняемые примеры.
`ARCH.md` — исходное техзадание (промпт), а не документация текущего
состояния; его предложения реализованы этапами 46–53 (26.12.2026).
Не выдумывай конструкции и флаги: проверяй по `SPEC.md`, `sandyc -h`,
`sandyc --dump-spec`, `STATUS.md`.

## 1. Как изучать спецификацию

Читай в таком порядке (целиком `SPEC.md` не читай — он большой):

1. `STATUS.md` — факты сборки (версия, тесты, LOC), реализованные
   возможности, ограничения, техдолг, ближайшие приоритеты.
2. `README.md` — быстрый старт, CLI, примеры, методика замеров.
3. `docs/README.md` — карта документации; `docs/ci.md` — что проверяет CI и
   какие ограничения; `docs/results.md` — история этапов и замеров (читай
   только хвост: `tail -n 50 docs/results.md`).
4. `SPEC.md` — адресно: сначала оглавление `grep -n '^## \|^### ' SPEC.md`,
   затем нужный раздел. Основные: §1 платформа и запреты, §3 типы,
   §4 грамматика и §4.1 требования к программе, §5 формы, §6 все операции,
   §7 память и `--bounds-check`, §8 ABI и автовекторизация, §9 диагностика,
   §10 CLI, `--dump-spec`, `--context`/`--dump-capabilities` и `--llm --verify`
   (§10.1–10.4), §12 чек-лист генератора кода, §13 эталонная модель
   (`slref`/`slgen`/`sldiff`), §14 стандартная библиотека `lib/std.sl`
   (константы syscall, память/строки/`pnum`/`pfx`/`write_all`, ГПСЧ, futex;
   файл без `_start`, подключается `(import "../lib/std.sl")`).
5. `ARCH.md` — только как контекст задачи; актуальное поведение сверяй с
   компилятором.

Машинные источники истины (дешевле и надёжнее чтения прозы):
- `./target/release/sandyc --dump-spec` — манифест схемы 3: версия, target и
  запрещённые наборы инструкций, типы, 176 операций с категориями, 22 кода и
  каталог диагностик (со `stages`), каталоги оптимизаций, `grammar`,
  `semantics`, `memory`, `limits`, `vectorization`, `unsupported`,
  `capabilities`;
- `./target/release/sandyc --llm --context [<файл.sl>] [--token-budget N]` —
  релевантный срез языка/платформы и локальный анализ файла (схема 1, §10.2);
  `--dump-capabilities` — возможности компилятора (схема 1, §10.3);
- `./target/release/sandyc <файл.sl> --llm --verify [--allow-exec]` — отчёт
  верификации схемы 1 (`kind: "verification"`, §10.4); без `--allow-exec`
  нативный ELF не запускается (`status: "denied"`); `verified` — совпадение
  только `exit_status`/`stdout`/`stderr` (`full_equivalence: false`);
- `./target/release/sandyc -h` — актуальный CLI;
- `python3 scripts/status.py --check` — сверка `STATUS.md` с живыми фактами
  (`--write` обновляет генерируемые блоки).

Числа (версия, число тестов, suites, LOC, число проектов) не запоминай и не
хардкодь — бери из блока `facts` в `STATUS.md` или из `--dump-spec`.
Исторические документы (`docs/technical-audit.md`, `bench/vs_c/RESULTS.md`)
не отражают текущее состояние. Утверждения из README/SPEC проверяй на
компиляторе, если есть сомнение.

## 2. Как запускать компилятор

Сборка (Rust 1.100.1 из `rust-toolchain.toml`, внешних crates нет; нужны
`nasm` и `ld`):

```bash
cargo build --release
```

Собирает `target/release/sandyc`, а также инструменты `slref`, `slgen`,
`sldiff`. Основные команды:

```bash
./target/release/sandyc prog.sl                    # собрать ELF -> prog (имя файла без .sl)
./target/release/sandyc prog.sl -o out             # другой путь ELF
./target/release/sandyc prog.sl -S                 # только .asm рядом с исходником (.o/ELF не создаются)
./target/release/sandyc prog.sl --check            # только лексер/парсер/sema, без артефактов и оптимизаций
./target/release/sandyc prog.sl --llm --check      # то же, JSON-отчёт схемы 3
./target/release/sandyc prog.sl --llm              # полная сборка, JSON-отчёт с artifact
./target/release/sandyc prog.sl --diagnostics=json # то же без флага --llm
./target/release/sandyc prog.sl --llm --verify     # верификация: только модель (натив не запускается)
./target/release/sandyc prog.sl --llm --verify --allow-exec   # + сборка и запуск ELF под лимитами
./target/release/sandyc prog.sl --llm --opt-report # отчёт об оптимизациях, схема 1 (§10.5), без артефактов
./target/release/sandyc --dump-spec                # машинный манифест, схема 3
./target/release/sandyc --llm --context            # глобальный контекст LLM, схема 1 (бюджет 4000)
./target/release/sandyc --llm --context prog.sl --token-budget 8000   # + локальный анализ файла
./target/release/sandyc --dump-capabilities        # машинный ответ возможностей, схема 1
./target/release/sandyc -h                         # справка (stdout, код 0 в любом режиме)
```

- Пайплайн (единственный, E58-07): `.sl` → лексер → парсер → sema →
  типизированное IR (`ir::build`+`ir::verify`) → `ir::inline` → `ir::loops`
  → lowering (`src/backend/x86_64/lower.rs`, `ir::opt::optimize`) → `.asm` →
  `nasm -f elf64` → `ld` → статический ELF без libc. Генерация `.asm` — backend
  `x86_64` (`src/backend/x86_64/`, трейт `sandyc::backend::Backend`,
  `active().emit_ir`), вызов `nasm`/`ld` — платформа
  `src/platform/linux_x86_64.rs`; `src/codegen.rs` — только совместимый
  реэкспорт (новый код ходит через `backend`). Старый AST-кодоген,
  AST-оптимизации и флаг `--ir` удалены в E58-07 (флаг — неизвестная опция,
  код 2).
- Флаги отладки/замеров: `--bounds-check` (проверка границ всех обращений к
  памяти: нарушение → `PANIC` в stderr и код 101; замедляет, отключает
  автовекторизацию и `cmov`), `--no-inline`, `--no-vec`, `--vec-reduce`
  (меняет порядок округления float), `--opt-disable id1,id2` (только для
  сборки ELF/`-S`; отключает перечисленные IR-проходы по стабильным ID из
  `SPEC.md` §10; несовместим с `--check`, `--verify`, `--opt-report`,
  `--explain`, `--context`, `--dump-spec`, `--dump-capabilities`), `-v`
  (только text-режим).
- Коды возврата компилятора: 0 — успех (для `--verify` — только
  `status: "verified"`), 1 — ошибка исходника/IO/кодогена/инструмента (для
  `--verify` — любой статус кроме `verified`), 2 — ошибка CLI. `-h` —
  исключение: всегда stdout и код 0,
  JSON при этом не печатается. Код возврата собранной программы — значение
  `(sys.exit N)` (младшие 8 бит); при `--bounds-check` PANIC даёт 101.
- Входной `.sl` читается с жёстким лимитом **2 МиБ** (всегда, для `sandyc` и
  `slref`): больше — `E_IO` с `details.reason: "too_large"` и
  `details.limit: "2097152"`.
- Конфликты флагов (`E_CLI_CONFLICT`, код 2): `--check` несовместим с `-S` и
  `-o`; `--dump-spec` — с `.sl`, `-o`, `-S`, `--check`, `--context`,
  `--dump-capabilities` и флагами оптимизаций; `--context` — с `--dump-spec`,
  `--dump-capabilities`, `-o`, `-S`, `--check`, `--bounds-check` и флагами
  оптимизаций (`-v` подавляется); `--dump-capabilities` — с файлом,
  `--dump-spec`, `--context`, `-o`, `-S`, `--check`, `--bounds-check` и
  флагами оптимизаций; `--verify` — с `-o`, `-S`, `--check`, `--dump-spec`,
  `--context`, `--dump-capabilities`, `--token-budget`, `-v`, `--bounds-check`,
  `--no-inline`, `--no-vec`, `--vec-reduce`, `--strip`; без JSON-режима
  (`--llm`/`--diagnostics=json`) `--verify` — `E_CLI_USAGE` с
  `reason: "verify_requires_json_mode"`; `--allow-exec`, лимиты и
  `--repro-dir` без `--verify` — `E_CLI_USAGE` с `reason: "requires_verify"`;
  `--llm` — с `--diagnostics=text`. `--token-budget N`
  (целое `256..=200000`) допустим только с `--context`, иначе `E_CLI_USAGE`.
  Комбинации `--llm --dump-spec`, `--llm --context` и
  `--llm --dump-capabilities` разрешены и печатают тот же вывод.
- `-S` игнорирует `-o` и кладёт `.asm` рядом с исходником. Артефакты
  (`.asm`, `.o`, ELF, `bench/vs_c/results.json`, `REPORT.md`) gitignored — не
  коммить их.
- Запуск собранного: `./prog` напрямую (Linux x86-64). Тесты локально — с
  `env -u DISPLAY cargo test` (на машине может не быть X-сервера).

## 3. Как проверять программы

- Рецепты по темам (корректные/некорректные примеры, конверсии, память, SIMD,
  syscall'ы) — `docs/ai/generation-guide.md`, коды — `docs/ai/diagnostics.md`,
  верификация — `docs/ai/verification.md`, оптимизации —
  `docs/ai/optimization.md`, MCP — `docs/ai/agent-integration.md`.
- Машинный цикл проверки для агента: `--dump-capabilities` / `--dump-spec` →
  `--llm --context [<файл.sl>]` → сгенерировать `.sl` → `--llm --check` →
  исправить по `diagnostics` → `--llm` (сборка) → запустить ELF и сверить
  stdout и код возврата → `--llm --verify` (см. ниже). `--context` без файла
  даёт глобальный срез по бюджету токенов (`--token-budget`, по умолчанию
  4000), новый файл `.sl` и артефакты не создаются.
- Отчёт об оптимизациях и цикл замера (этап 57): `sandyc prog.sl --llm
  --opt-report` — схема 1 `kind: "optimization_report"` (§10.5): заметки
  `vectorize` с `reason`/`category`/`strategy` (`avx_256`/`masked`/
  `reduction`/`scalar`), `span`/`loop_span`, `target`, `summary`,
  `estimated_speedup: null`; артефактов нет. Альтернативу проверять и мерить
  `scripts/opt-loop.sh <candidate.sl> [<baseline.sl>] [флаги] [-- argv...]`
  (схема 2, этап 63; все флаги строго до `--`): компиляция ELF → парный гейт
  `slcmp` (при заданном baseline; `full_equivalence: false`,
  `equivalence_basis: "tested_inputs"`, `--inputs`/`--seed`/`--cases`) →
  опциональный `--compiler-sldiff` (по умолчанию выключен; случайный `sldiff`
  в цикле не запускается) → замер `instructions` (`perf stat`; наблюдения и
  `median_wall_ns` — из прямых запусков ELF) или `wall_ns` с шумовым контролем
  (`--min-wall-ms`, `--max-spread`, `--noise-factor` → `measured_noisy`, не
  `accepted`). Коды 0 `accepted`/`measured`, 1 `rejected`/`measured_noisy`,
  2 ошибка использования, 3 `gate_failed`; детали и границы —
  `docs/optimization-loop.md`, `SPEC.md` §13.8. Принимать
  правку только при `status: "accepted"`.
  Внешний цикл отбора — `scripts/opt-driver.sh` (`docs/optimization-loop.md`
  §5): источники `--candidates`/`--candidate-dir`/`--generator`, бюджеты
  `--max-iters`/`--time-budget-s`/`--per-attempt-timeout-s`, sha256-дедупликация,
  единый набор входов судьи на все попытки, победитель `best.sl` только из
  подлинно принятых (`accepted` с `gates.pair.ok: true` и `full_equivalence:
  false` — иначе `gate_contract_violation`); артефакты `<run_dir>`:
  `report.json`, `journal.jsonl`, `attempts/`, коды 0/2/130.
- Верификация: `sandyc prog.sl --llm --verify` (модель, без запуска натива) или
  `--llm --verify --allow-exec` (только если политика исполнения это
  разрешает) — отчёт схемы 1 (`schema_version: 1`, `kind: "verification"`,
  §10.4): `status` ∈ `verified|mismatch|unsupported|nondeterministic|denied|
  timeout|limit|error`, `reason`, `coverage` (уровни L1–L5, операции,
  `nondeterministic`/`external_effects`/`unsupported` с позициями), `model`/
  `native` (`status`, `outcome`, `exit_code`, `signal`), `comparison`
  (`full_equivalence: false`, `scope: ["exit_status","stdout","stderr"]`,
  `observables`, `differences` с `offset`/`line`/`column`/preview),
  `diagnostics` (схема 3), `repro`. Код 0 — только `verified`. Политика по
  умолчанию запретительная (`policy.default: "deny"`): без `--allow-exec` ELF
  не компилируется и не запускается; `--allow-exec` — ограниченная среда
  (rlimit, таймаут, приватный cwd, `env_clear`), а не песочница ОС. Лимиты
  по умолчанию: вход 2 МиБ, компиляция 10 с / 512 МиБ, ELF 5 с / 256 МиБ /
  1 МиБ вывода, модель 5 млн шагов / 1 МиБ вывода; меняются флагами
  `--compile-timeout-ms`, `--compile-memory-bytes`, `--timeout-ms`,
  `--memory-bytes`, `--max-steps`, `--max-output-bytes`; `--repro-dir DIR`
  сохраняет `<stem>.sl`/`<stem>.report.txt` при `mismatch`/`timeout`/`limit`.
  **Не заявлять эквивалентность вне наблюдаемого:** память и побочные эффекты
  не сравниваются (`memory_effects: not_compared`), `full_equivalence: false`;
  `verified` — совпадение только `exit_status`/`stdout`/`stderr`; успешная
  сборка не означает корректность программы.
- Эквивалентность семантике — эталонный интерпретатор `slref` (уровни L1–L5):
  `cargo run -q --bin slref -- prog.sl [--max-steps N] [-- арг…]`. Его коды:
  0–255 — код из `sys.exit`; 2 — ошибка фронтенда; 3 — trap `SIGFPE` (деление
  на 0, `i64::MIN / -1`); 4 — превышен лимит шагов (по умолчанию 50 000 000);
  5 — `unsupported`/`undefined` (вне модели: `time.*`, `cpu.*`, `thread.spawn`,
  `sys.futex_*`, `avx.rsqrt_ps`, файловые/сетевые syscall'ы; неопределённые
  исходы — `i64.ctz 0`, завершение `_start` без `sys.exit` и т. п.).
- Дифференциальный стенд: `sldiff --level 1..6 --count N --seed S` — генерирует
  программы, собирает вариантами (`default`, `--no-vec`, `--no-inline`,
  `--vec-reduce`, `no-vec-reduce`, `--bounds-check`), запускает нативный ELF и
  модель, сравнивает исход/сигнал, stdout побитово, пустой stderr; для L6 — и
  векторизуемые циклы (маски с хвостами, редукции, алиасы). Коды: 0 — чисто,
  1 — расхождения, 2 — ошибка CLI; репро складываются в `--repro-dir` (по
  умолчанию `docs/repro/stage39/` для L1–L5 и `docs/repro/stage43/` для L6).
  Обязательный минимум CI: `sldiff --level L --count 4 --seed 9000` для L1–L6.
  Расширенный прогон: `scripts/diff-fuzz.sh [level] [count] [seed0]`.
  Пользовательские варианты для pass-differential: `--extra-variant
  'NAME=ARG [ARG ...]'` (повторяемый, имена допустимы в `--variants`; ошибки
  формата/имени — stderr и код 2).
- Проверка ассемблера и ELF: `-S` и просмотр `.asm`; `python3 scripts/check-elf.py
  <бинарники>` (статический EXEC и 0 запрещённых для Sandy Bridge инструкций);
  `scripts/check-determinism.sh` (побайтовое совпадение `.asm` и ELF двух
  прогонов, `fastgrep` и `mlp_engine` в `default` и `--bounds-check`).
- `--bounds-check` — диагностический режим: выход за границу даёт `PANIC` и
  код 101. Успешная компиляция не означает корректность программы: проверяй
  запуск, вывод, код возврата и (для perf/vect-изменений) `sldiff` L6.
- Бенчмарки: `python3 bench/vs_c/run_all.py` (сборка вариантов, `perf stat`,
  отчёт `bench/vs_c/REPORT.md`), затем `python3 bench/vs_c/check.py` (гейт по
  `baseline.json`: инструкции/такты в допуске, вывод всех вариантов совпадает).
  Расширенный набор — `python3 bench/vs_c/run_all.py --suite extended`
  (`x1–x9` × 5 вариантов, отдельные `extended_results.json`/`extended_REPORT.md`,
  дополнительные `branch-misses`/`cache-misses`/`page-faults`); гейт —
  `check.py --suite extended --baseline PATH` только по явному существующему
  пути. Коды 0/1/2; шумный cycles/x9 wall после retry с ratio выше порога даёт
  `INCONCLUSIVE`/2, baseline со spread >10% отклоняется. Extended в обязательный
  CI не входит; core `b1–b7` и `baseline.json` не изменять.
  Замеры — с привязкой к ядру (`taskset -c 0`, многопоточные — `taskset -c 0-3`)
  на свободной машине, метрика — минимум из 5–7 прогонов; сравнивать с
  `gcc -O2`/`gcc -O3 -march=sandybridge`.

## 4. Какие конструкции языка разрешены

- **Платформа Sandy Bridge.** Разрешено: базовый x86-64, SSE–SSE4.2, AVX 1.0,
  AES-NI, PCLMULQDQ, POPCNT. ЗАПРЕЩЕНО (SIGILL): AVX2, FMA, BMI1/BMI2 (в т. ч.
  `tzcnt`, `lzcnt`, `pdep`, `pext`, `shlx`, `shrx`), AVX-512, VAES. 256-битные
  YMM — только для float/double (`vec8f`, `vec4d`); целочисленных 256-битных
  векторов в языке нет. Попытка запрещённой операции — `E_SEMA_UNSUPPORTED_
  INSTRUCTION` (`details.feature` = `avx2`/`fma`/`bmi`/`avx512`); готовый ELF
  проверяется `scripts/check-elf.py`. Факты цели — только в
  `src/target/sandybridge.rs` (`TargetDescription`); кодоген —
  `src/backend/x86_64/` (трейт `sandyc::backend::Backend`, `active().emit`),
  тулчейн — `src/platform/linux_x86_64.rs` (`SANDY_NASM`/`SANDY_LD`); стражи
  `tests/e2e_stage55.rs`/`e2e_stage56.rs` не пускают литералы цели и
  x86-регистры в код вне `target/`/`backend/`/`platform/`.
- **Типы** (`--dump-spec` → `types`): `i64`, `u64`, `f32`, `f64`, `ptr`,
  `vec4i` (4×i32), `vec4f`, `vec8f`, `vec4d`, `void` (только возврат), `!` —
  внутренний «never». Неявных приведений нет: `i64` и `u64` разные, `f32` и
  `f64` разные; литерал `Int >= 0` допустим там, где ожидается `u64` или `ptr`.
  Вещественный литерал без суффикса — `f64`, с суффиксом `f32` (`0.5f32`,
  `-0.25f32`, `1e-3f32`) — `f32` (точные биты). Строковый литерал — `ptr` (UTF-8 в
  `.rodata`), длина — `(str.len "...")`.
- **Формы:** программа — `fn` и (необязательно) top-level `(const ИМЯ
  int-литерал)` и `(import "относительный путь")`; обязательна точка входа
  `(fn _start () void ...)` без параметров; тело — `let`, `set`, `ret`, `if`/`else`, `while`,
  `(call имя ...)` и вызовы встроенных операций из §6
  (176 сигнатур; канонический список и сигнатуры — `sandyc --dump-spec`).
  Всё остальное в позиции оператора — только имя builtin-операции.
- **Ловушка `(if c a b)`:** `then` — все формы после условия до `(else ...)`;
  запись `(if c a b)` не if-else, `b` попадёт в `then` (многострочный `then`
  без `else`) и выполнится при истинном условии. Альтернатива — только
  `(if c a (else b))`, пустая ветка — `(if c (else ...))` (`SPEC.md` §4).
- **Потоки и `alloc_aligned`:** статический буфер один на программу, а не на
  поток; все воркеры с тем же `alloc_aligned` делят один адрес. Используй
  общий `base` + `ws = base + tid * stride` (`stride ≥ 64` Б), передавай
  `tid` аргументом/дескриптором, стек ≥ 64 КБ на поток (общий массив
  `alloc_aligned` + `stack_top`); futex-барьер — `wait_ne`/`wake_all` из
  `lib/std.sl` (`SPEC.md` §7, §14).
- **Ограничения, проверяемые sema:** имена функций уникальны; имя локальной
  переменной уникально в видимой области — повтор в блоке и затенение
  (включая параметры) запрещены, одинаковые имена в непересекающихся ветках
  `if`/соседних блоках допустимы; константы `const` делят глобальное
  пространство имён с функциями, параметрами и локальными переменными
  (коллизия — `E_SEMA_DUPLICATE_NAME`; значение — только литерал, подстановка
  до sema); `import` — общий модуль без пространств имён (`src/frontend.rs`):
  относительный путь от каталога файла, абсолютный/NUL/цикл/отсутствие —
  `E_IO` (`details.operation = "import"`), повторный импорт одного
  канонического пути — однократно, диагностики импорта несут
  `details.origin_file`; условия `if`/`while` строго `i64`; `let` только с
  инициализатором; недостижимый код после `ret`/`sys.exit` запрещён; функция с
  типом возврата ≠ `void` обязана заканчиваться `ret` или расходящейся
  конструкцией; `inline fn` — не `_start`, не рекурсивна, ровно один `ret`
  последним, вызов недопустим в условии `while`, префиксы `__inl_`/`__vec_`
  зарезервированы; не более 6 целых и не более 8 векторно-float параметров на
  функцию (ABI); глубина вложенности форм/выражений ≤ 256
  (`E_PARSE_INVALID_FORM` с `details.depth`/`max_depth`). Язык без замыканий,
  структур, generics, массивов и GC.
- **Автовекторизация** (`SPEC.md` §8.1): только element-wise / masked /
  reduction циклы над `f64`/`f32`, только верхнеуровневый `while`. Не
  векторизуются: целочисленные поэлементные циклы
  (`not_implemented_integer_elementwise`), `f64.to_i64`/`f32.to_i64`
  (`not_implemented_float_to_int`), вложенные циклы, недоказуемая
  независимость (`possible_alias`), условные load/store, запись во внешний
  аккумулятор без `--vec-reduce` (`external_accumulator`/
  `float_reassociation_disabled`). `--no-vec` и `--bounds-check` отключают
  автовекторизацию; `--check` оптимизации не запускает.
- **Детерминизм:** обходы AST/IR и генерация ассемблера — только через
  `BTreeMap`/`BTreeSet`, не `HashMap`/`HashSet`; внешние крейты не добавлять.
- **Запрещено к правкам «мимо»:** не менять семантику языка, ABI, JSON-схемы и
  кодоген без явного требования этапа; не ослаблять тесты; не добавлять
  фичи «для полноты документации».

## 5. Как интерпретировать ошибки

- Для агента — только машинный режим: `--llm` или `--diagnostics=json`. Он
  печатает в stdout ровно один JSON-объект схемы 3 (`schema_version: 3`),
  stderr пуст; ошибки CLI тоже приходят JSON-объектом (`file: ""`, код 2).
  Поля верхнего уровня в фиксированном порядке: `schema_version`, `status`
  (`ok`/`error`), `file`, `artifact` (путь к `.asm`/ELF или `null`),
  `diagnostics`, `optimizations`.
- Каждая диагностика: `code` (стабильный `E_*`), `kind` (18 семантических
  типов), `severity` (`error`), `stage` (`cli`, `io`, `lex`, `parse`, `sema`,
  `codegen`, `assemble`, `link`), `message`, `span` (`{line, column}` 1-based
  или `null`), `details` (строковые значения, ключи отсортированы; в v3
  непустые у всех 22 кодов), `recommendation` (детерминированная подсказка
  из `code`+`details`), `suggestions` (1–3 структурированных предложения:
  `kind`/`description`/`safe`/`certainty`/`example`, 21 вид, только
  рекомендательные — исходник не меняется, `--fix` нет).
  **Текст `message` не парсить** — используй `code`, `kind`, `details`,
  `recommendation`, `suggestions`; полный каталог кодов, `kind`, `details`,
  отображение `code → kind`/`suggestions` и все возможные стадии `stages` —
  `SPEC.md` §9.1–§9.2 и `--dump-spec` → `diagnostic_catalog` (22 кода).
  Машинные правила языка/лимиты/память — разделы
  `grammar`/`semantics`/`memory`/`limits` манифеста схемы 3.
- Полезные ключи `details`: `did_you_mean` (единственный ближайший кандидат
  по Левенштейну ≤ 2 — для неизвестных типов/имён/операций), `reason`
  (причина в `E_SEMA_INVALID_INLINE`/`E_SEMA_INVALID_DECLARATION`/
  `E_TOOL_FAILED`), `after_line`/`after_column` (недостижимый код),
  `first_line`/`first_column` (дубликат имени), `expected`/`found_kind`/
  `found` (синтаксис), `flag`/`conflicts_with` (CLI-конфликт),
  `option`/`argument`/`value` (CLI), `operation`/`path`/`limit` (IO; `reason`
  ∈ `too_large`/`invalid_utf8`/`not_found`/`permission_denied`/`io_error`),
  `env` (TOOL).
  `suggestions[].safe=true` означает лишь допустимость правки без изменения
  семантики (в v3 — только снятие `inline`), а не автоматическое применение.
- Типовые группы: `E_CLI_USAGE`/`E_CLI_CONFLICT` (код возврата 2, проверь
  флаги), `E_IO` (файл/права), `E_LEX_*` (лексика), `E_PARSE_*` (синтаксис,
  `E_PARSE_UNKNOWN_TYPE`), `E_SEMA_*` (`unknown_name` — имя не объявлено или
  namespace не тот; `duplicate_name` — повтор/затенение; `type_mismatch` —
  смотри `expected`/`actual`/`operation`/`argument`/`function`/`parameter`/
  `context`, неявных приведений нет, конвертируй явной операцией §6.3;
  `arity_mismatch`; `unknown_operation` — сверь имя и сигнатуру с
  `--dump-spec`; `unsupported_instruction` — операция требует запрещённой для
  Sandy Bridge ISA, нужен другой алгоритм; `invalid_control_flow`,
  `invalid_inline`, `invalid_declaration`, `invalid_argument`),
  `E_TOOL_NOT_FOUND`/`E_TOOL_FAILED` (проверь `nasm`/`ld` и их stderr в
  `message`; `stage` будет `assemble`/`link`).
- `optimizations` — не ошибки, а объяснение судьбы автовекторизации цикла:
  `status` (`applied`/`rejected`), `reason` (12 стабильных кодов, §9.3),
  `category` (`applied`, `unsafe`, `unsupported`, `not_implemented`), позиции
  `span` (виновный узел) и `loop_span` (сам `while`). В `--check`, `--no-vec`,
  `--bounds-check` массив пуст.
- Ошибки времени исполнения: код 101 и `PANIC` в stderr — нарушение границ под
  `--bounds-check`; `SIGFPE` — деление на 0 или `i64::MIN / -1`; другие
  сигналы (SIGILL/SIGSEGV) — признак порчи памяти/NA. У `slref` свои коды
  2/3/4/5 (см. §3). Результат сборки «ok» не означает, что программа верна.

## 6. Какие тесты обязательны перед коммитом

Минимальный набор для любого изменения:

```bash
cargo fmt --check
cargo build --release
env -u DISPLAY cargo test            # все тесты (число — в STATUS.md, блок facts)
python3 scripts/status.py --check    # STATUS.md совпадает с фактами сборки
env -u DISPLAY ./scripts/ci.sh       # полный обязательный гейт -> "CI OK"
./scripts/check-sandybridge.sh       # на целевом CPU: флаги Sandy Bridge + ci.sh
```

`scripts/ci.sh` — обязательные шаги (точный список и ограничения — `docs/ci.md`):
версии инструментов; `cargo fmt --check`; `cargo build --release`; `cargo test`;
`scripts/status.py --check`; сборка всех `projects/*/*.sl` и `examples/*.sl`
(22 исходника × 2 режима = 44 бинарника: default и `--bounds-check`); `scripts/check-elf.py` (44 файла,
0 нарушений); `scripts/check-determinism.sh`; `sldiff` L1–L6 `--count 4 --seed
9000`; смоуки `--llm --verify --allow-exec`, `--llm --opt-report`,
`--llm --explain`, MCP-сервера (`mcp/sandy-mcp`), AI-документации и примеров
(`scripts/ai-docs.py --check` + сборка/запуск `docs/ai/examples`).
Печатаемый итог — `=== CI OK ===`.
То же выполняет GitHub Actions (`.github/workflows/ci.yml`, `ubuntu-24.04`).

Дополнительно — в зависимости от изменения:

- **Версия компилятора** живёт в 4 местах и меняется синхронно: `Cargo.toml`,
  `Cargo.lock` (пакет `sandyc`), `USAGE_TEXT` (`src/main.rs`, строка справки),
  заголовок `README.md`; `spec_version` и `report_schema_version` в
  `--dump-spec` — отдельные величины. В `SPEC.md` версии нет намеренно. После
  изменения версии/числа тестов — `python3 scripts/status.py --write`.
- **Кодоген, оптимизации, ABI** — доказать неизменность или измерить эффект:
  сравнить `.asm` до/после в отдельном `git worktree` (`git worktree add -q
  /tmp/base <ref>`, `cargo build --release` там) для 27 исходников
  (`examples/*.sl`, `projects/*/*.sl`, `bench/vs_c/b*.sl`); при изменении
  скорости — `python3 bench/vs_c/run_all.py` и `check.py` (7/7 в допуске).
- **Новый функционал/баг** — новые тесты в `tests/` (unit, интеграционные,
  CLI, JSON-схема, malformed input, regression, differential/детерминизм);
  существующие тесты не удалять и не ослаблять. Количество тестов меняется —
  синхронизируй `STATUS.md` через `--write` и счётчики в `README.md` (если
  правишь README).
- **Документация** — обновить `docs/results.md` (сухие числа и статус) и при
  необходимости `STATUS.md` (рукописные разделы), `docs/ci.md`, `README.md`;
  проверить локальные md-ссылки.

Перед коммитом: `git status --short` — только намеренные файлы;
`git ls-files | grep -Ei '\.(ppm|mp4|o|asm)$'` — пусто; `.asm/.o/ELF/
results.json` не коммитить. Сообщение — через `git commit -F msg.txt`. После
`git push` проверить GitHub Actions (`gh run list -L 2`, `gh run view <id>
--json status,conclusion,jobs`). Закрытие этапа и план следующего этапа —
отдельными коммитами.

## Экономия токенов и рабочая гигиена

- Длинный вывод `gcc -S`, `objdump`, `perf stat`, `cargo test` перенаправляй
  в `/tmp/` (например, `/tmp/asm_out.s`), читай нужные фрагменты через
  `grep -n -C 5`; не вываливай дампы в чат.
- `docs/results.md`, `SPEC.md`, `README.md` читай адресно (хвост/оглавление/
  grep), не целиком.
- После завершения этапа обнови `docs/results.md` (только сухие цифры:
  такты, сравнение с `gcc`, статус тестов) и напомни пользователю выполнить
  `/new` для сброса контекста.
- Бенчмарки: привязка к ядрам (`taskset -c 0`, многопоточные — `taskset -c 0-3`),
  минимум из 5–7 прогонов, сравнение с `gcc -O2`/`-O3 -march=sandybridge`.
