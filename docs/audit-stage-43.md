# Аудит этапа 43 (пункты 1–4): зависимость, alias analysis, семантика, differential testing и диагностика автовекторизации

Дата: 21.12.2026. Объект: `src/vectorize.rs` (1846 строк после правки;
база — `1949ccb`). Окружение: Intel Xeon E3-1270 (Sandy Bridge, AVX 1.0),
Linux 7.3.6-arch1-1, rustc/cargo 1.100.1, NASM 2.16.03, gcc 16.2.1;
все прогоны — живые ELF, AVX2/FMA не используются.

## 1. Что проверялось

| Условие безопасности | Где в коде | Вердикт |
|---|---|---|
| Каркас цикла: `let i INIT`, `while i < N`, `set i (i64.add i 1)` последним, `INIT/N` — чистые i64 без `i` | `try_vectorize` (начало), `is_i64_expr` | выполняется; иное → `unsupported_loop_form` |
| Адреса: `base + i*elem.size + inv`; `base` — `ptr`-имя; другие шаги/выражения не поддерживаются | `affine`, `LoopParser::parse_ops`, `validate_value` | выполняется (шаг строго `elem.size`; `affine` — `checked_*`, `i64.shl` 0..62) |
| Один скалярный тип на цикл (`f64` 4 ланки / `f32` 8 ланок) | `elem_for_mem_op`, `first_mem_op`, `validate_value` | выполняется |
| Нет вызовов, вложенных `while`, `ret`, внешних записей кроме редукции | `parse_ops` (`_ => None`, проверки `Set`) | выполняется; `find_acc_sets` ловит любые внешние float-записи |
| Происхождение указателей: параметры, переприсвоенные, `ptr.add` с неконстантой — `Unknown` | `pointer_origins`, `collect_pointer_facts`, `resolve_ptr*` | консервативно; `assigned` делает имя `Unknown` на всю функцию |
| Разные `alloc_aligned` не пересекаются | `independent_access`: `ai != bi => true` | выполняется: буфер на синтаксическое место (`id = span`), SPEC §7/§13.2.1; `inline` с `alloc_aligned` запрещён sema/не автоинлайнится |
| Одна аллокация, разные смещения: диапазоны всех итераций в пределах `[0,size]` и не пересекаются | `access_range` (i128, `first.min(last)`, `end <= size`) | выполняется только при константных `INIT/N/смещениях/размере`; иначе `false` → `possible_alias` |
| Одна аллокация, одинаковые база и смещение (`y[i]=…y[i]`) | `independent_access`: `same_base => ac==bc && same_opt_expr` | выполняется; по-элементная независимость итераций, порядок load/store внутри вектора сохраняется |
| Загрузки-инварианты (`coef 0`) и `ptr.add const` | `affine` (`coef 0 => res.is_some()`), `loads.push`, broadcast в точке использования | выполняется; до правки — F1 (загрузка в ветви) и F6 (hoist до цикла) |
| Аффинные смещения: `add/sub/mul/shl`, переполнение | `affine` (`checked_*`, `i64.mul` остатков) | выполняется; до правки — F4 (`i64.mul` двух инвариантов считался сложением) |
| Конверсии инвариантов без trap | `conv_arg_ok`, `is_nontrapping_i64_expr` | выполняется; до правки — F5 (hoist `i64.div/rem`) |
| store×store для разных имён/аллокаций | пара `store_offsets` в `try_vectorize` | выполняется (повторная запись в одну базу — отказ разбора) |
| `if`/маска: только float-сравнения, `i64.and/or/eq 0`, сравнение внутри ветви — `BranchPos` | `validate_mask`, `parse_ops` | проверено; до правки — см. F1/F2 |
| Порядок и семантика парсера и эмиттера (`emit_ops`) | `BodyOp::{LetTemp,SetTemp,Store,Reduce,IfMask}` | до правки расходились для условной редукции — см. F2; после правки — совпадают |
| Граница векторного цикла без переполнения `N-step` | guard `i64.ge N (i64::MIN + step)`; хвост — исходный `while` | выполняется (A36-04 закрыт этапом 37; `MIN/MAX`-регрессии в `e2e_stage31`) |
| Выравнивание | кодоген: `avx.load/store` → `vmovups` (unaligned) | условие не требуется; ошибка кратности шага отсекается в `affine` |
| Затенение имён/повторное объявление | sema (`E_SEMA_DUPLICATE_NAME`) | затенение запрещено — коллизий `__vec_<name>` нет |
| Сохранение `i`, числа итераций и хвоста | `stmts` в конце `try_vectorize` (`set i vid`, исходный `while`) | проверено по коду и тестами; `i` после цикла равно скалярному |
| Отключение под `--bounds-check` | `main`/`vectorize::Options` (пропуск не вызывается) | выполняется; тест `e2e_stage31::bounds_check_disables_vectorization` |

