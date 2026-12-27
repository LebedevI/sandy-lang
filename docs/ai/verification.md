# Верификация программ (`--llm --verify`)

`sandyc <файл.sl> --llm --verify [--allow-exec] [--repro-dir DIR] [лимиты]`
сравнивает наблюдаемое поведение программы с эталонной моделью семантики
(`src/interp.rs`, уровни L1–L5). Вывод — один JSON-объект схемы **1**
(`schema_version: 1`, `kind: "verification"`), `stderr` пуст; это отдельная
схема, не путать с отчётом сборки (схема 3) и `spec_version` 5. Код 0 —
только при `status: "verified"`; 1 — любой другой статус; 2 — ошибка CLI.
Полный контракт — `SPEC.md` §10.4.

## Политика исполнения

По умолчанию политика **запретительная**: без `--allow-exec` нативный ELF не
компилируется и не запускается (`status: "denied"`, `reason:
"execution_denied"`, `policy: {"execute": false, "flag": "--allow-exec",
"default": "deny"}`), модель при этом исполняется.

`--allow-exec` — осознанное согласие запускать сгенерированный ELF в
ограниченной среде (rlimit `RLIMIT_AS`/`RLIMIT_CPU`/`RLIMIT_FSIZE`/
`RLIMIT_CORE=0`, wall-таймаут, приватный временный cwd, `env_clear`,
`stdin` — null, `argv[0] = "prog"`). Это **не песочница ОС**.

```bash
sandyc prog.sl --llm --verify                # только модель: denied (натив не запускался)
sandyc prog.sl --llm --verify --allow-exec   # модель + сборка/запуск ELF под лимитами
```

## Статусы и `reason`

| `status` | Когда | `reason` |
|---|---|---|
| `verified` | все наблюдаемые совпали | `null` |
| `denied` | модель отработала, натив запрещён политикой | `execution_denied` |
| `nondeterministic` | в покрытии `time.*`/`thread.spawn`/`futex` или внешние эффекты (`sys.write`, `sys.open`, `sys.mmap`, сеть…) | `nondeterministic_operation`, `external_effect_operation` |
| `unsupported` | модель не поддерживает операцию/неопределённый исход | `model_unsupported`, `model_undefined` |
| `limit` | превышен лимит шагов/вывода модели, памяти/вывода натива, компиляции | `model_step_limit`, `model_output_limit`, `compile_memory_limit`, `native_memory_limit`, `native_output_limit` |
| `timeout` | таймаут компиляции или запуска ELF | `compile_timeout`, `native_timeout` |
| `mismatch` | расхождение `exit_status`/`stdout`/`stderr` | `exit_status_mismatch`, `stdout_mismatch`, `stderr_mismatch`, `multiple_mismatches` |
| `error` | IO/фронтенд/внутренняя ошибка верификатора | `source_too_large`, `io_error`, `compile_error`, `compile_failed`, … |

Порядок полей верхнего уровня фиксирован: `schema_version`, `kind`,
`spec_version`, `compiler_version`, `status`, `reason`, `file`, `policy`,
`limits`, `coverage`, `model`, `native`, `comparison`, `diagnostics`, `repro`.

## Что сравнивается (и что нет)

* Наблюдаемые — `exit_status`, `stdout` (побайтово), `stderr` (модель не
  пишет — нативный обязан быть пуст); список в `comparison.scope`:
  `["exit_status", "stdout", "stderr"]`.
* `comparison.full_equivalence` **всегда `false`**; память и побочные эффекты
  не сравниваются (`memory_effects: not_compared`, `reason:
  "not_observable"`). `verified` — совпадение только этих трёх наблюдаемых.
* `coverage`: `model_levels` (`L1`–`L5`), `levels_used` по AST, `operations`,
  `nondeterministic`, `external_effects`, `unsupported` (вхождения
  `{operation, line, column}`).
