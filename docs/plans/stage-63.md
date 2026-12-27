# Этап 63. Надёжный контур сравнения и отбора кандидатов для LLM (`opt-loop`)

Статус: **завершён 28.12.2026** (E63-01…E63-04 выполнены и закоммичены локально в master; пуш и GitHub Actions — после явного согласия пользователя).
Основание: утверждённая дорожная карта
[`ROADMAP-NEXT.md`](ROADMAP-NEXT.md) (§4, этап 63) и технический аудит
[`../SANDYLANG_TECHNICAL_REVIEW.md`](../SANDYLANG_TECHNICAL_REVIEW.md)
(задача T-02, матрица R-12/R-13, разбор B.5).
Этап 62 завершён и запушен в `origin/master` (`a6b12de`, GitHub Actions success).
Этап 60 (ARM64) по-прежнему заморожен.

## Цель

Убрать три доказательные дыры измерительного контура `scripts/opt-loop.sh`
(`scripts/opt_loop.py`), найденные аудитом:

1. Обязательный `sldiff` в контуре проверяет компилятор на случайных программах
   `slgen`, а не семантику пары `baseline`/`candidate`, и тратит время цикла впустую.
2. Совпадение кандидата с baseline проверяется на одном наборе аргументов/входа:
   «хитрый» кандидат, совпадающий на штатном входе, но неверный на других входах,
   может быть принят.
3. Замер — `time.monotonic_ns()` вокруг `subprocess.run`: для коротких программ
   он доминируется `fork/exec` и шумом планировщика, поэтому порог 2 % принимает
   шум за ускорение.

Дополнительно: дать в репозитории эталонный внешний драйвер итераций цикла с
бюджетами, дедупликацией по хэшу исходника, журналом всех попыток и выбором
победителя только среди прошедших гейты (T-10).

## Исходное состояние (проверено 27.12.2026, `HEAD a6b12de`)

* `master` равен `origin/master` (`a6b12de`), дерево чистое кроме неотслеживаемого
  пользовательского `GG.md`. GitHub Actions на `a6b12de` — `success` (run
  `52103645915`).
* `STATUS.md` facts: `tests: 700 (integration: 560, unit: 140)`, `test_files: 69`
  (строк `test result:` в `cargo test` — 75), `src_files: 53`, `src_loc: 40357`,
  `spec_version: 5`, `report_schema_version: 3`, `--dump-spec` — 38 792 Б,
  sha256 `c4dda67d627bcd29704aeb5cd3f4b4a524e9d1bbcaf386fc3cf591f7ea2e81ec`.
* `scripts/opt_loop.py` (~350 строк): шаги `verify` (`--llm --verify --allow-exec`
  одного прогона кандидата) → `sldiff` (по умолчанию L1–L6, `--sldiff-count 4`,
  `--sldiff-seed 9000`) → сборка ELF → замер wall-clock `subprocess.run` (`--runs 7`,
  `taskset -c 2`) → сравнение вывода на одном `prog_args` и порог `0.02`. Схема
  JSON `schema_version: 1`, `kind: "optimization_loop"`; коды выхода:
  `0` accepted/measured, `1` rejected, `2` ошибка использования/IO, `3` gate_failed.
  Обёртка `scripts/opt-loop.sh` делает `exec python3 opt_loop.py`.
* `src/verify.rs`: `run_elf_limited(exe, workdir, &RunLimits { timeout_ms,
  memory_bytes, max_output_bytes }) -> Result<RunOutcome, String>` запускает ELF
  с `env_clear`, приватным `cwd`, `RLIMIT_AS`/`CORE`/`CPU`/`FSIZE` (`apply_rlimits`),
  таймаутом и лимитом вывода (`wait_with_limits`, `read_capped`), но жёстко ставит
  `Stdio::null()` для stdin и `argv[0] = "prog"` без аргументов (`arg0`).
  `RunOutcome { verdict: Verdict, stdout: Vec<u8>, stderr: Vec<u8> }`, `Verdict`
  имеет `describe()`/`label()`.
* В `src/verify.rs` уже есть публичные: `collect_coverage(&Program) -> Coverage`
  (поля `nondeterministic: Vec<Site>`, `external_effects: Vec<Site>`),
  константы `NONDETERMINISTIC_OPS` (`time.now_ns`, `sys.clock_gettime`,
  `thread.spawn`, `sys.futex_wait`, `sys.futex_wake`) и `EXTERNAL_EFFECT_OPS`
  (`sys.open`/`sys.read`/`sys.write`/`sys.mmap`/…), `run_model_limited(prog,
  max_steps, max_output_bytes, args: &[String])` (модель принимает `argv[1..]`,
  `argv[0]` в модели `"prog"`) и `compare_observables` (`Comparison { equal, … }`).
  Дефолты лимитов — в `src/spec.rs`: `VERIFY_TIMEOUT_MS_DEFAULT = 5000`,
  `VERIFY_MEMORY_BYTES_DEFAULT = 268_435_456`, `VERIFY_MAX_OUTPUT_BYTES_DEFAULT =
  1_048_576`, `VERIFY_COMPILE_TIMEOUT_MS_DEFAULT = 10_000`.
* `run_bench.py` в `bench/vs_c` уже реализует `perf stat` по одному событию за
  запуск (`instructions` отдельно от `cycles`, чтобы не мультиплексировать
  счётчики) с закреплением `taskset`. Парсинг счётчика — по образцу `perf_count`
  в `bench/vs_c/run_bench.py`. На десктопе разработчика `perf` работает; в CI
  GitHub Actions `perf` может быть недоступен — код и тесты обязаны обрабатывать
  это явно и без падений.
* Язык имеет `sys.argc`, `sys.argv` (C-строки `ptr`, `argv[0]` — `"prog"`,
  `argv[1..]` — аргументы; модель и натив согласованы), `str.len`, `sys.read`/
  `sys.write` для fd 0/1. В тестах Rust JSON отчётов разбирается локальным
  минипарсером (пример — `tests/e2e_stage57.rs`); внешних crate в проекте нет
  (`Cargo.toml` `[dependencies]` пуст).
* Существующие тесты `tests/e2e_stage57.rs` проверяют старую схему 1 контура:
  `measured` без baseline, `rejected` одинаковых программ с порогом 1.0,
  `accepted` `exit42` против цикла `SLOW_BASELINE` (4 млн итераций, exit 42),
  `gate_failed` `verify_failed` на `time.now_ns` и коды 2 на ошибках CLI,
  плюс `stage_closed_in_docs`. Обновление их на схему 2 должно сохранять и
  усиливать смысловые проверки, а не удалять их.

## Инварианты (не нарушать)

1. Никаких внешних crate и внешних Python-пакетов; никакого LLM API внутри
   компилятора, `slcmp`, `opt_loop.py` или драйвера. Скрипты не генерируют код
   сами (кроме передачи явно заданного пользователем/генератором списка кандидатов).
2. `sandyc` кодоген и IR-проходы в этапе 63 **не меняются**. `--dump-spec` обязан
   остаться прежним (`spec_version` 5, 38 792 Б, sha256 `c4dda67d…`); golden `.asm`
   (`02`/`03` и сводный 29) не меняются. Изменения в `src/` — только общий модуль
   песочницы `src/verify.rs` (совместимая обёртка) и новый инструмент
   `src/bin/slcmp.rs` (при необходимости точечный экспорт нужных внутренних
   помощников из `src/verify.rs` без изменения поведения существующих функций).
3. Любой запуск ELF кандидата/baseline идёт через `run_elf_io_limited` на базе
   общей среды `verify`: `env_clear`, приватный рабочий каталог случая, `arg0("prog")`,
   `RLIMIT_AS`/`CORE`/`CPU`/`FSIZE`, таймаут с принудительным завершением и сбором
   дочернего процесса, лимит байт вывода. Зацикливание кандидата не подвешивает судью
   и не оставляет живых дочерних ELF после завершения судьи. Честная формулировка
   везде: это ограниченная среда, **не ОС-песочница** (сетевые и файловые syscall
   вне `cwd` не запрещены seccomp/namespaces).
4. Эквивалентность **никогда** не называется полной/формальной: в JSON отчётах всегда
   `full_equivalence: false` и `equivalence_basis: "tested_inputs"`. Совпадение на
   N входах — тестовая уверенность на явном списке входов.
5. Программы с `NONDETERMINISTIC_OPS` (статически `coverage.nondeterministic` или
   фактическое различие двух повторных прогонов baseline на одном входе) не получают
   вердикта «совпадает»: честный `status: "nondeterministic"` и отказ автоприёмки.
   Программы с `EXTERNAL_EFFECT_OPS` допустимы для сравнения нативных ELF в
   изолированных копиях рабочего каталога с декларированными входными файлами;
   их присутствие фиксируется в `coverage`/`limitations` отчёта.
6. Автоматический статус `accepted` выдаётся только при прохождении всех гейтов и
   устойчивом превышении порога выше оценки шума. Шумный/слишком короткий замер в
   режиме wall-clock — `status: "measured_noisy"` (не `accepted`).
7. Если расширение `src/verify.rs` меняет существующую функцию `run_elf_limited` —
   только через делегирование в новую общую функцию с пустыми `argv` и пустым stdin
   так, чтобы прежние пути `sandyc --llm --verify`, `sldiff` и их тесты не изменились.
8. Тесты запускаются с `env -u DISPLAY` (иначе падает X11-тест). `GG.md` не трогать
   и не коммитить. `bench/vs_c/baseline.json` никогда не перезаписывать. Коммиты
   и пуш делает только оркестратор; hermes коммитит/пушит никогда, `AGENTS.md`
   редактирует только оркестратор.

## Объём и порядок работ

Каждый подэтап E63-01, E63-02, E63-03, E63-04 — отдельный бисектируемый коммит,
делегируемый hermes (кроме стратегических решений, `AGENTS.md` и пуша), с
независимой проверкой оркестратора. При добавлении `src/bin/slcmp.rs` и новых
тестов пересчитываются `STATUS.md` (`python3 scripts/status.py --write`), а затем
синхронно `README.md` (4 места счётчиков тестов + таблица модулей: строка нового
`src/bin/slcmp.rs` с точным `wc -l`, обновление LOC затронутых файлов) и
`docs/ci.md` (`**N тест, S suites**` — `S` по числу строк `test result:` фактического
полного `cargo test`). Проверки `status.py --check`, `ai-docs.py --check`, ссылки
`tests/e2e_stage45.rs` и `tests/e2e_stage62.rs` должны оставаться зелёными.

### E63-01. Парный компаратор `slcmp` и запуск ELF с `argv`/`stdin` в `verify`

Статус: **завершён 27.12.2026** (коммит ниже по истории git; 718 тестов / 77 suites, `ci.sh` CI OK). Размер: M.

