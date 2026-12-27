# Руководство по генерации программ

Рецепты и типовые ошибки. Все примеры — реальные файлы [`examples/`](examples/README.md)
(корректные и некорректные), они собираются и запускаются в CI и
`tests/e2e_stage53.rs`. Полный список операций с сигнатурами — в
[`language-spec.json`](language-spec.json) (`operations`) и `SPEC.md` §6.

## Минимальная программа

[`examples/01_exit42.sl`](examples/01_exit42.sl):

```lisp
(fn _start () void
  (sys.exit 42))
```

Точка входа — `(fn _start () void ...)`, без параметров; код возврата
процесса — младшие 8 бит аргумента `sys.exit`.

## Цикл и условие

[`examples/02_loop_sum.sl`](examples/02_loop_sum.sl) — сумма 0..9:

```lisp
(fn _start () void
  (let (i i64) 0)
  (let (sum i64) 0)
  (while (i64.lt i 10)
    (set sum (i64.add sum i))
    (set i (i64.add i 1)))
  (sys.exit sum))
```

Правила: условие строго `i64`; инкремент — `(set i (i64.add i 1))`;
альтернатива `if` пишется только как `(else ...)`; пустой `then` недопустим
(ставьте `(else (set x x))`). **Ловушка:** `(if c a b)` — не if-else: все
формы до `(else ...)` входят в `then`, поэтому `b` выполнится при истинном
`c`; правильно `(if c a (else b))`, пустая ветка `then` — `(if c (else ...))`
(`SPEC.md` §4, `AGENTS.md` §4). Имя переменной уникально в видимой области:
повтор в одном блоке и затенение запрещены; одинаковые имена в ветках
`then`/`else` одного `if` допустимы (привязки независимы).

## Импорт файлов

`(import "относительный/путь.sl")` подключает другой файл в общий модуль:

```lisp
; main.sl
(import "lib.sl")

(fn _start () void
  (sys.exit (call addN 5)))
```

Путь разрешается относительно каталога файла с директивой; абсолютные пути
запрещены. Вложенные импорты поддерживаются, один и тот же файл (по
каноническому пути) включается один раз, цикл — `E_IO` (`details.reason =
"cycle"`, `path`, `chain`), отсутствие — `reason = "not_found"`. Функции и
константы импорта — часть того же модуля: дубликат имени —
`E_SEMA_DUPLICATE_NAME`, диагностики из импортированного файла несут
`details.origin_file`. `--context` на файле с импортом проверяет общий модуль,
но описывает в `source` только файл входа.

## Константы

`(const ИМЯ литерал)` объявляет целочисленную константу верхнего уровня:

```lisp
(const N 10)
(const SZ 8192)
(const OFF 256)

(fn _start () void
  (let (buf ptr) (alloc_aligned SZ 64))
  (store.i64 buf OFF N)
  (sys.exit (load.i64 buf OFF)))   ; 10
```

Значение — только целочисленный литерал (включая отрицательные), без
выражений и ссылок на другие `const`: `(const N (+ 1 2))` — ошибка
`E_PARSE_UNEXPECTED_TOKEN` (`expected: int_literal`). `const` разрешён только
на верхнем уровне; имя не может совпадать с функцией, другой константой,
параметром или локальной переменной (`E_SEMA_DUPLICATE_NAME`, `name`,
`first_line`, `first_column`). Подстановка выполняется до sema, поэтому
константы работают в аргументах `alloc_aligned`, смещениях `load.*`/`store.*`,
сдвигах и условиях `if`/`while`.

## Конверсии типов (неявных приведений нет)

[`examples/03_conversions.sl`](examples/03_conversions.sl):

```lisp
(fn _start () void
  (let (a f64) 3.75)
  (let (b f32) (f64.to_f32 a))
  (let (c i64) (f32.to_i64 b))
  (let (d f64) (i64.to_f64 c))
  (let (e i64) (f64.to_i64 d))
  (sys.exit (i64.add c e)))   ; 3 + 3 = 6
```

