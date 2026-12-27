# Контур оптимизации для LLM (этап 57; схема 2 — этап 63)

Два инструмента, которые дают агенту воспроизводимый цикл «измерил →
предложил → проверил → принял только подтверждённое»:

1. **Отчёт об оптимизациях** — `sandyc <файл.sl> --llm --opt-report`
   (схема 1, `kind: "optimization_report"`).
2. **Измерительный контур** — `scripts/opt-loop.sh` (обёртка над
   `scripts/opt_loop.py`, схема 2, `schema_version: 2`,
   `kind: "optimization_loop"`): компиляция ELF, парный семантический гейт
   `slcmp` (при заданном baseline), опциональный `--compiler-sldiff`, честный
   замер `instructions`/`wall_ns` с контролем шума и решение по порогу.

LLM не встроена в компилятор и в скрипт: агент работает снаружи, а
принимаются только изменения, прошедшие гейты и подтверждённые замером.
Машинный контракт схемы 2 — [`SPEC.md` §13.8](../SPEC.md), парный компаратор —
[`SPEC.md` §13.7](../SPEC.md), драйвер итераций цикла — этап 63 (E63-03).

## 1. Отчёт об оптимизациях (`--llm --opt-report`)

Ответ — ровно один JSON-объект в stdout, `stderr` пуст, артефакты не
создаются, `nasm`/`ld` не запускаются (лексер → парсер → sema → inline →
vectorize). Порядок полей фиксирован:

```json
{
  "schema_version": 1,
  "kind": "optimization_report",
  "status": "ok",
  "file": "examples/03_vec8f.sl",
  "target": { "os": "linux", "arch": "x86_64", "microarchitecture": "sandybridge",
              "features": ["x86-64-v2", "AVX", "..."], "forbidden": ["AVX2", "..."] },
  "options": { "inline": true, "vectorize": true, "vec_reduce": false },
  "summary": { "total": 1, "applied": 0, "rejected": 1 },
  "optimizations": [
    {
      "function": "_start",
      "optimization": "auto_vectorization",
      "status": "rejected",
      "reason": "not_implemented_integer_elementwise",
      "category": "not_implemented",
      "strategy": "scalar",
      "span": { "line": 6, "column": 5 },
      "loop_span": { "line": 5, "column": 3 },
      "target": "sandybridge",
      "estimated_speedup": null
    }
  ],
  "diagnostics": []
}
```

* `target` — тот же объект, что `target` в `--dump-spec` (профиль
  `src/target/sandybridge.rs`); `optimizations[].target` — идентификатор
  микроархитектуры (`sandybridge`).
* `optimization` — единственное значение `auto_vectorization`: новых
  преобразований отчёт не вводит, он объясняет существующие заметки
  `vectorize`.
* `reason` — 12 стабильных кодов (`SPEC.md` §9.3), `category` —
  `applied`/`unsafe`/`unsupported`/`not_implemented`.
* `strategy` — что компилятор выбрал для цикла: `avx_256` (поэлементная
  векторизация), `masked` (ветвления через AVX-маски), `reduction` (сумма с
  `--vec-reduce`), `scalar` (любой отказ — цикл остаётся скалярным).
* `estimated_speedup` — **всегда `null`**: компилятор не выдаёт прогнозов;
  выигрыш подтверждается только замером (ниже).
* `options` отражает реальные проходы: `--no-inline` → `inline: false`,
  `--no-vec` → `vectorize: false` (заметок нет), `--vec-reduce` →
  `vec_reduce: true`.
* Ошибки исходника/IO: `status: "error"`, `diagnostics` — схема 3, код 1.
* Флаг допустим только в JSON-режиме (`--llm` или `--diagnostics=json`),
  иначе `E_CLI_USAGE` с `details.reason: "opt_report_requires_json_mode"`.
  Несовместим с `-o`, `-S`, `--check`, `--dump-spec`, `--context`,
  `--dump-capabilities`, `--token-budget`, `-v`, `--bounds-check`, `--strip`,
  `--verify` (и его флагами).

## 2. Измерительный контур (`scripts/opt-loop.sh`, схема 2)

```
scripts/opt-loop.sh [опции] <candidate.sl> [<baseline.sl>] [-- аргументы программы]
```

Все флаги `opt-loop` должны идти до первого `--` (они могут стоять и после
позиционных `candidate`/`baseline`, но до `--`); все элементы после первого
`--` целиком передаются в `prog_args` программы и не разбираются как флаги
(второй `--` — уже честный аргумент программы).

Опции и значения по умолчанию:

