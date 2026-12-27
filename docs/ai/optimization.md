# Оптимизации: объяснения и отчёты для агента

Два машинных интерфейса схемы 1 (`schema_version: 1`): `--llm --explain`
(`kind: "explain"`) и `--llm --opt-report` (`kind: "optimization_report"`).
Оба детерминированы, артефактов не создают, `nasm`/`ld` не запускают.
IR-проходы обоих путей (и штатной сборки `sandyc`) идут через единый явный
конвейер `ir::pipeline::optimize_module` (`PASS_ORDER`, 10 стабильных ID:
`commutative_canonicalization`, `mul_add_fusion`, `left_spine_coalescing`,
`select_diamond`, `loop_invariant_hoisting`, `latch_increment_deferral`,
`constant_folding`, `algebraic_simplification`, `copy_propagation`,
`dead_code_elimination`); `--opt-disable <id,...>` отключает перечисленные
проходы (только для сборки ELF/`-S`, несовместим с `--explain`/`--opt-report`
и прочими отчётами, `SPEC.md` §10).
Контракт — `SPEC.md` §10.5–§10.6, каталог причин — §9.3 и
[`language-spec.json`](language-spec.json) (`optimization_catalog`,
`optimization_reasons`, `optimization_categories`, `vectorization`).

## `sandyc <файл.sl> --llm --explain` (файл, `scope: "file"`)

```bash
sandyc prog.sl --llm --explain [--no-inline] [--no-vec] [--vec-reduce]
```

Поля: `schema_version`, `kind`, `status`, `scope`, `file`, `target`,
`options` (`inline`, `vectorize`, `vec_reduce`), `summary` (`candidates`,
`applied`, `rejected`, `passes_applied`), `candidates[]`, `passes[]`,
`diagnostics[]`.

* `candidates[]` — по записи на каждую заметку автовекторизации:
  `function`, `optimization` (`"auto_vectorization"`), `status`
  (`applied`/`rejected`), `reason` (12 кодов), `category`, `strategy`
  (`avx_256`/`masked`/`reduction`/`scalar`), `span`, `loop_span`,
  `affected[]`, `target_forms[]`, `alias`, `constraints`,
  `estimated_speedup: null`.
* `passes[]` — 11 записей в фиксированном порядке: `inline` (раскрытые вызовы,
  `explicit`/`auto`), затем 10 IR-проходов `commutative_canonicalization`,
  `mul_add_fusion`, `left_spine_coalescing`, `select_diamond`,
  `loop_invariant_hoisting`, `latch_increment_deferral` (порядок `PASS_ORDER`
  конвейера `ir::pipeline`), `constant_folding`
  (локальная свёртка `i64`-констант в блоке через `interp::eval`; trap при
  `Err` не сворачивается, отключается `--opt-disable constant_folding`),
  `algebraic_simplification` (тождества `x + 0`/`x * 1`/`x | 0`/`x ^ 0`/
  `x & -1`/`x << 0`/`x >> 0`/`x / 1` → `Copy(x)` и `x % 1` → `Const 0`;
  операнды в IR уже вычислены, отключается
  `--opt-disable algebraic_simplification`),
  `copy_propagation` (локальное в блоке распространение копий: чтения слота
  `dst = Copy(src)` заменяются на канонический корень с инвалидацией при
  любой записи в слот; в `Assign` сам `dst` не подставляется; таблица не переносится между блоками и подставляется
  в `Branch`/`Ret` того же блока, отключается
  `--opt-disable copy_propagation`),
  `dead_code_elimination` (итеративное до неподвижной точки удаление мёртвых
  `Assign` с нечитаемым `dst` и побочно-свободным нетрапящим значением;
  `Eval`/`Call`/`Spawn`/`load.*`/`div`/`rem` не удаляются, отключается
  `--opt-disable dead_code_elimination`); у
  каждого `{id, stage, applied, sites}`, `applied == sites.len()`.
* Без файла — `scope: "catalog"`: `target`, `optimizations` (12 видов:
  `auto_vectorization`, `inline` и 10 IR-проходов `PASS_ORDER`, с причинами
  и стратегиями), `constraints` (6 ограничений цели), `diagnostics`.

## Причины автовекторизации (12)