* `f32`/`f64` и `i64`/`u64` — разные типы; конверсия только явной операцией
  (`SPEC.md` §6.3): `i64.to_f64`, `i64.to_f32`, `f64.to_f32`, `f32.to_f64`,
  `f32.to_i64`, `f64.to_i64`.
* Вещественный литерал без суффикса — `f64` (`1.5`), с суффиксом `f32`
  (`0.5f32`, `-0.25f32`, `1e-3f32`) — `f32` с точными битами; смешение
  типов — ошибка. `(i64.to_f32 1)` — корректен,
  `(f64.to_f32 0.5)` — корректен, передать `0.5` в `avx.broadcast_ss`
  напрямую нельзя (нужен `f32`).
* `f32.to_i64`/`f64.to_i64` — усечение к нулю; на `NaN`/вне диапазона `i64`
  результат `i64::MIN` (как `cvttsd2si`), это не ошибка.

## Память

[`examples/04_memory.sl`](examples/04_memory.sl):

```lisp
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.i64 p 0 40)
  (store.i64 p 8 2)
  (let (x i64) (load.i64 p 0))
  (let (y i64) (load.i64 p 8))
  (sys.exit (i64.add x y)))   ; 42
```

* `(alloc_aligned size align)` — статический буфер в `.bss`: оба аргумента —
  целые константы > 0, `size >= align`, `align` — степень двойки.
  Адрес буфера кратен 64 при `align = 64`.
* Доступ — `load.*`/`store.*` побайтовым смещением; сложные адреса собирайте
  через `(ptr.add p off)` (указательной арифметики в языке нет).
* В воркере `alloc_aligned` — один общий буфер на все потоки (не копия на
  поток): считайте свой срез `ws = base + tid * stride` (для горячих слотов
  `stride ≥ 64` Б), `tid` передавайте аргументом/дескриптором, стек ≥ 64 КБ
  на поток; futex-барьер — `wait_ne`/`wake_all` из `lib/std.sl` (см.
  `SPEC.md` §7, §14, `AGENTS.md` §4).
* Динамическая память — `sys.mmap`/`sys.munmap`; файлы — `sys.open`/
  `sys.read`/`sys.write`/`sys.close` (`SPEC.md` §6.9, §6.14).
* `--bounds-check` проверяет каждый доступ (нарушение → `PANIC`, код 101), но
  это диагностический режим и он замедляет код.

## SIMD (`vec8f`, AVX 1.0)

[`examples/05_simd_vec8f.sl`](examples/05_simd_vec8f.sl):

```lisp
(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (let (v vec8f) (avx.broadcast_ss (i64.to_f32 7)))
  (let (w vec8f) (avx.mul_ps v v))
  (avx.store_ps p 0 w)
  (let (r f32) (load.f32 p 0))
  (sys.exit (f32.to_i64 r)))   ; 49
```

* `vec8f`/`vec4d` — 256-бит только для float/double; для целочисленных
  векторов есть только `vec4i` (XMM, 128-бит).
* Запрещены AVX2-инструкции: 256-битные целые `vpaddd vpmulld` и
  `vbroadcastss ymm, xmm` (broadcast на Sandy Bridge — только из памяти;
  компилятор сам кладёт скаляр в слот).
* Загрузка/запись — `avx.load_ps`/`avx.store_ps` (и `_pd` для `vec4d`),
  `sse.load_*`/`sse.store_*` для XMM-векторов; переносимые `vec.load`/
  `vec.store`/`vec.splat`/`vec.add`/`vec.mul` сами выбирают слой по цели.
* Внимание к `avx.blendv_ps`: `(avx.blendv_ps a b m)` = `m ? b : a`.
* Редукции сумм — `avx.hadd_ps` (дублирует суммы: `hadd(v,v)` даёт
  `[s, s, s, s]`), либо авторедукция цикла с `--vec-reduce`.

## Системные вызовы

