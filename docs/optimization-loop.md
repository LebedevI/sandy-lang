# Контур оптимизации для LLM (этап 57)

Два инструмента, которые дают агенту воспроизводимый цикл «измерил →
предложил → проверил → принял только подтверждённое»:

1. **Отчёт об оптимизациях** — `sandyc <файл.sl> --llm --opt-report`
   (схема 1, `kind: "optimization_report"`).
2. **Измерительный контур** — `scripts/opt-loop.sh` (обёртка над
   `scripts/opt_loop.py`): гейты `--verify` и `sldiff`, замер медиан под
   `taskset`, порог улучшения и JSON-результат (`kind: "optimization_loop"`).

LLM не встроена в компилятор и в скрипт: агент работает снаружи, а
принимаются только изменения, прошедшие гейты и подтверждённые замером.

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

## 2. Измерительный контур (`scripts/opt-loop.sh`)

```
scripts/opt-loop.sh [опции] <candidate.sl> [<baseline.sl>] [-- аргументы программы]
```

Опции: `--out FILE` (по умолчанию `opt-loop-report.json`), `--runs N` (7),
`--cpu LIST` (2), `--threshold P` (0.02), `--levels 1-6`, `--sldiff-count 4`,
`--sldiff-seed 9000`, `--sandyc PATH`, `--sldiff PATH`.

Что делает скрипт по шагам:

1. **verify-гейт**: `sandyc candidate.sl --llm --verify --allow-exec`;
   принимается только `status: "verified"` и код 0. Иначе —
   `gate_failed` / `verify_failed` (в JSON пишется фактический `status`:
   `mismatch`, `nondeterministic`, `denied`, `timeout`, …).
2. **sldiff-гейт**: `sldiff --sandyc <sandyc> --level L --count N --seed S`
   по уровням L1–L6 (по умолчанию); любой `fail > 0` или код ≠ 0 —
   `gate_failed` / `sldiff_failed`.
3. **Компиляция** кандидата (и baseline, если задан) в ELF через `sandyc -o`.
4. **Замер**: `taskset -c <cpu>` (по умолчанию ядро 2), N повторов, время
   каждого прогона в наносекундах (`time.monotonic_ns`), медиана. Вывод и
   код возврата кандидата должны быть одинаковы во всех прогонах и совпадать
   с baseline, иначе `gate_failed` / `output_mismatch`.
5. **Порог**: `improvement = (baseline_median − candidate_median) /
   baseline_median`. Если `improvement ≥ threshold` → `accepted` (код 0),
   иначе `rejected` / `below_threshold` (код 1). Без baseline — `measured`
   (код 0), в отчёте только замер кандидата.

Коды выхода: `0` — `accepted`/`measured`; `1` — `rejected`; `2` — ошибка
использования/IO; `3` — `gate_failed`.

JSON-результат (`--out`): `schema_version: 1`, `kind: "optimization_loop"`,
`status`, `reason`, `exit_code`, `candidate`, `baseline`, `threshold`,
`gates { verify {ok, status, exit_code}, sldiff {ok, count, seed,
levels[{level, ok, fail, exit_code}]}, outputs {ok} }`,
`measurements { runs, cpu, candidate {median_ns, runs_ns, exit_code},
baseline {…}|null, speedup, improvement }`.

## 3. Цикл для внешнего агента

1. `sandyc prog.sl --llm --opt-report` — узнать, какие циклы векторизованы и
   почему остальные отклонены; `strategy: "scalar"` + причина отказа —
   кандидаты на ручную оптимизацию (например, `not_implemented_integer_elementwise`
   или `possible_alias`).
2. Внести правку исходника **в отдельный файл** (не перезаписывая эталон,
   пока улучшение не подтверждено).
3. `scripts/opt-loop.sh --out report.json prog_v2.sl prog.sl` — гейты и
   замер; смотреть `status`, `reason`, `gates.*`, `measurements.improvement`.
4. Принять правку только при `status: "accepted"` (verify `verified`,
   sldiff без расхождений, вывод совпал, медиана улучшилась на порог или
   больше). Иначе оставить исходную версию и записать отрицательный
   результат.
5. Для проверки только корректности (без сравнения): `opt-loop.sh prog.sl`
   даст `measured`; для воспроизведения чужих цифр — те же `--runs`/`--cpu`.

## 4. Границы и честность результата

* Модель эквивалентности неполная: `--verify` сравнивает только
  `exit_status`/`stdout`/`stderr` (`full_equivalence: false`,
  `memory_effects: not_compared`). Оптимизация, меняющая память или
  побочные эффекты вне наблюдаемого, гейтами не обнаруживается — для
  критичных программ проверяйте результат и на уровне данных.
* Замер — медиана wall-clock на одном ядре (`taskset`); на шумной машине
  разброс больше порога 2 %, поэтому для решения используйте `--runs` ≥ 7
  и, при сомнениях, повторный прогон (числа `runs_ns` сохраняются в JSON).
* `estimated_speedup` в отчёте компилятора отсутствует намеренно: прогнозы
  не подменяют измерение.
* Контур не генерирует код и не вызывает LLM; все преобразования проходят
  через проверяемый конвейер компилятора.

## 5. Пример

```bash
# 1. Отчёт об оптимизациях текущей программы
./target/release/sandyc examples/03_vec8f.sl --llm --opt-report

# 2. Замер кандидата против эталона (7 повторов, ядро 2, порог 2 %)
scripts/opt-loop.sh --out opt.json candidate.sl baseline.sl

# 3. Быстрый вариант для отладки контура (1 уровень sldiff, 3 повтора)
scripts/opt-loop.sh --levels 1 --sldiff-count 1 --runs 3 --out opt.json candidate.sl
```