| Опция | Дефолт | Смысл |
|---|---|---|
| `--out FILE` | `opt-loop-report.json` | JSON-отчёт схемы 2 (родительский каталог создаётся) |
| `--runs N` | `7` | повторов замера (`>= 1`) |
| `--cpu LIST` | `2` | ядро/список для `taskset -c` |
| `--threshold P` | `0.02` | порог `improvement` (доля `0..1`) |
| `--inputs N` | `24` | сгенерированных входов `slcmp` (`0..10000`) |
| `--seed S` | `1` | seed генератора входов `slcmp` |
| `--cases FILE` | — | файл явных кейсов `slcmp` (формат `SPEC.md` §13.7) |
| `--slcmp PATH` | `$SLCMP` или `target/release/slcmp` | парный компаратор |
| `--sandyc PATH` | `$SANDYC` или `target/release/sandyc` | компилятор |
| `--sldiff PATH` | `target/release/sldiff` | стенд (используется только с `--compiler-sldiff`) |
| `--compiler-sldiff` | выкл. | включить опциональный гейт `sldiff` компилятора |
| `--levels` | `1-6` | уровни `sldiff` (валидируются `1..6` всегда, ошибка — код 2) |
| `--sldiff-count` | `4` | seed-ов на уровень `sldiff` |
| `--sldiff-seed` | `9000` | первый seed `sldiff` |
| `--model-check` | выкл. | передать `--model` в `slcmp` (сверка baseline со `slref`) |
| `--stderr-policy` | `strict` | `strict`/`ignore` — передаётся в `slcmp` |
| `--metric` | `auto` | `auto`/`instructions`/`wall` |
| `--min-wall-ms` | `30.0` | минимальная медиана wall baseline для автоприёмки |
| `--max-spread` | `0.10` | максимальный `rel_spread = (max-min)/median` |
| `--noise-factor` | `2.0` | множитель шумового запаса |
| `--bounds-check` | выкл. | собирать обе стороны и запускать `slcmp` под `--bounds-check` |
| `--timeout-ms` | `5000` | таймаут одиночного ELF-прогона (`1..600000`), в `slcmp` и замере |
| `--repro-dir DIR` | `<out.parent>/<stem>-repro` | явный каталог repro `slcmp` (вне временного каталога!) |
| `--run-cwd DIR` | текущий каталог | рабочий каталог запуска ELF при замере |

Старые флаги (`--levels`, `--sldiff-count`, `--sldiff-seed`, `--sldiff`)
принимаются для обратной совместимости; без `--compiler-sldiff` гейт
компилятора не запускается и в отчёте имеет `enabled: false, ok: null`
(«не проверялось», а не «прошло»). Неверные значения (`--runs < 1`,
`--threshold` вне `0..1`, отрицательные `--min-wall-ms`/`--max-spread`/
`--noise-factor`, `--levels 7`, `--inputs` вне `0..10000`, битый или
отсутствующий `--cases`, нет файла кандидата/baseline/sandyc, нет
`sldiff` при `--compiler-sldiff`, пустой набор кейсов при baseline) —
сообщение в stderr и код **2**.

### Порядок шагов

1. **Компиляция (`gates.compile`)**: `sandyc <source> -o <tmp>` для кандидата
   и (если задан) baseline, с `--bounds-check` при флаге. Ошибка —
   `gate_failed` / `compile_failed` либо `baseline_compile_failed`, код 3.
   ELF собираются во временный каталог до парного гейта.
2. **Парный семантический гейт (`gates.pair`)** — только при заданном
   `baseline`. Без baseline: `{"enabled": false, "ok": null, "status":
   "skipped_no_baseline"}`, `pair: null`, `equivalence_basis: "not_checked"`.
   С baseline вызывается:
   ```
   slcmp --baseline B --candidate C --sandyc S --inputs N --seed S
         --timeout-ms T --stderr-policy P --repro-dir R
         [--bounds-check] [--model] [--cases temp_cases.json]
   ```
   Набор кейсов объединяется в Python: если передан `prog_args` (после `--`),
   первым добавляется кейс `{"name": "cli-args", "argv": prog_args}`; затем
   кейсы пользовательского `--cases`; затем `--inputs` сгенерированных
   кейсов по `--seed` (первый сгенерированный — пустые `argv`/`stdin`).
   Объединённый список пишется в `cases.json` временного каталога и
   передаётся как `--cases`. Без `--cases` и без `prog_args` флаг `--cases`
   не передаётся — работают только `--inputs`/`--seed`.
   `slcmp` всегда получает явный `--repro-dir` (по умолчанию
   `<out.parent>/<stem>-repro`), чтобы repro пережил удаление временного
   каталога контура. Таймаут процесса `slcmp`:
   `min(1800, max(120, planned_cases * timeout_ms/1000 * 3 + 60))` секунд, с
   убийством всей группы процессов по таймауту.
   Маппинг результата `slcmp`:
   * код 0, `status: "equivalent_on_tested_inputs"` → `gates.pair.ok: true`,
     `gates.outputs = {"ok": true, "basis": "slcmp_tested_inputs",
     "checked_cases": N}`; полный JSON `slcmp` дублируется в поле `pair`.
   * код 1 → `gate_failed` (код 3), `measurements: null`, `gates.outputs.ok:
     false`:
     `mismatch` → `pair_mismatch`; `nondeterministic` → `pair_nondeterministic`;
     `model_unsupported` → `pair_model_unsupported`; `unsupported` →
     `pair_unsupported`; `compile_error` → `reason` из `slcmp`
     (`baseline_compile_failed`/`candidate_compile_failed`, и
     `gates.compile.ok` сбрасывается в `false`); иной статус —
     `pair_gate_failed`.
   * код 2, таймаут процесса или непарсящийся JSON при коде 0/1 →
     `gate_failed` / `pair_tool_error` (код 3), `gates.pair.ok: false`,
     `stderr_preview` (до 500 символов stderr `slcmp`).
   `gates.pair` (при baseline): `enabled`, `ok`, `status`, `reason`,
   `exit_code`, `checked_cases`, `passed_cases`, `mismatches`.
   `gates.outputs` при сбое: `{"ok": false, "basis": "slcmp_tested_inputs",
   "checked_cases": N}`.