## 2. Подтверждённые дефекты

### F1 (P1). Спекулятивные загрузки в условных ветвях маскированной векторизации

* **Код:** `has_conditional_store` отсекал только `store` в `if`, но `load`
  в `then`/`else`/условии вложенного `if` допускался; `emit_ops` для `IfMask`
  исполняет операции ветви безусловно для всех ланок и лишь потом делает
  `avx.blendv_*`. Скалярный код исполняет загрузку только при истинной ветви.
* **Последствие:** чтение за границей буфера (или из невалидного адреса) для
  ланок с ложной маской. Подтверждено: `docs/repro/stage43/mask_load_speculation.sl`
  (N=100000, `b` — 64 байта в конце `.bss`, флаги `a` все нули):
  до правки `--diagnostics=json` давал `"status":"applied","reason":"applied_masked"`,
  исполнение — **SIGSEGV (139)**; с `--no-vec` — код **0** и вывод `0`.
* **Исправление:** `has_conditional_load` (`src/vectorize.rs:1482`) — отказ
  `ConditionalLoad` до разбора тела; загрузка в условии `if` верхнего уровня
  разрешена (её скаляр исполняет каждую итерацию). Новая причина
  `conditional_load` в `OptimizationReason::ALL`/SPEC §9.3; под `--bounds-check`
  по-прежнему всё скалярно.
* **Регрессии:** `tests/e2e_stage43.rs`:
  `conditional_load_is_rejected_as_unsafe_speculation` (индексная загрузка,
  инвариантная `load.f64 b 0`, загрузка в условии вложенного `if`),
  `masked_load_past_allocation_does_not_crash`; случай добавлен в
  `tests/e2e_stage35.rs` (`optimization_rejection_reasons_and_scalar_silence`,
  число стабильных причин 9 → 10).

### F2 (P1). Условная редукция с дополнительной операцией в ветви молча теряла обновление аккумулятора

* **Код:** `LoopParser::parse_ops`, ветка `Stmt::If`: проверка
  `if let Some(BodyOp::Reduce{..}) = then_ops.first()` срабатывала только когда
  `Reduce` — первый оператор ветви; `then` вида `(let (t f64) …) (set acc …)`
  пропускался. `emit_ops` в `IfMask` поддерживает только `then_ops.len()==1`
  и `Reduce` первым; в остальных случаях `acc_delta` (результат ветви)
  отбрасывался, в `vec_body` не попадало обновление аккумулятора.
* **Последствие:** потерянные слагаемые; `docs/repro/stage43/conditional_reduction.sl`
  (N=32, `--vec-reduce`): до правки `applied_reduction`, вывод
  `0.000000000000000`; `--no-vec` — `812.000000000000000` (ожидаемая сумма
  положительных `(k-3)*2`, k=4..31).
* **Исправление:** `src/vectorize.rs:1329` — если в `then` есть `Reduce`,
  требуется ровно один `Reduce`, `then_ops.len()==1`, пустой `else`,
  `depth==1`; иначе отказ `unsupported_expression`.
* **Регрессия:** `tests/e2e_stage43.rs::conditional_reduction_with_extra_ops_is_not_dropped`
  (вывод равен `--no-vec`, `ymm` в `.asm` нет).

## 2a. Дефекты пункта 2 (границы, хвосты, alignment, редукции, семантика)

### F3 (P1, семантика IEEE-754). Редукция теряла знак нуля `-0.0`