* **Файлы**: `src/verify.rs` (`run_elf_io_limited` + рефактор общего тела без смены
  поведения `run_elf_limited`, unit-тесты там или через CLI), новый бинарник
  `src/bin/slcmp.rs` (автосборка Cargo из `src/bin/`), новый интеграционный тест
  `tests/e2e_stage63.rs` (с JSON-хелпером по образцу `tests/e2e_stage57.rs`),
  `SPEC.md` (новый §13.7 «Парное сравнение программ `slcmp`», краткая строка/ссылка
  в §13.4 или оглавлении, если там перечислены подразделы/инструменты), `README.md`
  (строка `src/bin/slcmp.rs` в таблице модулей, счётчики тестов, размеры `verify.rs`
  и обновлённых модулей; при наличии перечня инструментов `sldiff` — упоминание
  `slcmp`), `STATUS.md` (`status.py --write` + рукописный пункт возможности при
  желании в E63-04), `docs/ci.md`, `docs/results.md` (раздел E63-01).

* **`src/verify.rs`**: добавить публичную функцию
  `pub fn run_elf_io_limited(exe: &Path, workdir: &Path, argv: &[String],
  stdin_bytes: &[u8], limits: &RunLimits) -> Result<RunOutcome, String>`.
  - Поведение `run_elf_limited(exe, workdir, limits)` сохраняется как вызов общего
    тела с `&[]` и `&[]` (при пустом `stdin_bytes` использовать `Stdio::null()`,
    чтобы вообще не создавать лишний файл в `workdir`).
  - При непустом `stdin_bytes` записать их в `workdir.join("run.stdin")` и передать
    дескриптор этого файла как stdin (не pipe — без риска deadlock на длинном вводе).
  - Порядок argv: `arg0("prog")`, затем `.args(argv)` (`sys.argc` в нативе равен
    `1 + argv.len()`, `sys.argv 0` = `"prog"` — ровно как в модели `run_model_limited`).
  - Строка с NUL внутри `argv` отвергается заранее `Err(...)` до `spawn`.
  - Все остальные механизмы (`apply_rlimits`, `wait_with_limits`, маппинг вердиктов
    `Timeout`/`OutputLimit`/`MemoryLimit`/`Signal`/`Exit`, `read_capped`) общие.