3. **Опциональный гейт компилятора (`gates.compiler_sldiff`)** — только с
   `--compiler-sldiff`: `sldiff --sandyc S --level L --count C --seed K
   --repro-dir <tmp>` по уровням `--levels`. Любой `fail > 0` или код ≠ 0 —
   `gate_failed` / `compiler_sldiff_failed` (код 3). Блок:
   `{"enabled": true, "ok": bool, "count": C, "seed": K, "levels": [{level,
   ok, fail, exit_code}]}`; по умолчанию
   `{"enabled": false, "ok": null, "levels": []}`.
4. **Замер (`measurements`)** и решение (ниже). До начала замера
   `measurements: null` (в том числе при любом провале гейтов).

### Метрика и замер

* **Проба `perf`**: один раз на запуск выполняется
  `taskset -c <cpu> perf stat -o <tmp> -e instructions -- /bin/true`; при
  отсутствии `perf` или `taskset` в `PATH` либо неуспехе пробы
  `perf_available: false`. Результат — поле `perf_available` отчёта.
* **Выбор метрики**: `--metric auto` → `instructions`, если
  `perf_available`, иначе `wall_ns`; `--metric instructions` → `instructions`,
  а при недоступном `perf` честный откат на `wall_ns` (фактическая метрика
  всегда в `measurements.metric`); `--metric wall` → `wall_ns`.
* **Замер `instructions`**: на каждом шаге для каждой стороны выполняются
  два запуска в фиксированном порядке. Сначала — **прямой запуск ELF** под
  `taskset -c <cpu>` без обёртки `perf`: его `returncode`/`stdout`/`stderr`
  дают наблюдение стороны (гейт `output_mismatch`), а его `wall_ns` (без
  накладных расходов `perf`) сохраняется как `median_wall_ns`. Затем —
  `taskset -c <cpu> perf stat -o <counter> -e instructions -- <abs ELF>
  <prog_args...>` только для счётчика: число инструкций читается из файла
  (`([\d\u202f\u00a0 ]+)\s+instructions`, разделители удаляются).
  `returncode` обёртки `perf` не используется ни для наблюдения, ни как
  критерий успеха (он нестабилен и не гарантирует код возврата ребёнка —
  `perf` может завершиться с кодом 0, не исполнив программу штатно).
* **Замер `wall_ns`**: один прямой запуск
  `taskset -c <cpu> <abs ELF> <prog_args...>` (если `taskset` нет — без него,
  `measurements.taskset: false`), значение — wall-clock наносекунды вокруг
  `Popen`+`communicate` в Python; это же наблюдение стороны.
* **Чередование**: на каждом шаге `i` сначала запускается baseline (если
  есть), затем candidate. Каждый одиночный запуск ограничен `--timeout-ms` и
  выполняется в своей сессии (`start_new_session=True`); при таймауте вся
  группа процессов убивается `os.killpg(..., SIGKILL)`, процесс
  дожидается (`communicate`), замер — `gate_failed` /
  `measurement_timeout` (код 3), частичные измерения остаются в
  `measurements`. При невозможности прочитать счётчик `perf`
  (нет числа `instructions` в файле счётчика или там есть `<not`) —
  `gate_failed` / `measurement_tool_error` (код 3).