* **Код:** внутренние аккумуляторы редукции инициализировались `+0.0`
  (`float_zero(0.0)`), а маскированная редукция в неактивных ланках
  прибавляла `+0.0` (`avx.and(delta, mask)`). В IEEE-754 `+0.0 + (-0.0) =
  +0.0`, поэтому сумма всех `-0.0`, `INIT_ACC = -0.0` при нуле итераций/хвосте
  и маска без срабатываний давали `+0.0` вместо `-0.0`; `INIT_ACC = +0.0`
  тоже иногда получал лишний `+0`.
* **Репро:** `docs/repro/stage43/signed_zero_reduction.sl` (N=16, все
  слагаемые `-0.0`, `INIT_ACC=-0.0`): до правки `--vec-reduce` —
  `0x0000000000000000`, `--no-vec` — `0x8000000000000000`; маска `gt 0`
  на всех `-0.0` — та же ошибка.
* **Исправление:** аддитивная единица вектора — `-0.0` (`-0.0 + x == x`
  побитово для всех `x`, включая `±0.0`): `float_neg_zero` в `src/vectorize.rs`
  (для `f32` — `(f64.to_f32 -0.0)`, иначе низкие 32 бита f64-литерала дают
  `+0`), неактивные ланки маскированной редукции получают `-0.0` через
  `avx.blendv_*` вместо `avx.and`; `is_const_zero` в `src/codegen.rs` отличает
  `-0.0` (`to_bits()==0`) и больше не заменяет его на `vxorps` (+0).
* **Регрессии:** `tests/e2e_stage43_semantics.rs::reduction_signed_zero_and_reduce_add_identity`
  (обычная/маскированная/хвостовая/пустая редукция f64 и f32, `INIT_ACC=±0.0`,
  все `±0.0`/NaN/±inf, прямой `avx.reduce_add_pd/ps`).

### F4 (P1, кодоген адресов). `affine` превращал `i64.mul` двух инвариантов в сложение

* **Код:** `affine`, ветка `i64.mul`: при `ca == 0 && cb == 0` возвращал
  `combine_res(ra, rb, true)` — сложение остатков вместо умножения.
  `(i64.mul 4294967296 4294967296)` в смещении компилировался как
  `2 * 4294967296 = 8589934592` вместо `0 (mod 2^64)`, и векторный адрес
  уезжал далеко за буфер (SIGSEGV), тогда как скалярный код корректен.
* **Репро:** `docs/repro/stage43/affine_const_mul.sl` (N=4, смещение
  `i*8 + 2^32*2^32`): до правки векторная сборка падает SIGSEGV, скалярная
  печатает `7.0`.
* **Исправление:** ветка сохраняет `i64.mul` остатков (или `None` для нулевого
  множителя), не свёртывая его в другую операцию; переполнение коэффициента
  и `i64.shl` на 63 по-прежнему отказ `unsupported_expression`.
* **Регрессия:** `integer_conversions_and_affine_offsets` (сдвиги, внешнее
  смещение, перенос константы `2^32*2^32`, конверсии больших/отрицательных
  `i64`, округление f64/f32) + отказы `affine_coef_overflow`/`affine_shift63`.

### F5 (P1, семантика ловушек). Trap-конверсия выносилась до цикла/ветви

* **Код:** `conv_arg_ok` для `i64.to_f64`/`i64.to_f32` принимал любое
  `is_i64_expr`, включая `i64.div`/`i64.rem`; `vec_value` раскрывал конверсию
  в broadcast до цикла (`hoist_bcast`). При нуле итераций или ложной ветви
  маски скалярный код не исполнял `idiv`, а векторный падал SIGFPE (136).
* **Репро:** `docs/repro/stage43/trap_conversion_masked.sl` (ветвь `if v > 2.0`
  не срабатывает, внутри `i64.to_f64 (i64.div 1 0)`): до правки default —
  SIGFPE, `--no-vec` — код 0 и `0.0`; аналогично редукция с `N=0`.
* **Исправление:** `is_nontrapping_i64_expr` (исключает `i64.div`/`i64.rem`)
  в `conv_arg_ok`; такой цикл отвергается `unsupported_expression` и остаётся
  скалярным. Остальные инвариантные конверсии (включая большие/отрицательные
  `i64` и округление) по-прежнему векторизуются и проверены бит-точно.