* **CLI `slcmp`** (детерминированный, без новых crate):
  ```
  slcmp --baseline <base.sl> --candidate <cand.sl> [--sandyc <path>]
        [--inputs <N>] [--seed <S>] [--cases <cases.json>]
        [--timeout-ms <ms>] [--memory-bytes <bytes>] [--max-output-bytes <bytes>]
        [--max-steps <N>] [--model] [--bounds-check]
        [--stderr-policy strict|ignore] [--repro-dir <dir>] [--report <path>]
  ```
  - Коды выхода `slcmp`: `0` — `status: "equivalent_on_tested_inputs"`; `1` —
    содержательный отказ гейта (`mismatch`, `nondeterministic`, `unsupported`,
    `model_unsupported`, `compile_error`); `2` — ошибка CLI/IO/формата `--cases`/NUL в аргументах
    (stderr `slcmp: error: …`, без ложного JSON-успеха). При всех кодах 0/1
    JSON-отчёт пишется в stdout (по умолчанию — только JSON в stdout, краткая
    строка статуса допустима только в stderr; чтобы парсер мог читать stdout как
    чистый JSON — **решение: stdout всегда содержит ровно JSON отчёта при кодах
    0 и 1**, а сообщения ошибок CLI (код 2) идут только в stderr; дополнительно
    отчёт пишется в `--report <path>`, если задан).
  - Компиляция: один раз собрать baseline и candidate через `sandyc` в приватный
    временный каталог (`std::env::temp_dir().join("slcmp-<pid>")`, очистка после
    прогона; флаг `--bounds-check` добавляет `--bounds-check` обеим сборкам).
    Неуспешная компиляция — JSON `status: "compile_error"`, `reason:
    "baseline_compile_failed"` или `"candidate_compile_failed"`, код 1.
  - Статическая проверка недетерминизма до запусков: разобрать оба исходника
    (`lexer::tokenize` → `parser::parse` → `sema::check`, как в тестах), вызвать
    `verify::collect_coverage`. Если у любой из программ `coverage.nondeterministic`
    непуст — вернуть `status: "nondeterministic"`, код 1, `checked_cases: 0`,
    список операций в `coverage` (не запускать ELF и не объявлять эквивалентность).
    `EXTERNAL_EFFECT_OPS` не блокируют нативное сравнение, но перечисляются в
    `coverage` и `limitations`.
  - Набор входов (детерминированный):
    * Всегда есть явные пользовательские кейсы из `--cases <file.json>` (если
      задан) и детерминированно сгенерированные кейсы по `--seed`/`--inputs`
      (по умолчанию `--inputs 24` — т.е. помимо кейсов файла или включая случай
      без файла — выбрать и зафиксировать одну простую семантику: итоговый список
      кейсов = сначала все кейсы `--cases` (если задан), затем `--inputs`
      сгенерированных кейсов по `--seed`; `--inputs 0` допустим, если `--cases`
      задан и даёт ≥1 кейс; если оба списка пусты — ошибка CLI код 2. Первый
      сгенерированный кейс (`index 0` среди сгенерированных) — всегда пустые
      `argv: []` и пустой `stdin` — штатный вход по умолчанию).
    * Формат `--cases` JSON (UTF-8): объект `{"cases": [ ... ]}` (или массив
      верхнего уровня `[ ... ]` — допустить оба). Элемент кейса:
      `name` (необязательная строка, по умолчанию `"case-<глобальный_индекс>"`),
      `argv` (необязательный массив строк, по умолчанию `[]`; запрет NUL;
      разумные потолки — например ≤256 аргументов и ≤64 КиБ суммарно),
      `stdin` (строка UTF-8) XOR `stdin_hex` (чётная hex-строка байт; по
      умолчанию пусто; одновременно оба — ошибка кода 2), `files` (объект
      «относительное имя файла» → UTF-8 строка) XOR/совместно `files_hex`
      (имя → hex-строка; имя файла без `/`, `\`, NUL и не `.`/`..`; один и тот же
      ключ в обоих — ошибка; файлы создаются в корне рабочего каталога запуска),
      `timeout_ms` (необязательное положительное целое — переопределяет глобальный
      для этого кейса). Неизвестные поля верхнего уровня кейса допускаются или
      отклоняются — выбрать и задокументировать (проще допускать, проверяя типы
      известных полей строго). Для разбора JSON написать компактный локальный
      парсер JSON внутри `src/bin/slcmp.rs` (строки с `\" \\ \/ \b \f \n \r \t
      \uXXXX`, числа целые для `timeout_ms`, массивы, объекты с детекцией
      дубликатов ключей как ошибки, `true`/`false`/`null`) с unit-тестами.
    * Генератор кейсов по `--seed` (без внешних crate — локальный детерминированный
      PRNG, например SplitMix64, описать в коде, чтобы последовательность не
      менялась от версии библиотеки): первый кейс — пустой `argv` и пустой `stdin`;
      остальные — `argv` длины 0..=4 из детерминированного пула строк (граничные
      целые `0`, `1`, `-1`, `2`, `3`, `5`, `10`, `16`, `32`, `100`, `127`, `256`,
      `1000`, `65535`, `2147483647`, `-2147483648`, и случайные значения PRNG в
      диапазоне примерно `-10000..=10000` в десятичной записи, плюс редкая доля
      простых нечисловых строк вроде `"a"`, `"test"` — суммарно пул фиксирован в
      коде/описании) и `stdin` в большинстве случаев пустой либо из малого пула
      строк с переводом строки (`"0\n"`, `"1\n"`, `"5 7\n"`, `"abc\n"`).
  - Запуск и сравнение для каждого кейса (в глобальном порядке списка):
    * Для каждого запуска создаётся **отдельный свежий подкаталог** внутри каталога
      кейса (например `case-<i>/base-1`, `case-<i>/base-2`, `case-<i>/cand-1`), в
      который записываются одинаковые входные `files` этого кейса; `workdir`
      запуска — этот подкаталог. Пути к самим ELF и `workdir` случайно не попадают
      в `argv[0]` (он всегда `"prog"`).
    * Baseline запускается **дважды** (`base-1`, `base-2`) для проверки фактической
      повторяемости (полное совпадение `verdict` и `stdout`, и `stderr` при
      `strict`). Если два прогона baseline различаются — `status: "nondeterministic"`
      (код 1) с указанием `case_index` в `mismatches`/`details`, дальнейшие кейсы
      можно не продолжать (early stop с честным `checked_cases` — числом реально
      проверенных кейсов — и `planned_cases`).
    * Candidate запускается один раз (`cand-1`) с теми же `argv` и `stdin` (при
      тех же лимитах, кроме возможного per-case `timeout_ms`) в своём чистом
      каталоге. Сравнение с `base-1`:
      - обязательно: совпадение `verdict` (включая `Exit(code)` или `Signal(sig)`/
        `Timeout`/`OutputLimit` — учесть, что `Verdict::Timeout` у baseline и
        кандидата: таймаут обеих сторон сравнивается как совпадение только если
        у них одинаковый `verdict`; лучше явно: любой `Timeout`/`MemoryLimit`/
        `OutputLimit` сам по себе не считается доказательством правильного
        результата, но в парном режиме если baseline тоже таймаутит на этом
        кейсе — кейс отмечается как `skipped_baseline_limit` и не входит в
        `passed_cases`, либо считается согласованным с отметкой в `limitations`.
        Выбрать простое и строгое правило и описать в `SPEC.md`: таймаут/лимит
        baseline делает кейс непригодным для подтверждения → кейс засчитывается
        согласованным, только если `verdict` совпал И `verdict` не является
        инфраструктурным лимитом (`Timeout`/`OutputLimit`/`MemoryLimit`); если
        `verdict` совпал, но это лимит — кейс учитывается в `checked_cases`, но
        помечается `matched_limit: true` и понижает статус? Чтобы не выдумывать
        зелёный статус на битых входах — если baseline попадает в `Timeout`/
        `MemoryLimit`/`OutputLimit` на кейсе, `slcmp` завершает с `status:
        "unsupported"` (код 1, `reason` с указанием лимита baseline и кейса):
        такой вход нельзя использовать как эталон. Это строже и проще, чем
        полу-зелёный статус, и покрывается тестом зацикливания baseline);
      - при `stderr_policy == "strict"` — побайтовое совпадение `stdout` и
        `stderr`; при `"ignore"` — только `stdout`, с явным указанием политики в
        JSON и предупреждением в `limitations` (и при `ignore` никогда не писать
        «совпали stderr»);
      - при флаге `--model` (по умолчанию выключен): дополнительно исполнить модель
        `verify::run_model_limited(&base_prog, max_steps, max_output_bytes,
        &case.argv)` на baseline для этого кейса (`max_steps` по умолчанию из
        `sldiff`/`spec` — `DEFAULT_SLDIFF_MAX_STEPS` или `spec` константа
        верификатора). Модель сравнивается с нативным `base-1` (для кейсов с
        пустым `stdin` модель видит пустой ввод — проверить, что модель делает
        при `sys.read` fd 0: если модель не моделирует stdin иначе, для кейсов с
        непустым `stdin` модельный гейт пропускается с записью причины в
        `limitations`, а не молча сверяется). Неуспех модели (trap/step-limit/
        `Unsupported`/`Undefined`) или расхождение модели с нативным baseline —
        отдельный честный статус: если модель вернула `Unsupported`/`Undefined`/
        step-limit → `status: "model_unsupported"` (код 1) при явном `--model`;
        если модель дала иной результат, чем нативный baseline → `status:
        "mismatch"` с `reason: "model_vs_baseline_mismatch"` (код 1). Без
        `--model` модель вообще не вызывается.
    * При первом содержательном mismatch кандидата: `status: "mismatch"`, код 1,
      в `mismatches` сохраняются сведения (можно собрать до нескольких mismatch
      на одном кейсе — достаточно одного решающего + продолжить остальные кейсы
      или остановиться сразу: для скорости отбора разрешено раннее завершение на
      первом проваленном кейсе, указав это в `SPEC.md` и `summary`; раннее
      завершение с минимумом входа в `mismatches` предпочтительно). Repro-пакет
      пишется в `--repro-dir` (если задан; по умолчанию репро-файлы не разбрасываются
      в рабочий каталог репозитория — создаются во временном каталоге или в явно
      указанном `--repro-dir`; `opt_loop.py` всегда передаёт явный `--repro-dir`
      в своём рабочем/отчётном каталоге). Сохранить: `case.json` (с `name`, `argv`,
      `stdin_hex`, списком `files`), `baseline.stdout`/`baseline.stderr`,
      `candidate.stdout`/`candidate.stderr` (и `report.txt` с кратким описанием
      расхождения) — чтобы человек/агент мог воспроизвести сбой вручную. Путь к
      репро-файлам отдаётся в поле `repro_dir` отчёта. «Минимальным» входом
      называть только конкретный минимальный кейс из списка (не выполнять
      delta-debugging внутри `slcmp` в E63-01; автоматическое уменьшение входа —
      отдельная тема этапа 66).
  - Поля JSON-отчёта `slcmp` (`schema_version: 1`, `kind: "pair_compare"`),
    детерминированный порядок ключей (без `BTreeMap` случайности — фиксированная
    последовательность полей, как в других JSON генераторах проекта):
    `schema_version`, `kind`, `status`, `reason`, `exit_code`, `baseline`,
    `candidate`, `options` (`inputs`, `seed`, `timeout_ms`, `memory_bytes`,
    `max_output_bytes`, `max_steps`, `model`, `bounds_check`), `full_equivalence`
    (`false`), `equivalence_basis` (`"tested_inputs"`), `stderr_policy`,
    `checked_cases`, `passed_cases`, `planned_cases`, `model_checked_cases` (число кейсов, где
    реально выполнена модельная сверка при `--model`; без `--model` — `0`),
    `mismatches` (массив
    объектов; пустой при успехе), `repro_dir` (строка или `null`), `coverage`
    (объект со списками операций `baseline_nondeterministic`,
    `candidate_nondeterministic`, `baseline_external_effects`,
    `candidate_external_effects`), `limitations` (массив честных строковых
    ограничений: тестовые входы, не формальное доказательство; ограниченная среда
    без seccomp; политика stderr; пропуск/ограничения модели при `--model`).
  - Безопасность CLI: значения флагов проверяются (положительные таймауты в
    диапазонах `src/spec.rs` или разумные `1..=600000`, `inputs` ограничить
    разумным максимумом, например `0..=10000`, чтобы не уронить машину случайным
    миллиардом кейсов; нечисловые значения → ошибка CLI код 2).

* **Обязательные тесты E63-01** (unit в `verify.rs`/`slcmp.rs` и CLI/ELF в
  `tests/e2e_stage63.rs`; использовать `env!("CARGO_BIN_EXE_slcmp")` и
  `env!("CARGO_BIN_EXE_sandyc")`, временные каталоги в `temp_dir` с очисткой):
  - `run_elf_io_limited` передаёт `argv` (`argv[0]="prog"`, `argc=1+n`): программа
    вычисляет exit-код из `sys.argc` и `str.len (sys.argv 1)` — натив совпадает
    с `run_model_limited(..., args)`; `argv[0]` остаётся `"prog"` (проверка
    `str.len (sys.argv 0)` = 4);
  - передача `stdin_bytes` читается программой через `sys.read 0` (программа
    читает байты и пишет их обратно через `sys.write 1` или считает сумму/длину в
    exit-код — проверить точное содержимое stdout и код возврата); пустой stdin
    даёт EOF (`sys.read` возвращает 0); прежний `run_elf_limited` ведёт себя как
    раньше (существующие тесты `verify`/`sldiff` зелёные без правок);
  - аргументы со спецсимволами/пробелами (`"a b; $(touch pwn)"`, `"-n"`, `""`):
    передаются буквально как данные (проверка длины строки `str.len`), файл `pwn`
    не создаётся (проверка отсутствия файла в cwd и во временном каталоге судьи);
    строка с NUL в `argv` через `run_elf_io_limited` возвращает `Err`;
  - зацикливающаяся программа кандидата (`while` бесконечный): baseline завершается
    быстро, candidate упирается в `--timeout-ms` (например 200–500 мс) → вердикт
    `Timeout` у candidate, mismatch по `verdict`, процесс `slcmp` завершается
    быстро (тест проверяет верхнюю границу времени, например < 15 с на всю сборку
    и проверку, и код 1, `status: "mismatch"`), живых забытых ELF нет;
  - программа, вываливающая `sys.exit` на некоторых аргументах, или разное
    поведение при разных `argv`: пара совпадает на пустом `argv` (штатном входе),
    но расходится минимум на 3 других сгенерированных/явных кейсах → `slcmp`
    возвращает код 1, `status: "mismatch"`, `full_equivalence: false`,
    `equivalence_basis: "tested_inputs"`, непустой `mismatches` с индексом кейса
    и путём repro, и в `--repro-dir` реально лежат сохранённые вход и выводы;
  - эквивалентная пара (baseline и семантически эквивалентный, но иначе написанный
    candidate на `sys.argc`/`sys.argv`/stdin) → код 0,
    `equivalent_on_tested_inputs`, `checked_cases >= 25` (при дефолтном
    `--inputs 24` + 1 кейс из `--cases`), `passed_cases == checked_cases`,
    `mismatches` пуст, repro-файлов не создано;
  - `--cases` формат: `stdin` и `stdin_hex`, `files`/`files_hex` (программа читает
    файл через `sys.open`+`sys.read` в изолированном каталоге — доказать, что
    файл из кейса реально виден ELF), ошибки формата (оба `stdin` и `stdin_hex`,
    `..` в имени файла, битый JSON, дубликат ключа, NUL в `argv`) → код 2 и stderr
    `slcmp: error:`; кейс с небольшим `timeout_ms` работает;
  - статический `nondeterministic`: `time.now_ns` даже в форме `(time.now_ns)`
    с последующим `& 0` (выход фактически константный) → `slcmp` код 1,
    `status: "nondeterministic"`, `checked_cases: 0` (ELF не запускались);
  - фактическая недетерминированность baseline, не пойманная статически (если
    такая есть без `NONDETERMINISTIC_OPS`, например чтение `/proc` или сетевых
    данных — либо тест на `nondeterministic` покрывается статическим случаем и
    unit-тестом функции сравнения двух `RunOutcome` на разные `stdout` — сделать
    чистую функцию сравнения и покрыть её unit-тестом, чтобы не зависеть от
    внешнего `/proc` в CI!);
  - `stderr_policy`: программа, где baseline и candidate пишут разный `stderr`
    при одинаковом `stdout` и коде: при `strict` → `mismatch` код 1, при `ignore`
    → `equivalent_on_tested_inputs` код 0 и `stderr_policy: "ignore"` в JSON +
    упоминание в `limitations`;
  - `--model` на чистой программе без внешних эффектов: совпадение с `slref`
    проходит; программа с внешним эффектом/неподдерживаемой моделью операцией при
    явном `--model` → честный `model_unsupported` или `mismatch` (не молчаливый
    пропуск), код 1.

### E63-02. Схема 2 `opt_loop.py`: парный гейт `slcmp` и честный замер с учётом шума

Статус: **завершён 27.12.2026** (коммит ниже по истории git; 725 тестов / 77 suites, стресс-тесты `perf` наблюдаемости зелёные, `ci.sh` CI OK). Размер: M. Зависит от E63-01 (бинарник `slcmp`).

* **Файлы**: `scripts/opt_loop.py`, `scripts/opt-loop.sh` (обновить шапку
  комментария под схему 2), `tests/e2e_stage57.rs` (обновить тесты контура на
  схему 2, сохранив и усилив все смысловые проверки: `measured` без baseline,
  `rejected` по порогу, `accepted` эквивалентного ускорения, `gate_failed` на
  `nondeterministic`/`mismatch`, коды 2 на ошибках CLI, `stage_closed_in_docs`
  не трогать по смыслу этапа 57), `tests/e2e_stage63.rs` (новые интеграционные
  тесты «хитрый кандидат», шумного короткого замера, `perf` недоступен/
  `--metric` режимов и лимитов), `docs/optimization-loop.md`, `SPEC.md`
  (проверить §9/§10 упоминания `opt-loop.sh` — строки ~1969 — и обновить
  описание гейтов/схемы 2 и JSON-контракт отчёта `optimization_loop`; если в
  `SPEC.md` есть таблица/раздел про схему `optimization_loop` — обновить точно),
  `README.md` (абзацы про контур ~строк 794–797, 870, 890, 941 — только текущие
  описания схемы/гейтов, исторические абзацы этапа 57 не переписывать), `docs/ai/
  optimization.md` (раздел/фразы про `opt-loop.sh` и схему 2 + `python3 scripts/
  ai-docs.py --check` → OK; не удалять строку с `7` для теста `e2e_stage53`!),
  `STATUS.md` (`status.py --write` + рукописное описание контура, если есть в
  разделе возможностей), `docs/ci.md`, `docs/results.md` (раздел E63-02),
  `AGENTS.md` (строки ~185 про `opt-loop.sh` — **редактирует оркестратор** после
  приёмки, hermes вносит список нужных изменений `AGENTS.md` в свой отчёт и
  НЕ правит файл сам).

* **CLI `opt_loop.py` (схема `schema_version: 2`, `kind: "optimization_loop"`)**:
  - Позиционные `candidate` и опциональный `baseline` — прежние.
  - Новые флаги:
    * `--inputs N` (по умолчанию `24` — число сгенерированных входов `slcmp`;
      вместе с кейсами `--cases` даёт ≥24–25 проверенных входов, если не упали
      раньше) и `--seed S` (по умолчанию `1` — seed генерации входов `slcmp`);
    * `--cases <file.json>` (пользовательский файл эталонных кейсов `slcmp` —
      передаётся в `slcmp --cases` как есть);
    * `--compiler-sldiff` (флаг, по умолчанию **выключен**): запускает старый
      гейт `sldiff` компилятора на `--levels`/`--sldiff-count`/`--sldiff-seed`;
    * `--model-check` (флаг, по умолчанию выключен): передаёт `--model` в `slcmp`;
    * `--stderr-policy strict|ignore` (по умолчанию `strict` — передаётся в
      `slcmp`);
    * `--metric auto|instructions|wall` (по умолчанию `auto`);
    * `--min-wall-ms` (float, по умолчанию `30.0` — минимальная медиана wall-времени
      baseline для автоприёмки в режиме `wall`);
    * `--max-spread` (float, по умолчанию `0.10` — максимальный относительный
      разброс `(max-min)/median` для автоприёмки);
    * `--noise-factor` (float, по умолчанию `2.0` — улучшение должно быть больше
      `noise_factor × max(rel_spread_base, rel_spread_cand)` при автоприёмке);
    * `--bounds-check` (опционально — сборка обеих сторон и работа `slcmp` под
      `--bounds-check`, согласованный режим);
    * `--timeout-ms` (по умолчанию `5000` — таймаут ELF-прогона в `slcmp` и для
      одиночного замера; для программ медленнее 5 с пользователь поднимает явно);
    * `--repro-dir <dir>` (по умолчанию подкаталог рядом с `--out`, например
      `<stem>-repro` — явный путь передаётся в `slcmp`, чтобы repro «хитрого»
      кандидата не пропадало после удаления временного каталога!).
  - Прежние флаги `--levels`, `--sldiff-count`, `--sldiff-seed`, `--sldiff`,
    `--runs`, `--cpu`, `--threshold`, `--sandyc`, `--out` и хвост `prog_args`
    (после `--`) **продолжают приниматься парсером** (обратная совместимость
    вызовов; `prog_args` передаются как дополнительный явный кейс с этими
    `argv` в `slcmp` — записать в `slcmp` дополнительный кейс первым в `--cases`
    временного JSON или поддержать `--case`? Проще: `opt_loop.py` при непустом
    `prog_args` создаёт временный JSON кейсов с одним кейсом `{"name": "cli-args",
    "argv": prog_args}` и передаёт его в `--cases`, объединяя с пользовательским
    `--cases` в Python — Python естественно читает/пишет JSON; описать это
    поведение в `docs/optimization-loop.md`). Если `--levels`/`--sldiff-count`
    указаны БЕЗ `--compiler-sldiff` — не ошибка (обратная совместимость), а в
    JSON отчёта поле `gates.compiler_sldiff.enabled: false` фиксирует, что
    случайный гейт компилятора не запускался (не притворяться, что он прошёл:
    у такого блока `"ok": null`).
  - Порядок шагов контура:
    1. Валидация CLI и существования файлов (`--runs >= 1`, `0 <= --threshold <= 1`,
       `--min-wall-ms >= 0`, `--max-spread >= 0`, `--noise-factor >= 0`,
       `--inputs >= 0`, существование `--cases` если задан) — ошибки → stderr
       и код **2** (как прежде). Проверка существования бинарников `sandyc`
       (и `slcmp` — ищется `target/release/slcmp` относительно `ROOT`, либо
       переменная `SLCMP`/`--slcmp`? Добавить флаг `--slcmp` для тестовых
       подмен — полезно и симметрично `--sldiff`/`--sandyc`).
    2. Сборка ELF кандидата и baseline через `sandyc` (с `--bounds-check`, если
       задан) в приватный `tempfile.TemporaryDirectory` — или доверить сборку
       `slcmp` и собрать свои ELF для замера в `opt_loop.py` (нужны ELF для
       `perf` замера — `opt_loop.py` собирает их сам, как раньше; `slcmp`
       компилирует в своём временном каталоге сам). Ошибка компиляции →
       `status: "gate_failed"`, reason `compile_failed`/`baseline_compile_failed`,
       код **3**.
    3. Парный семантический гейт (`slcmp`): всегда запускается и когда задан
       `baseline`, и (в варианте самопроверки без baseline — без baseline
       `slcmp` сравнивать не с чем: тогда парного гейта нет, `gates.pair` =
       `{"ok": null, "status": "skipped_no_baseline"}` — а `measured` без
       baseline по-прежнему возможен только после сборки и замера, но если
       candidate статически содержит `NONDETERMINISTIC_OPS`, не выдавать
       уверенный `measured` как верификацию — пометить `coverage`/предупреждение
       или проверять `--llm --verify`? Проще и честнее: без baseline сохраняем
       режим `measured`, но поле `gates.pair` = `null` и в отчёте явно
       `equivalence_checked: false`; тест `measured` на `exit42` проходит).
       При заданном `baseline`: запуск `slcmp --baseline ... --candidate ...
       --sandyc ... --inputs ... --seed ... [--cases merged] [--model] ...
       --repro-dir <явный repro>` с `subprocess.run(timeout=...)` (общий
       таймаут на вызов `slcmp` — например `max(60, (planned_cases)*timeout_ms/1000*2
       + 60)` секунд, чтобы зависший инструмент не висел вечно, но реальные
       таймауты кейсов не обрывались раньше времени).
       - `slcmp` код 0 → `gates.pair.ok = true`, в отчёт переносятся `checked_cases`,
         `passed_cases`, `mismatches` (пусто), `equivalence_basis`, `full_equivalence`,
         `slcmp` полный блок или сводка в `gates.pair`;
       - `slcmp` код 1 → `status: "gate_failed"`, код выхода **3**,
         `reason` — понятный маппинг (`"pair_mismatch"` при `mismatch`/`compile_error`,
         `"pair_nondeterministic"` при `nondeterministic`, `"pair_model_unsupported"`
         при `model_unsupported`, `"pair_unsupported"` при `unsupported`), полный отчёт `slcmp` (или его `mismatches`,
         `checked_cases`, `coverage`, `limitations`) сохраняется в `report["pair"]`
         (и `mismatches` продублированы в `gates.pair` для удобства), измерение
         не проводится (`measurements` остаётся `null`);
       - `slcmp` код 2 или невалидный JSON/таймаут самого процесса `slcmp` →
         `gate_failed` код 3 с `reason: "pair_tool_error"` (не выдавать за
         ошибку CLI пользователя `opt_loop`, так как это сбой инструмента судьи).
    4. Замер (только после зелёного парного гейта, если baseline задан):
       - Метрика выбирается по `--metric`: `instructions` — обязательно через
         `perf stat` по одному событию `instructions` за запуск под `taskset -c
         <cpu>` (по образцу `perf_count` из `bench/vs_c/run_bench.py`); если
         `perf` недоступен — явная ошибка режима? Лучше при явном `--metric
         instructions` без `perf` вернуть `gate_failed`? Нет: инфраструктура
         измерения недоступна — вернуть `status: "measured_noisy"`? Честнее:
         отдельный статус или `reason: "perf_unavailable"` — выбрать `status:
         "measured_noisy"` с `reason: "perf_unavailable"` и код **1** (не
         принято, не принято за шум тоже понятно по `reason`). При `auto`:
         пробуем `perf` — если доступен, основная метрика `instructions`;
         иначе `wall`.
       - Для `instructions` собирается `--runs` значений счётчика инструкций
         каждой стороны (чередовать порядок сторон по кругу: `b,c,b,c,...` или
         собирать блоками — чередование уменьшает дрейф среды: `for i in range(runs):
         measure b_i; measure c_i` — хранить `runs` значений обеих сторон,
         медиану, `min`, `max` и `rel_spread = (max - min) / median`). Поле
         `measurements` в JSON включает: `metric` (`"instructions"` или
         `"wall_ns"`), `runs`, `cpu`, `candidate` (`median`, `runs_values`
         или сохранить совместимые ключи `median_ns`/`runs_ns` для wall и
         `median_instructions`/`runs_instructions` для инструкций — выбрать
         однозначный набор ключей с документацией в `docs/optimization-loop.md`
         и `SPEC.md`; `exit_code` кандидата), `baseline` (аналогично или `null`),
         `noise` (`baseline_rel_spread`, `candidate_rel_spread`, `max_rel_spread`,
         `noise_factor`, `required_improvement` — число: максимум из `threshold`
         и `noise_factor * max(spreads)`), `wall_min_ms` (медиана wall, если
         замерена) и `speedup`/`improvement`.
         Также проверять во время замера, что кандидат неизменно выдаёт одинаковые
         `(returncode, stdout, stderr)` на всех повторах замера (прежний гейт
         `stable_output`) — иначе `gate_failed` `output_mismatch` (или при
         `nondeterministic` — `gate_failed` `candidate_nondeterministic`).
       - Решение при заданном `baseline`:
         * парный гейт уже зелёный (`gates.outputs.ok` в схеме 2 = результат
           парного сравнения на тестовых входах — выставлять `gates.outputs` =
           `{"ok": true, "basis": "slcmp_tested_inputs", "checked_cases": ...}`,
           чтобы старое имя поля не пустовало, и явно документировать);
         * при метрике `wall` и `baseline_wall_median_ms < --min-wall-ms` →
           `status: "measured_noisy"`, `reason: "short_wall_runtime"`, код **1**;
         * при `rel_spread` любой стороны `> --max-spread` → `status:
           "measured_noisy"`, `reason: "noisy_measurement"`, код **1**;
         * `improvement = (base_median - cand_median) / base_median`; если
           `improvement < --threshold` → `rejected`, `reason: "below_threshold"`,
           код **1**;
         * если `improvement <= noise_factor * max(base_spread, cand_spread)`
           (или `<= 0`) → `rejected` (или `measured_noisy` — выбрать `rejected`
           с `reason: "below_noise_margin"` для случая `0 < improvement < threshold`
           уже покрыт выше, а непревышение шума после превышения threshold
           обозначить `status: "measured_noisy"`, `reason: "improvement_within_noise"`,
           код 1 — в любом варианте НЕ `accepted`, зафиксировать точные условия
           в доке и тестах);
         * иначе → `status: "accepted"`, `reason: "accepted"`, код **0**.
       - Без `baseline`: после гейтов компиляции и замера → `status: "measured"`,
         код **0** (и честные поля `equivalence_checked: false`,
         `full_equivalence: false`, `measurements.improvement: null`).
  - Коды выхода `opt_loop.py` (сохраняют прежнюю 4-значную дисциплину):
    `0` — `accepted` или `measured` (без baseline); `1` — `rejected` или
    `measured_noisy` (не принято); `2` — ошибка CLI/IO аргументов самого
    `opt_loop.py`; `3` — `gate_failed` (компиляция, парный гейт `slcmp`,
    стабильность вывода при замере или опциональный `--compiler-sldiff`).
  - В JSON схемы 2 всегда присутствуют `full_equivalence: false` и
    `equivalence_basis: "tested_inputs"` (для режима без baseline — `"none"`,
    чтобы не вводить в заблуждение — лучше `equivalence_basis` всегда из
    множества `"tested_inputs"` при заданном baseline и `null`/ `"not_checked"`
    без baseline — зафиксировать и задокументировать).

* **Обязательные критерии/тесты E63-02**:
  - **«Хитрый кандидат»** (E2E, обязательный критерий дорожной карты): программа,
    которая на штатном входе (пустой `argv`/фиксированный аргумент из старого
    прогона) совпадает с baseline, а на 3+ других входах из `--cases` или
    сгенерированных выдаёт неверный результат. Проверить, что старая логика
    (сравнение вывода на одном штатном входе) приняла бы её (это можно показать
    прямым сравнением stdout на штатном входе в тесте: они равны), а новый
    `opt-loop` отклоняет: код выхода **3**, `status: "gate_failed"`, `reason:
    "pair_mismatch"`, `full_equivalence: false`, в отчёте виден сбойный вход
    (`mismatches` непуст), repro-файлы сохранены в переданном `--repro-dir` и
    пережили удаление временного каталога.
  - Настоящий эквивалентный ускоренный кандидат: baseline тратит явно больше
    работы (например лишний цикл арифметики вокруг той же функции, или
    `SLOW_BASELINE` с 4 млн итераций против быстрого эквивалентного варианта),
    на дефолтном/явном `--inputs` и `--cases` совпадает с baseline на всех
    входах → `accepted` (код 0) с `improvement >= threshold`. Тест обязан
    стабильно проходить и на машине с `perf`, и без `perf` (при выборе метрики
    через `auto` подобрать такой baseline, чтобы и инструкции, и wall время
    отличались сильно выше шума — например baseline делает заметно больший
    цикл, но завершается за разумное время ~0.1–1 с; либо в тесте сначала
    определить доступность `perf` вспомогательной командой и выбрать флаги
    соответственно — предпочтительно проверить оба сценария в разных тестах).
  - Короткая программа в явном `--metric wall` (время < `--min-wall-ms`) →
    `measured_noisy` (код 1), никогда не `accepted`.
  - Одинаковый baseline и candidate с `--threshold 1.0` → `rejected` (код 1).
  - `--compiler-sldiff` при задании запускает реальный `sldiff` и записывает
    `gates.compiler_sldiff` с `enabled: true`; без флага `sldiff` НЕ запускается
    (проверить можно подменой пути `--sldiff` на несуществующий файл — при
    выключенном флаге контуру это не мешает пройти гейты!). Это чистый тест
    того, что нерелевантный `sldiff` действительно убран из горячего цикла.
  - `time.now_ns` кандидат/база → `gate_failed` (`pair_nondeterministic` или
    статический `nondeterministic`), код 3, а не `accepted`.

### E63-03. Эталонный драйвер итераций цикла (`opt_driver.py` / `opt-driver.sh`)

Статус: **завершён 27–28.12.2026** (коммит ниже по истории git; 732 теста / 77 suites, `ci.sh` CI OK, `AGENTS.md` синхронизирован оркестратором). Размер: S–M. Зависит от E63-02.

* **Файлы**: новые исполняемые `scripts/opt_driver.py` (chmod `+x`) и
  `scripts/opt-driver.sh` (chmod `+x`, тонкая обёртка `exec python3
  "$ROOT/scripts/opt_driver.py" "$@"` по образцу `opt-loop.sh`), тесты в
  `tests/e2e_stage63.rs` (запуск обёртки `.sh` через `Command`), документация
  `docs/optimization-loop.md` (новый раздел драйвера: интерфейс, бюджеты,
  дедупликация, форматы `report.json` и `journal.jsonl`, коды возврата),
  `README.md` (строка в блоке команд контура и упоминание драйвера рядом с
  `opt-loop.sh`), `docs/ai/optimization.md` (2–4 строки о драйвере + `ai-docs.py
  --check`), `SPEC.md` (если там описаны инструменты контура — краткое
  упоминание и ссылка на `docs/optimization-loop.md`), `STATUS.md`
  (`status.py --write` и рукописный пункт), `docs/ci.md`, `docs/results.md`
  (раздел E63-03). Если упоминание драйвера требуется в `AGENTS.md` — список
  правок отдаётся оркестратору, сам hermes `AGENTS.md` не трогает.

* **Назначение и границы**: эталонный внешний цикл отбора поверх `opt-loop`
  для LLM-агента. Скрипт сам **не вызывает LLM API** и не вшит в `sandyc`.
  Источники кандидатов на выбор (ровно один источник — иначе ошибка CLI 2):
  1. явный список файлов позиционно или `--candidates <f1.sl> <f2.sl> ...`;
  2. каталог `--candidate-dir <dir>` — все `*.sl` в нём в детерминированном
     порядке сортировки имён (без рекурсии — просто и предсказуемо);
  3. внешняя команда генератора `--generator <cmd>` (строка команды,
     запускаемая через `/bin/sh -c` с подставленными безопасными значениями или
     списком argv? Безопаснее и понятнее: `--generator` принимает команду для
     `sh -c`, в которой скрипт предварительно подставляет **только числовые/
     валидированные** подстановки или передаёт параметры через окружение
     `OPT_ITER`, `OPT_OUT` (путь к файлу очередной попытки `.sl`), `OPT_RUN_DIR`,
     `OPT_SEED` — тогда не нужно экранировать пути внутри shell-строки!
     Решение: подстановка через переменные окружения `OPT_ITER` (0-based или
     1-based — зафиксировать 1-based номер попытки), `OPT_OUT` (абсолютный путь
     к `.sl`, который генератор обязан создать), `OPT_RUN_DIR` (каталог
     текущего прогона); дополнительно разрешить простую плейсхолдер-замену
     `{out}` и `{iter}` только если путь без пробелов (путь `run_dir` создавать
     без пробелов или полагаться на env — выбрать env + документированные
     `{out}`/`{iter}` замены по явному шаблону с `shlex.quote` пути — в Python
     есть стандартный `shlex.quote`! Использовать `shlex.quote` — надёжно и
     безопасно). Команда генератора запускается с таймаутом `--gen-timeout-s`
     (по умолчанию 60 с), не нулевой код/отсутствие непустого файла `OPT_OUT`
     после её успешного завершения → попытка фиксируется в журнале как
     `generator_error` (не как принятая), цикл продолжается до исчерпания
     `--max-iters` или `--time-budget-s`. Через окружение также пробрасывать
     `--seed` как `OPT_SEED = seed + iter` (детерминированная seed каждой
     итерации).
  - Обязательный `--baseline <base.sl>` (по смыслу драйвер отбора улучшений
    сравнивает кандидатов с фиксированной точкой отсчёта `baseline.sl`;
    `opt_loop.py` получает `baseline = этот baseline` для семантического гейта
    и замера).

* **Бюджеты, дедупликация и лимиты**:
  - `--max-iters N` (по умолчанию 10, `>= 1`; для списка/каталога файлов верхний
    предел попыток — `min(N, число_файлов)`, для `--generator` — ровно до `N`
    сгенерированных попыток или пока не выйдет бюджет времени);
  - `--time-budget-s` (float секунд, по умолчанию 300; перед стартом каждой
    новой попытки проверяется elapsed времени драйвера: если бюджет исчерпан —
    досрочно завершаем с `stop_reason: "time_budget"`, текущая уже запущенная
    попытка ограничена `--per-attempt-timeout-s`, по умолчанию 120 с);
  - дедупликация: sha256 байтов исходника `.sl` (читать файл как bytes).
    Если хэш уже встречался в этом прогоне (либо совпадает с sha256 самого
    `baseline.sl` — дубликат baseline тоже пропускаем как заведомо
    `below_threshold`, но честно помечаем отдельным статусом записи журнала
    `skipped_duplicate_baseline` или общим `skipped_duplicate` с полем
    `duplicate_of: "baseline"` / `"attempt-<k>"` — выбрать один явный статус
    `"skipped_duplicate"` с полем `duplicate_of` и не запускать `opt_loop`
    повторно!) → попытка НЕ запускает `opt-loop`, записывается в `journal.jsonl`
    и `report.json` со статусом записи `skipped_duplicate`, `opt_exit_code: null`
    и ссылкой `duplicate_of`; считается ли она в `attempts_used` бюджета
    `--max-iters`? Для внешнего списка файлов — пройти все файлы списка или до
    `max-iters` **уникальных** попыток? Проще и прозрачнее: `max-iters` ограничивает
    число обработанных элементов очереди/вызовов генератора (каждый элемент —
    запись журнала, включая `skipped_duplicate`), а поле `evaluated` в summary
    отдельно считает реально оценённые через `opt_loop` варианты. Задокументировать
    точно и проверить тестом.
  - Параметры `opt-loop` у драйвера: `--opt-loop` (путь к `scripts/opt-loop.sh`
    по умолчанию), проброс `--sandyc`, `--slcmp`? Минимум: `--sandyc`, `--metric`,
    `--runs`, `--threshold` (порог принятия кандидата, передаётся в `opt_loop.py`
    `--threshold`), `--inputs`, `--seed` (базовый seed; для `opt_loop` и
    `slcmp` seed фиксированный `--seed` или `seed + attempt`? Для честного
    сравнения разных кандидатов **одним и тем же набором сгенерированных входов**
    `slcmp` должен получать ОДИН и тот же `--seed` для всех попыток! Это важное
    методическое решение: иначе кандидат A проверен на входах seed 1, а
    кандидат B — на других входах seed 2, и их `accepted` несопоставимы.
    Фиксируем: все попытки одного прогона проверяются `slcmp` на одном и том
    же наборе входов (`--seed` драйвера и `--inputs` драйвера одинаковы для
    всех попыток; seed генератору кандидатов `OPT_SEED` может различаться по
    итерациям — это вход генерации кандидатов, а не входов проверки! Разделить
    явно в документации: `--seed` — seed набора входов сравнения (один для всех),
    `OPT_SEED` генератору = `--seed` + номер попытки или отдельный `--gen-seed`
    (добавить `--gen-seed`, по умолчанию равный `--seed`). Отличное решение —
    зафиксировать в плане). Плюс проброс `--cases` (один файл кейсов для всех
    попыток), `--compiler-sldiff` (флаг пробрасывается, если задан пользователю).

* **Выбор победителя и артефакты прогона**:
  - Победитель выбирается **только** среди записей, где `opt_loop` вернул
    `status == "accepted"` и `opt_exit_code == 0` и валидный JSON отчёта с
    `full_equivalence == false` и зелёным `gates.pair` (при заданном baseline
    он всегда задан — проверять `report["gates"]["pair"]["ok"] is True` в
    драйвере дополнительно — защита от подменённого скрипта `--opt-loop`,
    выдающего «accepted» без парного гейта! Отличный тест на фейковый скрипт).
  - Если принятых несколько — победитель тот, у кого **максимальный**
    `measurements.improvement` (при равенстве — раньше по порядку попытки);
    поле `report.json` `selection` объясняет правило и хранит `best_attempt`
    (индекс), `best_improvement`, `best_source_sha256`. Для прозрачности
    повторно перемеривать финалиста не обязательно (но если все принятых были
    измерены в разное время и `improvement` близок к шуму — они уже прошли
    шумовой гейт `opt_loop`). Копировать исходник победителя в `<run_dir>/best.sl`
    **только** если победитель есть (если принятых нет — `best.sl` не создаётся,
    `found_winner: false`, `best_attempt: null`).
  - Каталог прогона: `--run-dir <dir>` (по умолчанию создаётся каталог вида
    `runs/<UTC-метка>-<pid>` в текущем каталоге вызова? В тестах и CI писать в
    cwd репозитория опасно — лучше по умолчанию `<tempdir>/opt-driver-<pid>`?
    Для реальной работы агента журнал должен сохраняться: пусть обязательным
    или явно передаваемым параметром будет `--run-dir`, а по умолчанию
    `opt-driver-runs/run-<pid>` в текущем каталоге вызова — тесты всегда
    передают явный временный `--run-dir`, и в CI репозиторий не засоряется.
    Проверить, что тесты передают `--run-dir` во временный каталог и не
    оставляют untracked-каталогов в репо!).
    Структура `<run_dir>`:
    * `attempts/attempt-<NNNN>/candidate.sl` (копия исходника попытки для
      реальных оценённых попыток — для `skipped_duplicate` можно тоже копию
      или ссылку на хэш — просто копировать исходник во все обработанные
      попытки с содержимым `.sl`, он маленький) и `opt-loop-report.json`
      (отчёт `opt_loop.py` пишется прямо сюда через `--out`);
    * `best.sl` (если есть победитель);
    * `journal.jsonl` — одна JSON-строка на событие в порядке записи:
      событие `start` (бюджеты, sha256 baseline, параметры, `--seed` входов),
      по одному событию `attempt` на каждую попытку (номер, `source_sha256`,
      `decision` (`"accepted"`/`"rejected"`/`"measured_noisy"`/`"gate_failed"`/
      `"skipped_duplicate"`/`"generator_error"`/`"attempt_timeout"`), `opt_exit_code`,
      `improvement` (или `null`), `elapsed_ms`, `report_path` (относительный
      или абсолютный путь), `duplicate_of`), и финальное событие `finish`
      (`found_winner`, `stop_reason`, счётчики по статусам). Проверять в тесте,
      что каждая строка файла — валидный самостоятельный JSON-объект.
    * `report.json` — сводный JSON верхнего уровня: `schema_version: 1`,
      `kind: "optimization_driver"`, `status` (`"ok"` при нормальном
      завершении — включая случай отсутствия победителя, и `"error"` при
      фатальной ошибке самого драйвера? При фатальной ошибке CLI/IO — код 2
      и stderr; нормальное завершение бюджета/списка/очереди — код **0**
      и `status: "ok"`), `stop_reason` (`"max_iters"`/`"candidates_exhausted"`/
      `"time_budget"`), `baseline`, `baseline_sha256`, `options` (все
      параметры прогона), `planned_max_iters`, `items_processed`,
      `evaluated`, `counts` (словарь счётчиков решений), `found_winner` (bool),
      `best` (`null` или объект `{attempt, source_sha256, improvement,
      speedup, candidate_path, best_sl_path}`), `attempts` (массив кратких
      записей по всем элементам в порядке журнала). `full_equivalence: false`
      включить и в верхний JSON драйвера (`equivalence_basis` — `"tested_inputs"`).
  - Коды возврата драйвера: `0` — прогон завершён нормально (есть победитель или
    нет — смотреть `found_winner`/`best` в JSON; философия «отсутствие улучшения
    за бюджет — штатный результат работы драйвера, а не падение скрипта»);
    `2` — ошибка CLI/использования (плохие числа бюджетов, нет `--baseline`,
    отсутствующий `baseline`/каталог/файл кандидата в явном списке — несуществующий
    файл кандидата в явном списке можно считать ошибкой CLI 2 до старта, либо
    `gate_failed` на попытке; выбрать проверку существования исходных файлов
    до старта → код 2 с понятным stderr, а сгенерированные плохие файлы — на
    попытке через `opt_loop` → `gate_failed`/`compile_failed`); `130` —
    `KeyboardInterrupt`.

* **Обязательные тесты E63-03** (в `tests/e2e_stage63.rs`, с явным `--run-dir` во
  временном каталоге и быстрыми параметрами `--runs 3`/`5`, `--inputs 8..16`,
  `--max-iters`/`--time-budget-s` разумными, без 10-секундных ожиданий):
  - смешанный список из 4–5 `.sl` (быстрый эквивалентный `cand_good.sl`,
    «хитрый» `cand_evil.sl` с mismatch на других входах, дубликат
    `cand_good.sl` под другим именем/хэш тот же, замедляющий `cand_slow.sl`,
    повтор baseline) → драйвер завершается с кодом 0, `found_winner: true`,
    `best` указывает на `cand_good` (`best.sl` побайтово равен `cand_good.sl`),
    `cand_evil` имеет решение `gate_failed` и его `opt-loop-report.json`
    содержит `status: "gate_failed"` и `full_equivalence: false`, дубликат
    записан как `skipped_duplicate` без повторного запуска замера, повтор
    baseline помечен `skipped_duplicate`; `journal.jsonl` состоит из валидных
    JSON-строк (`start`, N событий `attempt`, `finish`); `report.json` и
    журнал согласованы по счётчикам.
  - источник `--candidate-dir`: берутся только верхнеуровневые `*.sl` в
    лексикографическом порядке (проверить порядок записей `attempts` в
    `journal.jsonl`).
  - внешний `--generator`: скрипт на bash/sh, пишущий `.sl` по `OPT_OUT` и
    использующий `OPT_ITER`/`OPT_SEED` (например итерация 1 пишет плохого
    кандидата, итерация 2 — хорошего; повторяющий один и тот же файл на разных
    итерациях — проверка дедупликации генератора); плюс генератор, не создающий
    `OPT_OUT` (или падающий с кодом 1) → решение `generator_error`, драйвер не
    падает и доходит до `max-iters`.
  - бюджет `--time-budget-s`: очень маленький бюджет (например `0.05` с или
    достаточный только на часть кандидатов) с несколькими кандидатами →
    `stop_reason` `"time_budget"` (или проверка, что число обработанных
    попыток `< общего числа` и бюджет уважается), `report.json` и журнал
    корректны; попытка, зависшая/долгая — ограничена `--per-attempt-timeout-s`
    (проверить с помощью медленного `--opt-loop` фейк-скрипта `sleep 30`,
    ограниченного `--per-attempt-timeout-s 1` — драйвер убивает/обрывает
    ожидание по таймауту, записывает `attempt_timeout`, не висит 30 с!).
  - **защита от фейкового `accepted`**: подменный `--opt-loop` (маленький sh/py
    скрипт в `/tmp`), который без запуска `slcmp` пишет в `--out` красивый JSON
    `"status": "accepted"` (без `gates.pair.ok == true` и без `full_equivalence`)
    и выходит с кодом 0 → драйвер **не выбирает** его победителем
    (`found_winner: false` либо запись помечена как нарушение контракта гейта —
    выбрать строгое: такая запись НЕ `accepted`, решение `"gate_contract_violation"`
    или исключение из победителей с явным флагом в записи — зафиксировать и
    проверить тестом, что `best.sl` для неё не создаётся!). Это критически
    важный тест доверенности судьи.
  - никакого победителя (все кандидаты `rejected` или `gate_failed`) → код 0,
    `found_winner: false`, `best: null`, `best.sl` отсутствует в каталоге прогона.

### E63-04. Синхронизация документации и закрытие этапа 63

Статус: **завершён 28.12.2026** (коммит закрытия ниже по истории git; синхронизация документации, `cargo test` 732/0, `ci.sh` CI OK). Размер: S. Последний документационный коммит этапа.

* Полная проверка `SPEC.md`, `README.md`, `STATUS.md`, `docs/README.md` (при
  наличии строки про `optimization-loop.md` — обновить описание и упомянуть
  `slcmp`/драйвер), `docs/ai/optimization.md`, `docs/ai/README.md` (и другие
  файлы `docs/ai/*`, где описан `opt-loop` или 6/7 проходов — текущие описания
  схемы 2 и парного гейта должны быть везде одинаковыми), `AGENTS.md` (только
  оркестратор: блок про `opt-loop.sh` ~строк 183–190 — привести к схеме 2:
  парный гейт `slcmp` вместо обязательного случайного `sldiff`, честный замер
  и коды 0/1/2/3, `--compiler-sldiff`, драйвер `opt-driver.sh`, ограничение
  `full_equivalence: false`).
* `docs/optimization-loop.md` — полный актуальный документ контура: схема 2
  `optimization_loop`, формат `--cases` JSON (общий с `slcmp`), все флаги и их
  дефолты, точные правила выбора метрики (`instructions` через `perf` vs `wall`),
  формулы шума (`rel_spread`, `noise_factor`, `--min-wall-ms`), все статусы и
  коды выхода `slcmp`, `opt-loop` и драйвера, поля JSON (включая таблицу/список
  обязательных полей), честные ограничения (`full_equivalence: false`,
  тестовые входы, ограниченная среда без seccomp, `perf` в CI может отсутствовать).
* Проверить `tests/e2e_stage57.rs` (`stage_closed_in_docs` и др.), `tests/
  e2e_stage45.rs`, `tests/e2e_stage51.rs`, `tests/e2e_stage53.rs` — никаких
  оставшихся проверок старых гейтов как текущего поведения (исторические
  описания этапа 57 с явной пометкой истории допустимы).
* `docs/plans/README.md` (строка этапа 63 → завершён с итогом, вводный абзац
  следующего этапа → 64 по `ROADMAP-NEXT.md`, следующий этап 64 — план ещё не
  заведён, написать это явно), `docs/plans/ROADMAP-NEXT.md` (§4 статус
  «завершён 27.12.2026 (или фактическая дата закрытия)» с хэшами коммитов),
  `STATUS.md` (приоритеты: этап 63 завершён, следующий по рекомендуемому
  порядку — этап **64**; рукописные пункты возможностей контура схемы 2 и
  `slcmp`), `docs/results.md` (сводный раздел `## Этап 63 — …` с таблицей
  коммитов/хэшей, до/после тестов и `src_loc`, sha256 `--dump-spec` (неизменен) и
  сводного `.asm` 29 файлов (неизменен — `73f23b3d…`), результатами `run_all.py`
  7/7, проверками `ci.sh`, `check-sandybridge.sh`, `check-determinism.sh`),
  `docs/plans/stage-63.md` (все статусы подэтапов «завершён», верхний статус,
  итоговые «Проектные решения» по факту, заполненный «Результат этапа» с хэшами
  коммитов E63-01…E63-04, чек-листом; пункт push/GitHub Actions — `[ ]` до
  согласия пользователя).
* Обязательные финальные гейты оркестратора: `cargo fmt --check`,
  `status.py --check`, `ai-docs.py --check`, `env -u DISPLAY cargo test` 100 %,
  `env -u DISPLAY ./scripts/ci.sh` `CI OK`, `env -u DISPLAY ./scripts/
  check-sandybridge.sh` `CI OK`, `scripts/check-determinism.sh` exit 0,
  `python3 bench/vs_c/run_all.py` exit 0 (7/7, `baseline.json` не перезаписан) →
  `python3 scripts/status.py --write` последним до финального `cargo test`.
* Коммит E63-04 и **вопрос пользователю про push** и GitHub Actions. После
  согласия — `git push origin master`, `gh run watch`, запись номера run и
  статуса `success` отдельным docs-коммитом с push и проверкой Actions на
  финальном `HEAD` (по схеме этапа 62).

## Границы этапа (сознательно не делаем)

* Никаких встроенных LLM API, платных внешних вызовов или сетевых запросов из
  компилятора/скриптов судьи.
* Не делаем формального доказательства эквивалентности (SMT, эквивалентность по
  символьному выполнению) — только честное `tested_inputs` с `full_equivalence:
  false`.
* Не переписываем `sldiff` в сравнитель пар программ — для пар есть отдельный
  `slcmp`; `sldiff` остаётся дифференциальным стендом компилятора (используется
  опционально через `--compiler-sldiff`).
* Не делаем delta-debugging (автоматическое сокращение программы/входа при
  mismatch) — минимизация repro относится к этапу 66; в E63-01 сохраняется
  конкретный минимальный кейс входа из тестового набора и полные артефакты
  прогонов baseline/candidate. В `mismatches` не использовать слово «минимальный»
  в смысле «минимально возможный по длине вход» без уточнения — в документации
  называть его «сбойный кейс (вход, на котором поймано расхождение)» (а в поле
  `mismatches` элемента давать конкретный `argv`/`stdin`/`name` — этого достаточно
  для воспроизведения; формулировку дорожной карты «с минимальным входом»
  честно уточнить в `docs/optimization-loop.md` как «минимальная единица входа —
  один сбойный кейс из набора, без утверждения глобальной минимальности входа»).
* Не меняем `--llm --verify` CLI `sandyc` и его JSON-схему (`--verify` по-прежнему
  запускает без произвольных `argv`/stdin — расширение проброса `argv`/stdin
  живёт в библиотечной `verify::run_elf_io_limited` и бинарнике `slcmp`, а
  `sandyc` CLI и `--dump-spec` остаются побайтово прежними). Поэтому обновление
  `STATUS.md` ограничения «`--verify` запускает только `argv[0]`» должно быть
  точным: ограничение остаётся для CLI `sandyc --verify`, но снято в `slcmp` —
  явно прописать это различие в `SPEC.md`/`STATUS.md`, не перепутав.
* Не вводим seccomp/namespaces и не обещаем защиту ОС от агрессивно вредоносного
  ELF (используем существующую среду `rlimits` + timeout + `env_clear` + приватный
  cwd + лимит вывода — этого достаточно от ошибок, зависаний и порчи памяти,
  а не от умышленного чтения внешних файлов процессом, запущенным локально).
* Не расширяем `bench/vs_c` новыми категориями и не меняем `baseline.json` (это
  этап 64). Не меняем автовекторизацию/`PtrOrigin` (этап 65). Не фаззим битый
  вход компилятора (этап 66). Не делаем `safe`-правки/пресеты (этап 67).
* Доработка Змейки `projects/snake_10x10_ai` по `GG.md` не входит в этап 63
  (её можно использовать только как внешний тестовый полигон чтения вручную,
  без обязательных изменений в её файлах или `GG.md`).

## Риски и решения

* **Риск: модель `slref` не моделирует stdin/внешние файлы, а пользователь
  включил `--model`.** Решение: `--model` по умолчанию выключен; при `--model`
  и кейсах с пустым stdin и отсутствием внешних эффектов модель сравнивается с
  нативным baseline через `run_model_limited` + `compare_observables`; для
  кейсов с непустым `stdin` модельная сверка не делается и это явно пишется в
  `limitations` и счётчике `model_checked_cases` в JSON (чтобы поле `model:
  true` не создавало иллюзию, что модель проверила все кейсы). При отказе
  модели (`Unsupported`/`Undefined`/step-limit) — `model_unsupported` код 1,
  а не тихий пропуск.
* **Риск: `perf` недоступен в CI/на машине пользователя.** Решение: проба
  `perf stat` один раз на запуск; `--metric auto` падает обратно на `wall` с
  гейтом минимальной длительности (`--min-wall-ms` 30 мс) и шумовыми порогами;
  тесты `accepted` подбирают достаточно тяжёлую пару (работа ≫ шума) или
  проверяют `instructions` только при доступном `perf`, а тест шумового
  отказа явно использует `--metric wall`, чтобы быть 100 % детерминированным
  в любой среде. Пути к `perf`/`taskset` не хардкодятся вне стандартного PATH
  (проверить `shutil.which` для `perf` и `taskset`; при отсутствии `taskset`
  тоже честный fallback/статус, без падения с traceback).
* **Риск: `opt_loop.py` гоняет долгие замеры или зависает при зависшем ELF.**
  Решение: каждый одиночный запуск замера ограничен таймаутом (`timeout` в
  Python `subprocess.run` — с `start_new_session=True` + `os.killpg` на
  таймауте, чтобы не оставить зависший дочерний процесс после убийства
  `taskset`/`perf`!). Это важно: `subprocess.run(timeout=...)` убивает только
  прямого потомка (`taskset` или `perf`), оставляя запущенный им ELF жить.
  Решение для `opt_loop.py`: запускать каждый замер с `start_new_session=True`
  и при `TimeoutExpired` убивать всю группу процессов (`os.killpg(proc.pid,
  signal.SIGKILL)` через `Popen` вместо голого `subprocess.run`), после чего
  считать замер провалом гейта таймаута (не принимать!). Аналогично проверить в
  `src/verify.rs` `wait_with_limits` — там убийство происходит через `child.kill()`
  напрямую (там `exe` — прямой потомок без `perf`/`taskset` обёртки, поэтому
  там нет проблемы посредника; убедиться чтением кода `wait_with_limits`, что
  после `kill()` делается `wait()` для сбора zombie!). Для `perf` в Python:
  `Popen` группой, убить группу по таймауту. Покрыть тестом программу-бесконечный
  цикл при замере — судья завершается в пределах таймаута и не оставляет
  процессов `sleep`/ELF.
* **Риск: несовместимость схемы 2 ломает скрытых потребителей или тесты.**
  Решение: поднять `schema_version` до 2 явно; сохранить `kind:
  "optimization_loop"` и старые имена CLI-флагов (`--levels`, `--sldiff-count`,
  `--sldiff-seed` принимаются, но `sldiff` работает только с `--compiler-sldiff`);
  синхронно обновить `tests/e2e_stage57.rs`, `README.md`, `docs/optimization-loop.md`,
  `docs/ai/optimization.md`, `SPEC.md` и `STATUS.md`. `mcp/sandy-mcp` контур
  не вызывает (проверить grep'ом — ранее не вызывал).
* **Риск: хрупкие ассерты тестов по скорости (`accepted`/`rejected` флапают от
  нагрузки десктопа/CI).** Решение: для `accepted` выбирать программы с большим
  кратным различием работы (в разы, а не на проценты) и достаточной длительностью
  (или режим `instructions` при доступном `perf`); для `rejected`/`below_threshold`
  использовать одинаковые или медленные кандидаты и высокий порог (`1.0` или
  отрицательный улучшение — медленный кандидат хуже baseline всегда даёт
  отрицательный `improvement`); тесты не проверяют точные абсолютные наносекунды.
* **Риск: новые файлы `src/bin/slcmp.rs` и `tests/e2e_stage63.rs` ломают
  счётчики тестов/LOC/ссылки.** Решение: стандартный порядок — сначала
  `status.py --write`, затем синхронизация 4 мест счётчиков в `README.md`
  (и таблицы модулей по `wc -l`), `docs/ci.md` (`N` и `S` по факту строк
  `test result:`), проверка `e2e_stage45`, `e2e_stage51`, `e2e_stage62`, полный
  `cargo test`. Новых файлов в `src/ir/` не создавать (этап 63 их и не требует).
* **Риск: утечка временных файлов/каталогов repro в git.** Решение: все
  тестовые каталоги — в `std::env::temp_dir()` (с удалением или через
  собственный RAII-хелпер в тестах), явные `--repro-dir` в тестах — только в
  `/tmp`, проверка `git status --short` после каждого прогона (должен быть только
  ожидаемый список файлов + `GG.md`) и `git ls-files | grep -Ei '\.(ppm|mp4|o|asm)$'`
  пусто.

## Проектные решения (плановые и уточнённые по факту реализации)

1. **Отдельный бинарник `slcmp` вместо `--pair` в `sldiff`.** Сравнение пары
   конкретных `.sl` на заданных входах и генератор случайных программ — разные
   задачи и разные форматы отчёта; общий код запуска под лимитами живёт в
   `src/verify.rs` (`run_elf_io_limited`). CLI `sandyc` и `sldiff` не меняются,
   `--dump-spec` остаётся `c4dda67d…`.
2. **Эталон сравнения пары — нативный ELF baseline**, прогнанный дважды на
   каждом кейсе для проверки повторяемости; модель `slref` (`--model`) —
   дополнительный опциональный гейт там, где модель применима (не принуждается
   для программ с внешними файлами/stdin). Статический `NONDETERMINISTIC_OPS`
   через `collect_coverage` блокирует вердикт эквивалентности даже тогда,
   когда случайный вывод в одном прогоне совпал.
3. **`argv[0]` всегда `"prog"`** и у натива, и в модели; пользовательские
   аргументы передаются начиная с `argv[1]` — натив и модель видят одинаковые
   `sys.argc`/`sys.argv`, а пути к бинарникам во временных каталогах не влияют
   на результат.
4. **Единый набор проверочных входов для всех кандидатов одного прогона драйвера**
   (одинаковые `--inputs`, `--seed`, `--cases`): сравнивать `accepted` разных
   кандидатов можно, только если все они проверены на одном корпусе входов.
   `OPT_SEED` для генератора кандидатов варьируется по итерациям отдельно от
   `--seed` входов судьи.
5. **Первичная метрика автоприёмки — динамические инструкции `perf stat`**, а не
   `fork/exec` wall-clock. `wall` используется при недоступном `perf` или по
   явному `--metric wall` и требует минимальной длительности baseline и
   узкого разброса. Улучшение признаётся только выше комбинированного порога
   (`threshold` и шумовой запас от разброса). При недоступности `perf` и
   слишком коротком процессе — честный `measured_noisy`, а не `accepted`.
6. **Схема JSON `opt_loop` поднята до 2** (`schema_version: 2`), `kind`
   сохранён (`"optimization_loop"`). Парный отчёт `slcmp` — `kind:
   "pair_compare"`, `schema_version: 1`, с верхнеуровневыми `checked_cases`,
   `passed_cases`, `mismatches`, `coverage`, `limitations`, `full_equivalence:
   false`, `equivalence_basis: "tested_inputs"`. Отчёт драйвера — `kind:
   "optimization_driver"`, `schema_version: 1`, плюс `journal.jsonl`.
7. **Драйвер недоверчиво проверяет отчёт `opt_loop`** перед включением попытки в
   число победителей: недостаточно строки `"status": "accepted"` и кода 0 —
   требуются `gates.pair.ok == true`, наличие положительных `checked_cases` и
   `full_equivalence == false` в валидном JSON. Это защищает отбой от
   ошибочного или подменённого измерительного скрипта.

### Уточнения по факту реализации и приёмки

8. **Сборка исходников без копирования `.sl` и полный front-end с импортами**:
   `slcmp` компилирует `sandyc` исходные `.sl` по их каноническим путям
   (`-o` во временный каталог), чтобы относительные `(import ...)` не ломались;
   статический `collect_coverage` и модель берут развёрнутый `Program` через
   `frontend::load_module` → `consts::resolve` → `sema::check` →
   `scope::resolve`. В драйвере то же правило: в `opt_loop` передаётся исходный
   путь кандидата, а `attempts/.../candidate.sl` — архивная копия. (Это
   исправление приёмки оркестратора относительно первой версии `slcmp` с
   копиями `.sl`.)
9. **`prog_args` строго после первого `--`**: вместо `argparse.REMAINDER`
   `opt_loop.py` делит `argv` по первому `--` до `parse_args`, поэтому флаги
   допустимы и после позиционных путей, но никогда не попадают в `argv`
   программы (регрессия поймана при приёмке и закрыта тестом).
10. **Наблюдения замера отделены от `perf`**: поскольку при параллельной
    нагрузке `perf stat` дал ~0,25 % процессов с чужим кодом возврата
    (доказано на сериях 120/1200 запусков `exit42`), в режиме `instructions`
    `returncode`/`stdout`/`stderr` и `median_wall_ns` берутся из прямого запуска
    того же ELF без `perf`, а из `perf stat` — только счётчик инструкций (плюс
    отсев `<not`); выбросы отсекаются шумовым гейтом `rel_spread` и медианой, без
    скрытой фильтрации.

Фактические детали JSON `slcmp`, расширяющие плановое описание (задокументированы
в `SPEC.md` §13.7): `baseline` и `candidate` — объекты `{"path", "source_bytes"}`,
дополнительное поле `compile_error` (строка/null) после `exit_code`, `reason:
null` при успехе, в `mismatches` — длины байт и hex-превью первых 64 байт без
сырых не-UTF-8 байт в JSON.

## Результат этапа

Этап 63 закрыл три доказательные дыры контура `opt-loop` (B.5): проверяется пара
`baseline`/`candidate` на десятках входов вместо случайного `sldiff`, штатные и
«хитрые» входы реально проверяются с repro-пакетом, а замер не принимает шум
`fork/exec` за ускорение и не доверяет коду возврата `perf`. Добавлен эталонный
драйвер итераций с защитой от подмены отчёта. Кодоген компилятора и
`--dump-spec` не тронуты.

**Коммиты** (локальный `master`, пуш ещё не выполнялся; `origin/master` =
`a6b12de` этапа 62):

* `09af72f` — план этапа 63 `docs/plans/stage-63.md` и его регистрация (27.12.2026);
* `1b09c35` — E63-01: парный компаратор `slcmp` и `run_elf_io_limited` в
  `src/verify.rs` (27.12.2026);
* `bf52931` — E63-02: схема 2 `opt_loop.py` с парным гейтом `slcmp` и шумовым
  замером (27.12.2026);
* `95c4068` — E63-03: эталонный драйвер итераций `opt_driver.py` /
  `opt-driver.sh` (закоммичен 28.12.2026);
* коммит закрытия E63-04 ниже по истории git (28.12.2026) — синхронизация
  документации и закрытие этапа.

**Метрики до/после** (старт — `a6b12de`, после этапа 62):

| Метрика | До (`a6b12de`) | После (E63-04) |
|---|---|---|
| Тесты `cargo test` | 700 (560 интегр. + 140 unit) | 732 (590 интегр. + 142 unit) |
| Suites (`test result:`) | 75 | 77 |
| `test_files` | 69 | 70 |
| `src_files` | 53 | 54 |
| `src_loc` | 40 357 | 42 679 |
| `--dump-spec` | 38 792 Б, `c4dda67d…` | 38 792 Б, `c4dda67d…` (без изменений) |

`src/` менялся только в `src/verify.rs` (+127 строк: новая публичная функция
`run_elf_io_limited`, старые функции неизменны) и новом `src/bin/slcmp.rs`
(2 205 строк, `#![forbid(unsafe_code)]`, без внешних crate); `src/bin/slcmp.rs`
и `scripts/opt_driver.py` (896 строк) / `scripts/opt-driver.sh` — новые файлы.
`--dump-spec`: `spec_version: 5`, `report_schema_version: 3`, 38 792 Б, sha256
`c4dda67d627bcd29704aeb5cd3f4b4a524e9d1bbcaf386fc3cf591f7ea2e81ec` — совпадает
с концом этапа 62. Golden `.asm`: `02_while_sum`
`fc00eca0e0701cca3a92181abcf77e8cdeb477cb021f0f94a2d726237c1397ba`, `03_vec8f`
`00da08cdcc67610d5e56c2ca38e71dee9dbcb7c915e08845c99c21484f6bc799`, сводный
sha256 29 `.asm` — `73f23b3de70a6ac92979b4dfc63122a73d63afd2737f64ba56a9222ae305bc5c`
(все совпадают с концом этапа 62).

**Бенчмарк стенда `bench/vs_c`** (медианы 7 прогонов из `bench/vs_c/results.json`
против `bench/vs_c/baseline.json`, `baseline.json` не перезаписан):

| Бенчмарк | Baseline инстр. | Медиана итог инстр. | × инстр. | Baseline такты | Медиана итог такты | × такты |
|---|---|---|---|---|---|---|
| b1_int | 1 200 274 182 | 1 200 234 064 | 1.000 | 401 325 768 | 411 633 133 | 1.026 |
| b2_dot | 287 048 326 | 287 000 209 | 1.000 | 404 819 059 | 417 081 073 | 1.030 |
| b3_collatz | 799 862 710 | 797 822 610 | 0.997 | 712 237 974 | 686 626 552 | 0.964 |
| b4_axpy_f64 | 295 502 462 | 295 444 346 | 1.000 | 387 257 962 | 394 955 998 | 1.020 |
| b5_scale_f32 | 296 062 708 | 295 998 576 | 1.000 | 340 946 856 | 345 325 768 | 1.013 |
| b6_dot_f64 | 184 756 309 | 184 695 186 | 1.000 | 328 748 883 | 330 424 920 | 1.005 |
| b7_mask_f32 | 541 843 725 | 541 761 590 | 1.000 | 389 644 751 | 392 433 860 | 1.007 |

Методика гейта: `run_all.py` (exit 0, `run_all: готово за 215.7 с`) внутри
выполняет `check.py`, который делает отдельные свежие одиночные запуски
`perf stat -e instructions` и `perf stat -e cycles` (каждое событие своим
процессом `perf`, без мультиплексирования счётчиков) и сравнивает их с
`baseline.json` (пороги ≤ 1.03× инструкций и ≤ 1.05× тактов). Проверка дала все
7 строк `ok` и «все бенчмарки в пределах допуска»: `b1_int` 1.000× инстр. /
1.029× такты, `b2_dot` 1.000× / 1.024×, `b3_collatz` 0.997× / 0.965×,
`b4_axpy_f64` 1.000× / 1.014×, `b5_scale_f32` 1.000× / 1.007×, `b6_dot_f64`
1.000× / 1.009×, `b7_mask_f32` 1.000× / 1.014×. Медианы из `results.json` на
фоне десктопа могут быть чуть шумнее одиночного гейта `check.py`; генерируемый
блок `bench` в `STATUS.md` синхронизирован `status.py --write` именно из этих
`results.json`.

**Выполненные проверки и приёмка.** Тесты `slcmp`: `argv`/`stdin`/NUL/инъекция
shell-команды в аргументах/timeout/SIGFPE-логика вердиктов/`--stderr-policy`/
`--model` (включая `model_checked_cases` и пропуск непустого stdin)/относительные
`import` (компиляция оригиналов по каноническим путям)/статический
`nondeterministic` из импортированного модуля и фактическая повторяемость
baseline/repro-пакет; «хитрый» кандидат отклоняется в `slcmp`, в `opt-loop`
(код 3, `pair_mismatch`, repro в явном `--repro-dir` переживает прогон) и в
драйвере (`gate_failed`), шумный короткий wall-замер даёт `measured_noisy`
(никогда не `accepted`), групповая зачистка процессов при таймаутах
(`os.killpg(SIGKILL)`) сохранена и проверена (`/proc/<pid>` не живой), после
фикса `perf`-exit-кода пройдены стресс-прогоны параллельных тестов (hermes
12/12 + 12/12, оркестратор 8/8 + 8/8), в драйвере проверена защита от фейкового
`accepted` (`gate_contract_violation`, `best.sl` не создаётся), а реальный
ускоренный эквивалентный кандидат даёт `accepted` (`improvement` по инструкциям
0.643 в смоуке оркестратора) и `best.sl`, совпадающий с источником.
Локальные проверки E63-04: `cargo fmt --check` — OK, `python3 scripts/status.py
--check` — OK, `python3 scripts/ai-docs.py --check` — OK, полный
`env -u DISPLAY cargo test` — 732 passed / 0 failed (590 интеграционных + 142
unit), 77 suites, `env -u DISPLAY ./scripts/ci.sh` — `=== CI OK ===`.
`scripts/check-determinism.sh` — exit 0 на финальном дереве; профиль CPU
Sandy Bridge в `check-sandybridge.sh` подтверждён, а его внутренний `ci.sh`
на финальном дереве — `CI OK` (`/tmp/e63-ci-now.log`; два предшествующих
прогона упали только в `x11_window_stays_alive_with_real_server` из-за
физического нажатия клавиш пользователя в тестовое окно X11 во время печати —
штатный выход окна кодом 0, подтверждено пользователем). `sandyc --dump-spec` — 38 792 Б, sha256
`c4dda67d627bcd29704aeb5cd3f4b4a524e9d1bbcaf386fc3cf591f7ea2e81ec`. GitHub
Actions на этап 63 ещё не запускался (пуш — после решения пользователя).

**Чек-лист закрытия:**

- [x] E63-01…E63-03 выполнены и закоммичены локально (`1b09c35`, `bf52931`, `95c4068`), `AGENTS.md` синхронизирован оркестратором
- [x] Документация синхронизирована (`SPEC.md` проверен, `docs/README.md`, `docs/plans/README.md`, `docs/plans/ROADMAP-NEXT.md`, `docs/results.md`, `docs/plans/stage-63.md`; `docs/ai/optimization.md` и `README.md` без расхождений)
- [x] Полный `cargo test` (732/0, 77 suites), `scripts/ci.sh` — `=== CI OK ===`, `status.py --check`, `ai-docs.py --check`, `cargo fmt --check` — OK
- [x] `bench/vs_c/run_all.py` — exit 0, 7/7 в допуске, `baseline.json` не перезаписан; `--dump-spec` и golden `.asm` не изменились
- [x] Профиль CPU Sandy Bridge и полный `ci.sh` на финальном дереве — OK (`/tmp/e63-ci-now.log`), `check-determinism.sh` exit 0
- [ ] Push этапа 63 и GitHub Actions — ожидает явного согласия пользователя; после push записать номер run и статус
