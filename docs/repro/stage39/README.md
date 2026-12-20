# Каталог репро этапа 39 (эталонная модель и differential testing)

Сюда `sldiff` по умолчанию сохраняет каждый failing case (флаг
`--repro-dir`, по умолчанию `docs/repro/stage39`):

| Файл | Что внутри |
|---|---|
| `seed-<S>-L<L>.sl` | исходник, сгенерированный `slgen` для seed `S` уровня `L` |
| `seed-<S>-L<L>.report.txt` | seed, уровень, компилятор, список расхождений, путь к минимуму, `minimized_lines: original N -> M`, `problems_minimized:` |
| `seed-<S>-L<L>.min.sl` | минимизированный failing case (удалены целые функции кроме `_start` и строки; свойство «стенд видит расхождение» сохранено) |

Минимизация (ddmin по строкам после удаления верхнеуровневых функций) —
`src/bin/sldiff.rs::minimize_source`. Если в минимуме появляется ошибка
лексera/парсера/sema, такой кандидат отвергается: свойство сохраняется
только на корректных программах.

## Записи

| Файл | Уровень | Дефект | Статус |
|---|---|---|---|
| [`inline-alloc-buffer.sl`](inline-alloc-buffer.sl), [`inline-alloc-buffer.report.txt`](inline-alloc-buffer.report.txt) | L3 | автоинлайнинг функции с `alloc_aligned` размножал статический буфер (default `42 0` против `--no-inline` `42 42`) | исправлен; регрессия `inline_does_not_duplicate_static_buffers` |
| `slgen --seed 140 --level 2` (воспроизводится генератором) | L2 | прижатые `__inl_*`-временные исчерпывали пул скретч-регистров на 7 вызовах малой функции | исправлен в пункте 3; регрессии `inline_calls_do_not_exhaust_register_pool`, `inline_temp_live_across_branch_is_preserved` |

Mutation-проверка пункта 3 (компилятор до этапа 37, `da26211`, 24 seed-а на
уровень: 2/24 L1 и 2/24 L2 расхождений, A36-01) и прогоны 150 seed-ов ×
5 уровней × 5 вариантов без расхождений описаны в
[`docs/results.md`](../../results.md).
