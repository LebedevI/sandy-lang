# Примеры `docs/ai/examples/`

Исполняемые примеры для AI-агента. Единственный источник ожиданий —
[`manifest.json`](manifest.json): его читают `tests/e2e_stage53.rs` и шаг
«AI-документация и примеры» в `scripts/ci.sh`.

Правило: примеры НЕ собираются в этом каталоге (`.asm`/`.o`/ELF не
коммитятся); тест и CI копируют `.sl` во временный каталог и работают там.

## Корректные программы (`correct`)

| Файл | Что показывает | Ожидание |
|---|---|---|
| [`01_exit42.sl`](01_exit42.sl) | минимум: `_start` и `sys.exit` | код возврата 42 |
| [`02_loop_sum.sl`](02_loop_sum.sl) | `let`/`set`/`while`, `i64.lt`/`i64.add` | сумма 0..9 → код 45 |
| [`03_conversions.sl`](03_conversions.sl) | явные конверсии `f64.to_f32`/`f32.to_i64`/`i64.to_f64`/`f64.to_i64` | код 6 |
| [`04_memory.sl`](04_memory.sl) | `alloc_aligned 64 64`, `store.i64`/`load.i64` | код 42 |
| [`05_simd_vec8f.sl`](05_simd_vec8f.sl) | `vec8f`: `avx.broadcast_ss`, `avx.mul_ps`, `avx.store_ps`, `load.f32` | код 49 |
| [`06_syscalls.sl`](06_syscalls.sl) | `sys.write 1 "sandy\n" 6` и `sys.exit` | stdout `sandy\n`, код 0 |
| [`07_inline_fn.sl`](07_inline_fn.sl) | `(inline fn double ...)` и `(call double 21)` | код 42 |

Сценарий проверки: `sandyc --llm <file>` собирает ELF (JSON схемы 3,
`status: "ok"`), затем ELF запускается и сверяются `exit_code` и `stdout`.
Примеры `01`–`05`, `07` также проходят `--llm --verify --allow-exec`
(`status: "verified"`); `06_syscalls.sl` содержит `sys.write` — внешний
эффект, поэтому верификатор даёт `status: "nondeterministic"`,
`reason: "external_effect_operation"` (см. [`../verification.md`](../verification.md)).

## Некорректные программы (`invalid`)

Проверяются через `sandyc --llm --check <file>`: `status: "error"`, первый
код в `diagnostics[0].code` обязан совпасть с манифестом.

| Файл | Что показывает | Ожидаемый код |
|---|---|---|
| [`10_bad_syntax.sl`](10_bad_syntax.sl) | не закрыта функция `_start` | `E_PARSE_UNEXPECTED_TOKEN` |
| [`11_bad_type.sl`](11_bad_type.sl) | `i64.add` с `f64`-литералом (неявных приведений нет) | `E_SEMA_TYPE_MISMATCH` |
| [`12_bad_unknown_name.sl`](12_bad_unknown_name.sl) | переменная не объявлена | `E_SEMA_UNKNOWN_NAME` |
| [`13_bad_unknown_op.sl`](13_bad_unknown_op.sl) | опечатка в имени операции | `E_SEMA_UNKNOWN_OPERATION` |

Разбор всех кодов — [`../diagnostics.md`](../diagnostics.md).