* **Наблюдаемость**: `stdout`/`stderr`/код возврата каждой стороны (из
  прямых запусков ELF, не из обёртки `perf`) должны быть одинаковы на всех
  повторах и совпадать между сторонами (при baseline); иначе `gate_failed` /
  `output_mismatch` (код 3), `gates.outputs.ok: false` и `detail:
  "output_mismatch"`.
* **Выбросы счётчика**: редкий аномальный счётчик `perf` (например, `11`
  вместо `10` на крошечной программе) не фильтруется скрытыми порогами:
  медиана устойчива к одиночному выбросу, а выросший `rel_spread` при
  превышении `--max-spread` даёт честный `measured_noisy`.
* **Каталог запуска**: замер идёт в `--run-cwd` (по умолчанию текущий каталог
  вызова) с `stdin=/dev/null`; парный гейт `slcmp` выполняет кейсы в
  изолированных копиях рабочего каталога с декларированными входными файлами
  кейса. Программа, читающая относительные файлы из каталога проекта при
  замере, должна запускаться из нужного `--run-cwd` (или ей нужны
  соответствующие кейсы в `--cases`).

### Шум и решение

`rel_spread(vals) = (max(vals) - min(vals)) / median(vals)` (при
`median <= 0` разброс считается бесконечным: в JSON пишется `1e9`, ветка
`measured_noisy`; деления на ноль нет).
`noise_margin = noise_factor * max(baseline_rel_spread,
candidate_rel_spread)`, `required_improvement = max(threshold,
noise_margin)` (в JSON, при наличии baseline); без baseline шумовые поля
`baseline_rel_spread`/`max_rel_spread`/`noise_margin`/`required_improvement` —
`null`, `candidate_rel_spread` считается.

Точные условия решения (порядок важен):

1. Без `baseline` (гейты компиляции и замер прошли без таймаута и с
   одинаковым выводом) → `status: "measured"`, `reason: "measured"`,
   код **0**; `speedup`/`improvement` — `null`.
2. С `baseline`:
   * `metric == "wall_ns"` и медиана baseline `< --min-wall-ms` →
     `measured_noisy` / `short_wall_runtime`, код **1**;
   * `max_rel_spread > --max-spread` (или бесконечный разброс/медиана
     baseline `<= 0`) → `measured_noisy` / `noisy_measurement`, код **1**;
   * `improvement = (baseline_median - candidate_median) / baseline_median`;
     если `improvement < --threshold` → `rejected` / `below_threshold`,
     код **1**;
   * если `improvement <= max(1e-12, noise_factor * max_rel_spread)` →
     `measured_noisy` / `improvement_within_noise`, код **1**;
   * иначе → `accepted` / `accepted`, код **0**.

Статус `measured_noisy` никогда не означает `accepted`: короткий или шумный
замер не подтверждает ускорение.

### Коды возврата

| Код | Статусы |
|---|---|
| `0` | `accepted`, `measured` (без baseline) |
| `1` | `rejected` (`below_threshold`), `measured_noisy` (`short_wall_runtime`, `noisy_measurement`, `improvement_within_noise`) |
| `2` | ошибка CLI/IO аргументов `opt_loop.py` (stderr) |
| `3` | `gate_failed` (компиляция, парный гейт `slcmp`, опциональный `compiler_sldiff`, `output_mismatch`, `measurement_timeout`, `measurement_tool_error`) |

### JSON-отчёт схемы 2 (`--out`)

Верхний уровень (`kind: "optimization_loop"`, `schema_version: 2`):
* `schema_version` (`2`), `kind`, `status`, `reason`, `exit_code`;
* `candidate`, `baseline` (строки путей или `null`), `threshold`;
* `full_equivalence: false`, `equivalence_basis`:
  `"tested_inputs"` при заданном baseline, `"not_checked"` без baseline;
* `perf_available` (bool);
* `gates`:
  * `compile`: `{ok, candidate, baseline, detail}`;
  * `pair`: без baseline `{enabled: false, ok: null, status:
    "skipped_no_baseline"}`; с baseline `{enabled: true, ok, status, reason,
    exit_code, checked_cases, passed_cases, mismatches}` (при ошибке
    инструмента — ещё `stderr_preview`);
  * `compiler_sldiff`: `{enabled, ok, levels}` (+ `count`, `seed` при
    `enabled: true`);
  * `outputs`: `{ok, basis, checked_cases}` (`basis: "slcmp_tested_inputs"`
    после `slcmp`; `{ok: null, basis: "not_checked"}` без baseline; при
    `output_mismatch` — `detail`);
* `pair`: полный JSON-отчёт `slcmp` (`kind: "pair_compare"`,
  `schema_version: 1`) или `null`;