* **Регрессия:** `trapping_conversion_is_not_hoisted`.

### F6 (P1, безопасность памяти). Инвариантная загрузка выносилась до цикла

* **Код:** `vec_value` при `coef == 0` делал `hoist_bcast(load...)`, то есть
  загрузка исполнялась безусловно до `while`. При `N <= INIT` или `N < step`
  скалярный код не читал этот адрес, а векторный читал (SIGSEGV на невалидном
  `ptr.add`; адрес за границей буфера — access, которого в скалярной
  семантике нет).
* **Репро:** `docs/repro/stage43/invariant_load_zero_iters.sl` (`N=0`,
  `ptr.add x 100000000000`, загрузка в теле): до правки default — SIGSEGV,
  `--no-vec` — код 0.
* **Исправление:** broadcast инвариантной загрузки строится в точке
  использования внутри векторного тела (`avx.broadcast_* (load...)`), поэтому
  исполняется только вместе с векторной итерацией; при положительном N вывод
  бит-точно совпадает со скаляром и сохраняется `vbroadcastsd`.
* **Регрессия:** `invariant_load_is_not_hoisted` (ноль итераций и рабочий
  положительный цикл).

## 3. Проверено и отклонено как не-дефект

* **Выравнивание:** `avx.load_pd/ps` и `avx.store_pd/ps` кодогенят `vmovups`
  (`src/codegen.rs:5023`, `5402`), невыровненные обращения архитектурно
  безопасны; выравнивание не является предусловием преобразования.
* **Затенение имён:** sema отвергает повторное объявление имени в функции
  (`E_SEMA_DUPLICATE_NAME`), поэтому коллизии `__vec_<имя>`/`__vec_acc_*`
  между ветвями невозможны; временные `__vec_` дополнительно зарезервированы
  (`e2e_stage31::reserved_vec_prefix_rejected`).
* **Guard `N - step`:** при `N < i64::MIN + step` ветка векторизации не
  исполняется; `MIN/MAX` и отрицательные `N` проверены
  `e2e_stage31::extreme_loop_bounds_match_no_vec`.
* **Разные `alloc_aligned`:** буфер создаётся на синтаксическое место вызова
  (SPEC §7, §13.2.1), автоинлайнинг функций с `alloc_aligned` не встраивает,
  явный `inline` с ним отвергается sema — ложного «разные id = одна память»
  нет.
* **Одинаковый адрес по итерациям (`y[i]=f(y[i])`):** при совпадающих базе и
  смещении запись и чтение одной ланки не создают меж-итерационной
  зависимости; векторный блок читает все 4/8 ланок до записи своих же ланок;
  порядок операций внутри блока совпадает с порядком в теле.
* **Переполнение аффинных смещений/размера диапазона:** `affine` использует
  `checked_add/sub/mul`, `access_range` считает в `i128` и требует
  `0 <= start` и `end <= size`; иначе консервативный отказ.

## 4. Остаточные риски (вне пунктов 1–4)

* `--vec-reduce` осознанно реассоциирует сложение: округление ненулевых сумм,
  а для смеси `+inf`/`-inf` или sNaN порядок может менять NaN/округление
  (в пределах IEEE-754); знак нуля, активный NaN и выбор маски теперь
  сохранены и покрыты тестами пункта 2. Точная битовая сверка редукции с
  эталоном возможна только без реассоциации.
* Differential `sldiff` L1–L6 (пункт 3) сравнивает шесть вариантов
  (`default`, `no-vec`, `no-inline`, `vec-reduce`, `no-vec-reduce`,
  `bounds-check`) на L6-программах с масками, редукциями, хвостами, алиасами
  и границами N; слагаемые редукций L6 выбираются точно представимыми,
  поэтому сравнение побитовое. Для произвольных float-сумм с реассоциацией
  общее правило допуска §13.3 семантическое — отдельного tolerance-компаратора
  в `sldiff` нет.
* Целочисленная векторизация и векторные конверсии float→int не реализованы
  намеренно (пункт 5 этапа 43); распознанные циклы получают коды
  `not_implemented_integer_elementwise` / `not_implemented_float_to_int`
  (пункт 4), а не тихо оптимизируются.