| `reason` | Категория | Смысл |
|---|---|---|
| `applied_elementwise` | `applied` | цикл векторизован поэлементно |
| `applied_masked` | `applied` | векторизован с AVX-маской в хвосте |
| `applied_reduction` | `applied` | сумма/редукция с `--vec-reduce` |
| `unsupported_loop_form` | `unsupported` | не верхнеуровневый `while`/нестандартный каркас индукции |
| `unsupported_expression` | `unsupported` | операция в теле вне поддерживаемого набора |
| `possible_alias` | `unsafe` | независимость load/store не доказана |
| `conditional_store` | `unsafe` | запись под условием |
| `conditional_load` | `unsafe` | загрузка под условием |
| `external_accumulator` | `unsafe` | запись во внешний аккумулятор без `--vec-reduce` |
| `float_reassociation_disabled` | `unsafe` | редукция без `--vec-reduce` (порядок округления) |
| `not_implemented_integer_elementwise` | `not_implemented` | целочисленный поэлементный цикл не векторизуется |
| `not_implemented_float_to_int` | `not_implemented` | `f64.to_i64`/`f32.to_i64` в float-цикле |

Категории — `applied`, `unsafe`, `unsupported`, `not_implemented`.
Отключают автовекторизацию: `--no-vec`, `--bounds-check`, `--check`
(оптимизации не запускаются). Требования формы цикла — `vectorization`
в [`language-spec.json`](language-spec.json).

## `sandyc <файл.sl> --llm --opt-report` (схема 1)

Поля: `schema_version`, `kind` (`"optimization_report"`), `status`, `file`,
`target`, `options`, `summary` (`total`, `applied`, `rejected`),
`optimizations[]` (заметки `vectorize` с `status`/`reason`/`category`/
`strategy`/`span`/`loop_span`/…), `diagnostics[]`. Используется циклом
подбора оптимизаций `scripts/opt-loop.sh` и `scripts/opt_loop.py` (схема 2,
`kind: "optimization_loop"`: компиляция ELF, парный гейт `slcmp` на наборе
входов — только `equivalent_on_tested_inputs`, `full_equivalence: false`;
опциональный `--compiler-sldiff` выключен по умолчанию; честный замер
`instructions` (`perf stat`) / `wall_ns` под `taskset` из `--runs 7`
прогонов по умолчанию с шумовым контролем `--min-wall-ms`/`--max-spread`/
`--noise-factor`; коды 0/1/2/3, `measured_noisy` вместо `accepted` при шуме;
детали — [`docs/optimization-loop.md`](../optimization-loop.md), `SPEC.md`
§13.8).

Внешний драйвер итераций `scripts/opt-driver.sh` (`scripts/opt_driver.py`,
без LLM API внутри) перебирает кандидатов (список, `--candidate-dir`,
`--generator`) поверх `opt-loop.sh`: бюджеты `--max-iters`/`--time-budget-s`/
`--per-attempt-timeout-s`, sha256-дедупликация, единый набор входов судьи для
всех попыток (`--inputs`/`--seed`/`--cases`; `OPT_SEED` генератора отдельно),
а победитель `best.sl` выбирается только среди честно прошедших контракт
`accepted` с зелёным парным гейтом `gates.pair.ok == true` и
`full_equivalence: false`; артефакты — `report.json` (`kind:
"optimization_driver"`, схема 1) и `journal.jsonl` (`start`/`attempt`/
`finish`), коды 0/2/130.

## Практика

* `status: "applied"` у кандидата означает, что план понижен в
  `avx.*`/`sse.*` (`target_forms`); `estimated_speedup` всегда `null` —
  ускорение не обещается, его надо мерить (`scripts/opt-loop.sh`,
  `bench/vs_c/run_all.py`).
* Смотрите `summary.rejected` и `reason`: чаще всего отказ — `possible_alias`
  (разные имена указателей не доказывают независимость: `a = x; b = x` — один
  адрес) или `float_reassociation_disabled` (нужен явный `--vec-reduce` с
  потерей битовой точности).
* `verify` и `explain` дополняют друг друга: сначала `--llm --verify`,
  затем `--llm --explain` — чтобы понять, почему цикл остался скалярным.