* `measurements` (`null` до замера) — объект с фиксированными ключами:
  `metric` (`"instructions"`/`"wall_ns"`), `runs`, `cpu`, `taskset` (bool),
  `perf_available` (bool), `candidate`, `baseline` (`null` без baseline),
  `noise`, `speedup` (4 знака или `null`), `improvement` (6 знаков или
  `null`).
  Сторона (`candidate`/`baseline`): `median`, `min`, `max`, `values` — в
  единицах `metric` (`instructions` или наносекунды стеновых часов),
  `exit_code`, `median_wall_ns`; дополнительно только для `wall_ns` —
  дубли `median_ns` и `runs_ns`, равные `median` и `values`.
  `noise`: `baseline_rel_spread`, `candidate_rel_spread`, `max_rel_spread`,
  `max_spread`, `noise_factor`, `noise_margin`, `required_improvement`.

JSON пишется в `--out` через `json.dumps(..., ensure_ascii=False, indent=2)
+ "\n"`; stdout печатает одну строку `opt-loop: status=... reason=...
report=...`.

## 3. Цикл для внешнего агента

1. `sandyc prog.sl --llm --opt-report` — узнать, какие циклы векторизованы и
   почему остальные отклонены; `strategy: "scalar"` + причина отказа —
   кандидаты на ручную оптимизацию (например, `not_implemented_integer_elementwise`
   или `possible_alias`).
2. Внести правку исходника **в отдельный файл** (не перезаписывая эталон,
   пока улучшение не подтверждено).
3. `scripts/opt-loop.sh --out report.json prog_v2.sl prog.sl` — компиляция,
   парный гейт `slcmp` на десятках входов (при необходимости `--cases` с
   входами из проекта и/или аргументы после `--`), затем честный замер;
   смотреть `status`, `reason`, `gates.*`, `measurements.improvement`,
   `measurements.noise`.
4. Принять правку только при `status: "accepted"` (парный гейт зелёный,
   замер стабилен, `improvement >= threshold` и выше шумового запаса; для
   `wall_ns` — медиана baseline не короче `--min-wall-ms`). При
   `measured_noisy`/`rejected`/`gate_failed` оставить исходную версию и
   записать отрицательный результат (для `gate_failed` с `pair_mismatch`
   разобрать сохранённый `--repro-dir`).
5. Для проверки только корректности (без сравнения): `opt-loop.sh prog.sl`
   даст `measured`; для воспроизведения чужих цифр — те же `--runs`/`--cpu`.

## 4. Границы и честность результата

* Эквивалентность **никогда** не называется полной: `full_equivalence:
  false`; `slcmp` подтверждает только `equivalent_on_tested_inputs` на явном
  списке входов (`--cases`, `prog_args`, `--inputs`/`--seed`), причём при
  первом сбойном кейсе сравнение останавливается (early stop). Сбойный кейс
  в `mismatches` — конкретный вход из набора, без утверждения глобальной
  минимальности входа.
* Запуск ELF — ограниченная среда `verify` (`env_clear`, приватный cwd,
  rlimits, таймаут, лимит вывода), **не** ОС-песочница: seccomp/namespaces
  не используются, сетевые и файловые syscall вне cwd не запрещены.
* Память и побочные эффекты вне наблюдаемого (`exit_status`, `stdout`,
  `stderr`) парным гейтом не сравниваются; оптимизация, меняющая память или
  эффекты, может не обнаруживаться — для критичных программ проверяйте
  результат и на уровне данных.
* `perf`/`taskset` могут отсутствовать (CI, контейнеры): тогда
  `perf_available: false`, метрика `auto` переходит на `wall_ns` с
  `--min-wall-ms` и шумовыми порогами; в `wall_ns` учитывается и
  `fork`/`exec`, поэтому короткие программы получают `measured_noisy`, а не
  `accepted`.
* Замер идёт в `--run-cwd` (по умолчанию cwd вызова) с пустым stdin, тогда
  как `slcmp` запускает кейсы в изолированных каталогах со своими `files` и
  `stdin` из `--cases`: эта разница отражена здесь (сам `slcmp` фиксирует в
  `limitations` только свою ограниченную среду); для файловых программ
  задавайте кейсы/`--run-cwd` явно.
* `sldiff` — гейт компилятора на случайных программах `slgen`, а не
  сравнение пары; поэтому он выключен по умолчанию и включается только
  `--compiler-sldiff`.
* `estimated_speedup` в отчёте компилятора отсутствует намеренно: прогнозы
  не подменяют измерение.
* Контур не генерирует код и не вызывает LLM; все преобразования проходят
  через проверяемый конвейер компилятора.

## 5. Эталонный драйвер итераций (`scripts/opt-driver.sh`)