## 5. Проверка регрессий на старом и новом компиляторе

```bash
# старый компилятор 1949ccb + tests/e2e_stage43.rs
cargo test --test e2e_stage43
# 3 failed: conditional_load_indexed, masked_load_past_allocation,
#           conditional_reduction_with_extra_ops; 2 passed (инварианты диапазонов)
# новый компилятор, пункт 1
cargo test --test e2e_stage43        # 5 passed
# пункт 2: на старом e1d411a падают 4 из 9 (F3–F6), 5 инвариантов проходят
cargo test --test e2e_stage43_semantics
# 4 failed: reduction_signed_zero, trapping_conversion, invariant_load,
#           integer_conversions_and_affine_offsets; 5 passed
# пункт 4: на 3f0f163 оба теста падают (нет loop_span/category/новых кодов)
cargo test --test e2e_stage43_diag   # 2 failed на 3f0f163; 2 passed сейчас
# новый компилятор
cargo test (без DISPLAY, как в CI)   # 352 passed + 1 skip = 353 теста, 55 suites
python3 bench/vs_c/check.py --core 2 # все 7 бенчмарков в допуске, вывод совпал
```

Прогон `check.py` после правки: инструкции не изменились (b2 0.898×, b4 0.600×,
b5 0.668×, b6 0.601×, b7 0.846× к baseline этапа 42), выводы совпали.

## 6. Покрытие условий §8.1 SPEC тестами (пункт 2)

| Условие §8.1 | Тесты |
|---|---|
| Один скалярный тип на цикл `f64`/`f32`; не-float и смешанные типы не векторизуются | `e2e_stage31` (axpy_f64, scale_f32), `e2e_stage43_semantics` (granularity, unaligned, `spec_8_1_remaining_conditions`: nonfloat/mixed) |
| Локальные `let`/`set`/`store`; нет `while`/`ret`/вызовов | `e2e_stage31` (reject_call_in_body, reject_nested_if, reject_two_stores_same_base), `e2e_stage43_semantics::spec_8_1_remaining_conditions` (nested_while, ret_in_loop, non_ident_base) |
| Конверсии инвариантов; trap-аргумент `i64.div/rem` отвергается | `e2e_stage31` (invariant_conversions, invariant_conversions_f32), `e2e_stage43_semantics` (trapping_conversion_is_not_hoisted, integer_conversions_and_affine_offsets) |
| Арифметика `add/sub/mul/div` над загрузками/константами | `e2e_stage31` (axpy, multi_store), `e2e_stage32` (sum/dot), `e2e_stage43_semantics` (special_values, unaligned) |
| Аффинные адреса, сдвиги, переполнение коэффициента, невыровненные базы | `e2e_stage31` (multi_store_affine, reject_non_unit_stride), `e2e_stage43_semantics` (unaligned_bases_offsets_1_to_7, integer_conversions_and_affine_offsets, affine_coef_overflow/shift63) |
| `if`-маски: float-сравнения, `and/or`, инверсия `eq 0`, вложенный `if`, загрузка в условии верхнего уровня, запрет загрузок в ветвях, запрет условных `store` | `e2e_stage32` (masks_relu_clamp_nested_and_not, negative_patterns), `e2e_stage43` (conditional_load…), `e2e_stage43_semantics` (special_values_masks…, trapping_conversion…) |
| Условная редукция — только одиночный `Reduce` в `then` без `else` | `e2e_stage32` (masked_sum_f32_reduce, negative reduce_in_else), `e2e_stage43` (conditional_reduction_with_extra_ops…) |
| Независимость обращений (разные аллокации, непересекающиеся диапазоны, совпадающие база+смещение; иначе `possible_alias`) | `e2e_stage31` (reject_load_store_alias_*, reject_store_store_alias_*), `e2e_stage43` (disjoint/overlap/invariant) |
| Индукционная переменная только в условии/инкременте/адресах | `e2e_stage31` (reject_induction_var_as_value, extreme_loop_bounds) |
| Инвариантная загрузка не выносится до цикла; конверсии — только не-trap | `e2e_stage43_semantics` (invariant_load_is_not_hoisted, trapping_conversion_is_not_hoisted) |
| Guard `N ≥ MIN + step`, хвост `0..lanes-1` / `0..step-1`, итоговое `i` | `e2e_stage31` (tails_and_edge_lengths, extreme_loop_bounds), `e2e_stage43_semantics` (granularity_tails…, extreme_bounds…) |
| Редукции: знак нуля `INIT_ACC=±0.0`, NaN/±inf/±0, `reduce_add_*` | `e2e_stage43_semantics` (reduction_signed_zero…, special_values…), `e2e_stage32` (sum/dot, tails) |
| Запрет под `--no-vec`/`--bounds-check`; зарезервированный `__vec_` | `e2e_stage31` (bounds_check_disables_vectorization, reserved_vec_prefix_rejected), `e2e_stage32` (reduce_requires_flag…), `e2e_stage35` |

