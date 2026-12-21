# Каталог репро этапа 43

Здесь лежат ручные репро дефектов этапа 43 (пункты 1–2) и пример
differential-стенда `sldiff` уровня L6 (пункт 3). Обычные failing case
стенда `sldiff` для L6 по умолчанию сохраняются сюда же (`--repro-dir` не
задан и `--level 6`).

## Ручные репро пунктов 1–2

| Файл | Дефект | Регрессия |
|---|---|---|
| `mask_load_speculation.sl` | спекулятивная загрузка в ветви маски (SIGSEGV при рабочем `--no-vec`) | `e2e_stage43::masked_load_past_allocation_does_not_crash` |
| `conditional_reduction.sl` | условная редукция с `let` перед `set acc` теряла слагаемые | `e2e_stage43::conditional_reduction_with_extra_ops_is_not_dropped` |
| `signed_zero_reduction.sl` | `--vec-reduce` терял знак нуля суммы всех `-0.0` | `e2e_stage43_semantics::reduction_signed_zero_and_reduce_add_identity` |
| `invariant_load_zero_iters.sl` | инвариантная загрузка выносилась до цикла (SIGSEGV при N=0) | `e2e_stage43_semantics::invariant_load_is_not_hoisted` |
| `trap_conversion_masked.sl` | `i64.to_f64 (i64.div 1 0)` выносилась до цикла (SIGFPE в ложной ветви) | `e2e_stage43_semantics::trapping_conversion_is_not_hoisted` |
| `affine_const_mul.sl` | `affine` превращал `i64.mul` инвариантов в сложение (SIGSEGV) | `e2e_stage43_semantics::integer_conversions_and_affine_offsets` |

## Differential L6 (пункт 3)

`slgen --level 6` поверх L1–L5 добавляет пять helper-функций:

* `VecMask` — поэлементный цикл с маской, хвостами и N вокруг `lanes`/`2*lanes`;
* `VecReduce` — редукция суммы с точными (целыми/полуцелыми) слагаемыми и
  хвостом `0..step-1` (`step = lanes*4`);
* `VecMaskReduce` — маскированная редукция по `-0.0`/`+0.0` и `INIT_ACC=±0.0`
  (знак нуля и неактивные ланки);
* `VecAlias` — same-base in-place (векторизуется) и перекрытие сдвигом
  (должно оставаться скалярным);
* `VecRange` — одна аллокация, `ptr.add` на 512 и непересекающиеся диапазоны
  (доказуемая независимость).

`sldiff` для L6 по умолчанию сравнивает **шесть** вариантов: `default`,
`no-vec`, `no-inline`, `vec-reduce`, `no-vec-reduce` (`--no-vec --vec-reduce`)
и `bounds-check` — каждый с моделью и с `default` побитово. Слагаемые
редукций выбраны точно представимыми (малые целые/полуцелые/`±0`), поэтому
реассоциация не меняет биты и расхождение означает реальный дефект.

### Запись: старый компилятор `e1d411a` на L6 (мутационная проверка)

`slgen --seed 1 --level 6` (183 строки) содержит `VecMaskReduce` с
`-0.0`/`f32`; компилятор `e1d411a` (до исправления знака нуля, пункт 2) даёт
на `--vec-reduce` `0x0000000000000000` вместо `0x0000000080000000`.
`sldiff` сохранил и минимизировал случай: 183 → 19 строк.

| Файл | Что внутри |
|---|---|
| [`sldiff-old-e1d411a/l6-seed-1.sl`](sldiff-old-e1d411a/l6-seed-1.sl) | исходник `slgen --seed 1 --level 6` |
| [`sldiff-old-e1d411a/l6-seed-1.report.txt`](sldiff-old-e1d411a/l6-seed-1.report.txt) | отчёт: `вариант vec-reduce vs модель`, `minimized_lines: original 183 -> 19` |
| [`sldiff-old-e1d411a/l6-seed-1.min.sl`](sldiff-old-e1d411a/l6-seed-1.min.sl) | минимизированный failing case |

Воспроизведение на текущем компиляторе: расхождений нет
(`sldiff --seed 1 --count 30 --level 6` — `ok=30 fail=0`); проверка ловли
подменённого компилятора и минимизации — тест
`tests/e2e_stage43_diff.rs::sldiff_l6_detects_variant_mismatch_and_minimizes`.

## Диагностика пункта 4 (точный span и категории)

Заметка `optimizations` в `--diagnostics=json` теперь содержит `category`
(`applied`/`unsafe`/`unsupported`/`not_implemented`), точный `span` операции
внутри цикла и `loop_span` самого `while`. Стабильные коды `reason` не
менялись, добавлены `not_implemented_integer_elementwise` и
`not_implemented_float_to_int`; схема отчёта и `--dump-spec` остались версии 1
(добавлены `loop_span`, `category`, `optimization_categories`).

```bash
cargo run -q --bin sandyc -- docs/repro/stage43/diag_alias_span.sl -S --diagnostics=json
# reason=possible_alias, category=unsafe, span={line:5,column:5}, loop_span={line:4,column:3}

cargo run -q --bin sandyc -- docs/repro/stage43/diag_integer_loop.sl -S --diagnostics=json
# reason=not_implemented_integer_elementwise, category=not_implemented, span={line:6,column:5}

cargo run -q --bin sandyc -- docs/repro/stage43/diag_float_to_int.sl -S --diagnostics=json
# reason=not_implemented_float_to_int, category=not_implemented, span={line:7,column:19}
```

Проверка: `tests/e2e_stage43_diag.rs` (2 теста; на коммите `3f0f163` оба
падают — нет `loop_span`/`category`/новых кодов); отображение всех 12 причин
на 4 категории и точные позиции для 12 случаев — в нём же.