`scripts/opt-driver.sh` (обёртка `exec python3 scripts/opt_driver.py`) —
внешний цикл отбора кандидатов поверх `opt-loop` (E63-03). Он сам **не
вызывает LLM API** и не генерирует код: перебирает кандидатов из одного
источника, для каждого запускает `opt-loop`, ведёт журнал `journal.jsonl` и
сводку `report.json`, дедуплицирует исходники по sha256, соблюдает бюджеты
времени/итераций и выбирает победителя только среди попыток, прошедших
недоверчивую проверку контракта `accepted` (включая зелёный парный гейт
`gates.pair.ok == true`).

### CLI и дефолты

Источник кандидатов — ровно один (два и больше или ни одного → ошибка CLI
код 2):

* явный список: позиционные `candidate.sl ...` и/или `--candidates FILE ...`
  (объединяются, порядок сохраняется);
* `--candidate-dir DIR` — только верхнеуровневые `*.sl` в каталоге, в
  лексикографическом порядке имён, без рекурсии в подкаталоги (пустой
  каталог — ошибка CLI 2);
* `--generator CMD` — внешняя команда для `/bin/sh -c` (см. ниже).

Флаги и дефолты: `--baseline FILE` (**обязателен**), `--run-dir DIR`
(`opt-driver-runs/run-<pid>` в cwd вызова; в тестах/CI всегда задаётся явный
временный каталог), `--max-iters N` (`10`, `>= 1`), `--time-budget-s S`
(`300.0`, `>= 0`), `--per-attempt-timeout-s S` (`120.0`, `> 0`),
`--gen-timeout-s S` (`60.0`, `> 0`), `--gen-seed N` (по умолчанию равен
`--seed`), `--opt-loop PATH` (`scripts/opt-loop.sh`), `--runs N` (`7`),
`--cpu C` (не передаётся — дефолт `opt-loop`), `--threshold F` (`0.02`),
`--inputs N` (`24`), `--seed N` (`1`), `--cases FILE`, `--compiler-sldiff`,
`--bounds-check`, `--metric auto|instructions|wall` (`auto`),
`--min-wall-ms F` (`30.0`), `--max-spread F` (`0.10`), `--noise-factor F`
(`2.0`), `--timeout-ms N` (`5000`), `--sandyc PATH`, `--slcmp PATH`,
`--run-cwd DIR`.

Каждая оценённая попытка вызывает

```
[<opt-loop> <CANDIDATE> <BASELINE>
   --out <attempt_dir>/opt-loop-report.json --repro-dir <attempt_dir>/repro
   --runs N --threshold F --inputs N --seed N --metric M
   --min-wall-ms F --max-spread F --noise-factor F --timeout-ms N
   (--cases FILE) (--compiler-sldiff) (--bounds-check)
   (--sandyc PATH) (--slcmp PATH) (--cpu C) (--run-cwd DIR)]
```

Все флаги — обычными элементами argv до позиционных `--` (их у драйвера
нет). `CANDIDATE` для списка/каталога — **исходный путь файла кандидата**
(копия `attempts/attempt-NNNN/candidate.sl` — только архив для аудита: `sandyc`
пишет `.asm`/`.o` рядом с исходником и разрешает относительные `(import ...)`
от его каталога, поэтому копия в другой каталог сломала бы импорты); для
генератора `CANDIDATE` — `OPT_OUT` (`attempts/attempt-NNNN/candidate.sl`).
`--repro-dir` у каждой попытки свой (`attempts/attempt-NNNN/repro`), поэтому
repro отклонённых попыток не затирают друг друга.

**Единый набор входов судьи.** `--inputs`, `--seed` и `--cases` одинаковы
для всех попыток одного прогона: `accepted` разных кандидатов сопоставимы
только на одном корпусе входов `slcmp`. `OPT_SEED` генератора кандидатов —
это вход генерации, а не входы проверки: `OPT_SEED = --gen-seed + iter - 1`
(по умолчанию `--gen-seed == --seed`).

### Генератор кандидатов

`--generator CMD` выполняется как `/bin/sh -c CMD` (таймаут
`--gen-timeout-s`) с окружением `OPT_ITER` (номер попытки с 1), `OPT_OUT`
(абсолютный путь `attempts/attempt-NNNN/candidate.sl`, который генератор
обязан создать), `OPT_RUN_DIR` (каталог прогона) и `OPT_SEED`. В самой
строке команды дополнительно подставляются плейсхолдеры `{out}`, `{iter}`,
`{seed}`, `{run_dir}`; пути подставляются через `shlex.quote` (пробелы и
спецсимволы в `--run-dir` безопасны). Генератор может писать любые байты,
включая того же кандидата на разных итерациях (дедупликация по sha256
поймает повтор).

Ненулевой код возврата, таймаут, отсутствие или пустой файл `OPT_OUT` →
решение попытки `generator_error` с `opt_reason` ∈ `generator_exit_nonzero`,
`generator_timeout`, `generator_missing_output`, `generator_empty_output`,
`generator_launch_failed`, `generator_output_unreadable`; драйвер не падает и
продолжает до `--max-iters`/`--time-budget-s`.