## 7. Пункт 4 — диагностика: категории, точный span, «не реализовано»

* `OptimizationCategory` (`src/vectorize.rs`): `applied`, `unsafe`,
  `unsupported`, `not_implemented`. Поле `category` добавлено в каждую JSON-
  заметку; старые 10 кодов `reason` сохранены, добавлены
  `not_implemented_integer_elementwise` и `not_implemented_float_to_int`.
* `OptimizationNote` теперь хранит `span` (точная позиция операции/выражения
  внутри цикла) и `loop_span` (позиция `while`); классификация отказа строится
  на `Reject { reason, span }`, который возвращают проверки каркаса,
  `validate_value`/`validate_mask`/`parse_ops` и алиас-анализ. Точные позиции
  проверены для всех 12 причин в `tests/e2e_stage43_diag.rs` (2 теста; на
  `3f0f163` падают оба).
* `--dump-spec`: `spec_version` 1, добавленное поле
  `optimization_categories` (4 значения) и 12 `optimization_reasons`;
  JSON-отчёт `schema_version` 1 с additive полями `loop_span`/`category`.
  Порядок ключей заметки: `function`, `span`, `loop_span`, `pass`, `status`,
  `reason`, `category` (старые подстроки `"status":"...","reason":"..."` не
  сломаны).
* `--vec-reduce`-редирекция `float_reassociation_disabled` отнесена к
  `unsafe` (меняет округление IEEE без явного флага); `external_accumulator`
  тоже `unsafe`. Float→int конверсия (`f64.to_i64`/`f32.to_i64`) даёт
  `not_implemented_float_to_int` со span самой конверсии; целочисленный
  элемент-wise цикл — `not_implemented_integer_elementwise` со span первого
  `load.i64`/`store.i64`.
* Проверка: `cargo test --test e2e_stage43_diag` — 2 passed; на worktree
  `3f0f163` — 2 failed; SPEC §9.1/§9.3/§10.1; примеры
  `docs/repro/stage43/diag_*.sl`.

## 8. Пункт 5 и закрытие этапа

* Ограничение «новые преобразования только после закрытия ошибок» соблюдено:
  реестр `OptimizationReason::ALL` содержит 12 причин, из них применённых
  ровно 3 (`applied_elementwise`, `applied_masked`, `applied_reduction` для
  `f64`/`f32`); новые причины этапа 43 — только отказы
  (`conditional_load`, `not_implemented_integer_elementwise`,
  `not_implemented_float_to_int`). Инвариант закреплён тестом
  `tests/e2e_stage43_diag.rs::point5_no_new_vectorization_kinds`.
* Новых типов/операций/кодогена в этапе 43 нет: `.asm` всех `examples/`,
  `projects/` и `bench/vs_c/b1–b7` на `d9810b1` побайтово совпал с `3f0f163`;
  целочисленные циклы и float→int остаются скалярными и диагностируются как
  `not_implemented_*`.
* Закрытие (HEAD `8e7f8a5`): `scripts/ci.sh` — `CI OK` (354 теста, 55 suites,
  40/40 сборок, ELF/ISA 0, детерминизм, `sldiff` L1–L6 `ok=4 fail=0`);
  `audit_concurrency` 130/130; `run_all.py` 226.1 с, `check.py` — 7/7
  бенчмарков в допуске, инструкции 1.000×, такты 1.004–1.024× к baseline;
  GitHub Actions run 50866231635 — success.