[`examples/06_syscalls.sl`](examples/06_syscalls.sl) — вывод в stdout:

```lisp
(fn _start () void
  (sys.write 1 "sandy\n" 6)
  (sys.exit 0))
```

* Строковый литерал — `ptr` в `.rodata` (UTF-8, с завершающим `\0`), длина
  литерала в байтах считается вручную (для `print.str` — компилятором).
* `print.str "..."` не добавляет перевод строки; `print.i64`/`print.f64` —
  добавляют. `sys.write 2 buf len` — stderr.
* `sys.argv`/`sys.argc` — только после проверки `argc` (иначе `--bounds-check`
  даст `PANIC`); `sys.exit` в воркере завершает весь процесс.
* Сетевые/файловые/атомарные вызовы — `SPEC.md` §6.9, §6.14 и
  [`docs/spec/platform-linux-x86_64.md`](../spec/platform-linux-x86_64.md).

## Встраиваемые функции

[`examples/07_inline_fn.sl`](examples/07_inline_fn.sl):

```lisp
(inline fn double ((x i64)) i64
  (ret (i64.add x x)))

(fn _start () void
  (let (v i64) (call double 21))
  (sys.exit v))
```

Один `ret` последним оператором, без рекурсии, `alloc_aligned` и
`thread.spawn`; вызов в условии `while` запрещён; тело разворачивается в
месте вызова (дублирование кода; ограничения на число живых значений нет —
глобальный аллокатор регистров спиливает лишнее в слоты кадра).

## Типовые ошибки и как их читать

| Пример | Код | Что делать |
|---|---|---|
| [`10_bad_syntax.sl`](examples/10_bad_syntax.sl) | `E_PARSE_UNEXPECTED_TOKEN` | проверить баланс скобок и форму; альтернатива — только `(else ...)`; смотрите `span` и `details.expected`/`found` |
| [`11_bad_type.sl`](examples/11_bad_type.sl) | `E_SEMA_TYPE_MISMATCH` | добавить явную конверсию (`i64.to_f64` и т. п.); смотрите `details.expected`/`actual`/`operation` |
| [`12_bad_unknown_name.sl`](examples/12_bad_unknown_name.sl) | `E_SEMA_UNKNOWN_NAME` | объявить переменную `let` до использования (или проверить область видимости); `details.did_you_mean` |
| [`13_bad_unknown_op.sl`](examples/13_bad_unknown_op.sl) | `E_SEMA_UNKNOWN_OPERATION` | сверить имя и сигнатуру с `operations` в [`language-spec.json`](language-spec.json) |

Частые грабли:

* Внутренняя ошибка кодогенерации (например, нарушение инварианта IR) не
  входит в каталог кодов диагностик; смотрите `details.reason` в JSON-диагностике.
  Глубокие вложенные выражения поддерживаются: глобальный аллокатор раскладывает
  их в отдельные инструкции.
* `E_SEMA_DUPLICATE_NAME` — повторное объявление в том же блоке или
  затенение видимой переменной/параметра; переименуйте (`details.first_line`,
  `first_column` указывают первое объявление). В разных ветках `if`
  одинаковые имена допустимы.
* `E_SEMA_INVALID_CONTROL_FLOW` — код после `ret`/`sys.exit` или
  расходящейся ветви.
* `E_SEMA_INVALID_INLINE` — нарушение правил `inline fn` (см. выше).
* Ошибка в первом `check` может дать каскад: исправляйте первую диагностику
  и повторяйте `--llm --check`, пока `status` не станет `"ok"`.
* Сборка упала с `E_TOOL_NOT_FOUND` — нет `nasm`/`ld` в `PATH` или
  `SANDY_NASM`/`SANDY_LD`; `E_TOOL_FAILED` — смотрите `message` инструмента.

Чек-лист перед сборкой: `--llm --check` → `status: "ok"`; `--llm` →
`status: "ok"`; запуск ELF сверен с ожиданием; затем `--llm --verify`.