### Бюджеты, дедупликация, убийство групп процессов

* `--max-iters` ограничивает число **обработанных элементов очереди** (каждая
  запись журнала, включая `skipped_duplicate` и `generator_error`); по
  умолчанию `10`. Для списка/каталога очередь конечна: обработаны все
  элементы до лимита → `stop_reason: "candidates_exhausted"`; упёрлись в
  лимит, а элементы остались → `"max_iters"`; для `--generator` достижение
  `max_iters` вызовов → `"max_iters"`.
* `--time-budget-s` проверяется **перед** стартом очередной попытки; бюджет
  исчерпан → `stop_reason: "time_budget"` (уже запущенная попытка ограничена
  `--per-attempt-timeout-s`). `stop_reason` ∈ `candidates_exhausted`,
  `max_iters`, `time_budget`.
* `--per-attempt-timeout-s` ограничивает каждый запуск `opt-loop`
  (`--gen-timeout-s` — генератор). И `opt-loop`, и команда генератора, и
  дочерние процессы запускаются в отдельной группе (`start_new_session=True`);
  по таймауту группа убивается `SIGKILL` (`os.killpg`) и процесс дожидается
  (`communicate()`), чтобы не оставались `sh`/`sleep`/`opt_loop`/`slcmp`/`perf`/ELF.
  Таймаут попытки → `decision: "attempt_timeout"`, `opt_reason:
  "per_attempt_timeout"`, `opt_exit_code: null`; следующие попытки
  продолжаются.
* **Дедупликация по sha256** байтов `.sl`: если хэш совпал с sha256
  `baseline` или с уже виденной попыткой этого прогона → `opt_loop` **не
  запускается**, запись получает `decision: "skipped_duplicate"`,
  `opt_exit_code: null`, `report_path: null`, `duplicate_of: "baseline"` или
  `"attempt-NNNN"` (номер первой попытки с тем же хэшем). Отчёт
  `opt-loop-report.json` для такой попытки не создаётся (архивная копия
  `candidate.sl` — создаётся).

### Недоверчивая проверка отчёта и правила `decision`

`opt_loop` мог быть подменён ошибочным/чужим скриптом, поэтому код 0 и
строка `"status": "accepted"` сами по себе ничего не значат. Запись получает
`decision: "accepted"` только если одновременно выполнены **все** условия:

* процесс `opt_loop` вернул код `0`, `report.status == "accepted"`,
  `report.exit_code == 0`;
* `report.schema_version == 2`, `report.kind == "optimization_loop"`;
* `report.full_equivalence is False`;
* `report.gates.pair.ok is True` и `report.gates.pair.checked_cases > 0`;
* `report.measurements.improvement` — конечное число.

Если процесс вернул код 0 и `status: "accepted"`, но любое условие нарушено
(или файл отчёта отсутствует/не парсится) → `decision:
"gate_contract_violation"`, в записи заполняется `violation` с перечнем
недостающих проверок (`gates.pair.ok`, `gates.pair.checked_cases`,
`full_equivalence`, `schema_version`, `kind`, `measurements.improvement`,
`missing_report`, `invalid_report`); такая запись никогда не становится
победителем.

Остальные решения записей:

| `decision` | Когда | `opt_exit_code` / `opt_reason` |
|---|---|---|
| `accepted` | код 0 и все условия контракта выше | `0`; `reason` отчёта (`accepted`) |
| `rejected`, `measured_noisy` | код 1 и `status` совпадает | `1`; `reason` отчёта (`below_threshold`, `short_wall_runtime`, `noisy_measurement`, `improvement_within_noise`) |
| `gate_failed` | код 3 и `status: "gate_failed"`; код 3/1 с неожиданным статусом; код 2; битый/отсутствующий отчёт без кода 0; ошибка запуска | `3` и `reason` отчёта (`pair_mismatch`, `compile_failed`, …); `2` → `opt_tool_error`; иначе `invalid_report`, `unexpected_exit`, `unexpected_status`, `opt_loop_launch_failed`, `source_read_error`; для неуспешного запуска `opt_exit_code: null` |
| `gate_contract_violation` | код 0 и `status: "accepted"`, но контракт нарушен | `0`; `violation` |
| `skipped_duplicate` | sha256 совпал с baseline/прошлой попыткой | `null`; `duplicate_of` |
| `generator_error` | генератор не создал валидный `OPT_OUT` | `null`; причина `generator_*` |
| `attempt_timeout` | `opt-loop` превысил `--per-attempt-timeout-s` | `null`; `per_attempt_timeout` |