* `model`/`native`: `status` (`completed`/`trap`/`timeout`/`memory_limit`/
  `output_limit`/`not_run`/…), `outcome`, `exit_code`, `signal`, у модели
  `steps`.
* `diagnostics` — диагностики схемы 3 (для ошибок фронтенда/IO); при
  `verified`/`mismatch`/`unsupported`/`nondeterministic` — `[]`.
* `repro` — `null` или `{dir, source, report, command}`: только при явном
  `--repro-dir` и статусах `mismatch`/`timeout`/`limit` с участием натива;
  пишутся `<stem>.sl` и `<stem>.report.txt` без перезаписи.

## Лимиты (по умолчанию, `--dump-spec.limits.verification`)

| Лимит | Значение | Флаг |
|---|---|---|
| размер входа `.sl` | 2 097 152 Б (всегда) | — |
| компиляция ELF | 10 000 мс / 512 МиБ | `--compile-timeout-ms`, `--compile-memory-bytes` |
| запуск ELF | 5 000 мс / 256 МиБ / 1 МиБ вывода | `--timeout-ms`, `--memory-bytes`, `--max-output-bytes` |
| модель | 5 000 000 шагов / 256 МиБ / 1 МиБ вывода | `--max-steps`, `--max-output-bytes` |

## Модель, `slref`, `sldiff`

* Уровни модели: **L1** — скаляры `i64`/`u64`/`f32`/`f64` и операции;
  **L2** — `let`/`set`/`if`/`while`/`ret`/функции/`call`/`print.*`/
  `str.*`/`sys.exit`; **L3** — память (`alloc_aligned`, `load.*`/`store.*`,
  `ptr.add`, `argv`/`argc`); **L4** — SIMD (`sse.*`/`avx.*`/`aes.*`/
  `sse4.crc32_u64`); **L5** — `atomic.*` (один поток). Вне уровня —
  `unsupported`, а не «молча неверно» (`SPEC.md` §13).
* Эталонный интерпретатор: `cargo run -q --bin slref -- prog.sl [--max-steps N]
  [-- арг…]`; коды 0–255 — из `sys.exit`, 2 — фронтенд, 3 — trap `SIGFPE`,
  4 — лимит шагов, 5 — вне модели/undefined.
* Дифференциальный стенд: `sldiff --level 1..6 --count N --seed S` —
  генератор `slgen` L1–L6 → 6 вариантов сборки (`default`, `--no-vec`,
  `--no-inline`, `--vec-reduce`, `no-vec-reduce`, `--bounds-check`) →
  сравнение с моделью и `default`; CI гоняет L1–L6 `--count 4 --seed 9000`.
  Флаг `--extra-variant 'NAME=ARG [ARG ...]'` (повторяемый) добавляет
  пользовательский вариант сборки из аргументов `sandyc` через пробел (без
  shell-разбора кавычек) для pass-differential проверок:
  `--variants default,NAME` / `--variants bounds-check,NAME_BC` с
  `--opt-disable <ids>`; имя допустимо в `--variants`, `all` включает и
  extra (`SPEC.md` §13.6).

## Примеры

* Корректные `examples/01_exit42.sl`, `02_loop_sum.sl`,
  `03_conversions.sl`, `04_memory.sl`, `05_simd_vec8f.sl`,
  `07_inline_fn.sl` дают `status: "verified"` с `--allow-exec` (и `denied` без
  флага).
* `examples/06_syscalls.sl` использует `sys.write` — внешний эффект:
  `status: "nondeterministic"`, `reason: "external_effect_operation"`,
  натив не запускается даже с `--allow-exec` (сравнивать нечего, вывод
  зависит от ОС). Такие программы проверяются сборкой и запуском вручную.
* `--allow-exec` и `slref` не заявляют эквивалентность вне наблюдаемого:
  успешная сборка не означает корректность программы.

Сквозной сценарий приёмки ARCH.md §18 (включая `verify`) закреплён тестом
`tests/e2e_stage53.rs::acceptance_scenario_arch18_cli`.