`counts` в `report.json` — счётчики по решениям; сумма счётчиков всегда
равна `items_processed == len(attempts)` и числу событий `attempt` в
`journal.jsonl`. `evaluated` — число попыток, для которых реально
запускался `opt_loop` (без `skipped_duplicate`, `generator_error` и
`source_read_error`).

**Победитель.** Только среди записей с `decision: "accepted"`: выбирается
максимальное `measurements.improvement`, при равенстве — более ранняя попытка
(правило в `selection.rule: "max_improvement_then_earliest"`). Исходник
победителя копируется в `<run_dir>/best.sl`; если принятых нет —
`found_winner: false`, `best: null`, `best.sl` **не создаётся**, а драйвер
всё равно завершается с кодом 0 (отсутствие улучшения за бюджет — штатный
результат). Существующий `<run_dir>/best.sl` при старте прогона удаляется,
чтобы не оставался устаревший победитель.

### Артефакты прогона: `journal.jsonl` и `report.json`

Структура `<run_dir>`:

```
report.json                       сводный отчёт схемы 1
journal.jsonl                     журнал событий (одна JSON-строка на событие)
best.sl                           только при победителе
attempts/attempt-NNNN/candidate.sl        архивная копия исходника попытки
attempts/attempt-NNNN/opt-loop-report.json  отчёт opt_loop схемы 2
attempts/attempt-NNNN/repro/      repro slcmp этой попытки (при сбое)
```

`journal.jsonl` открывается на дописывание сразу после создания `run_dir` и
сбрасывается (`flush()`) после каждой строки — при `KeyboardInterrupt`
журнал содержит все события до сбоя. Не timestamps: поля детерминированы
(время попытки — `elapsed_ms`). События:

* `{"event": "start", "kind": "optimization_driver_event", "schema_version": 1,
  "baseline", "baseline_sha256", "source_kind", "planned_max_iters",
  "options": {...}}` — первая строка;
* `{"event": "attempt", "attempt", "source_kind", "source_path",
  "source_sha256", "decision", "opt_exit_code", "opt_reason",
  "duplicate_of", "violation", "improvement", "speedup", "elapsed_ms",
  "report_path", "archive_path"}` — по одной на каждый обработанный элемент;
  `duplicate_of`/`violation`/`improvement`/`speedup`/`report_path`/
  `archive_path` равны `null`, когда не применимы;
* `{"event": "finish", "status": "ok", "stop_reason", "items_processed",
  "evaluated", "counts", "found_winner", "best"}` — последняя строка при
  нормальном завершении.

`report.json` (`schema_version: 1`, `kind: "optimization_driver"`,
`full_equivalence: false`, `equivalence_basis: "tested_inputs"`): `status`
(`"ok"` при штатном завершении), `stop_reason`, `baseline`,
`baseline_sha256`, `source_kind`, `options`, `planned_max_iters`,
`items_processed`, `evaluated`, `counts`, `found_winner`, `best` (`null` или
`{attempt, source_sha256, improvement, speedup, candidate_path, best_sl_path}`),
`selection` (`{rule, best_attempt, best_improvement, best_source_sha256}`),
`attempts` (массив записей `attempt` в порядке журнала), `journal` (путь к
`journal.jsonl`).

### Коды возврата

| Код | Значение |
|---|---|
| `0` | прогон завершён штатно (есть победитель или нет — смотреть `found_winner`/`best` в `report.json`) |
| `2` | ошибка CLI/использования: невалидные числа/бюджеты, нет `--baseline` или файла baseline, несколько источников или ни одного, отсутствующий файл кандидата/каталог/`--cases`/`--opt-loop`, пустой `--candidate-dir` — `opt-driver: error: ...` в stderr, без traceback; аргументы проверяются **до** создания `run_dir`, поэтому при ошибке каталог прогона не создаётся |
| `130` | `KeyboardInterrupt` (SIGINT) |

## 6. Пример

```bash
# 1. Отчёт об оптимизациях текущей программы
./target/release/sandyc examples/03_vec8f.sl --llm --opt-report

# 2. Замер кандидата против эталона (7 повторов, ядро 2, порог 2 %,
#    парный гейт slcmp на 24 сгенерированных входах)
scripts/opt-loop.sh --out opt.json candidate.sl baseline.sl

# 3. Явные кейсы и аргументы программы для парного гейта
scripts/opt-loop.sh --cases cases.json --inputs 8 --runs 5 --out opt.json candidate.sl baseline.sl -- 7

# 4. Быстрый вариант для отладки контура (1 уровень sldiff компилятора,
#    3 повтора): sldiff запускается только с --compiler-sldiff
scripts/opt-loop.sh --compiler-sldiff --levels 1 --sldiff-count 1 --runs 3 --out opt.json candidate.sl
```
