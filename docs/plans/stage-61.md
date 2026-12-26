# Этап 61. Глобальный аллокатор регистров (Linear Scan) вместо продвижения слотов

Статус: **заведён 26.12.2026; E61-01…E61-05 запланированы (не начаты)**.
Основание: замеры `bench/vs_c` (`b3_collatz`, блок `bench` в `STATUS.md`),
факты текущего кодогена (`CAP_SCHEDULE`, `promoted`, LIFO-скретч-пул),
нумерация по [`docs/architecture/multi-target-design.md`](../architecture/multi-target-design.md)
(этап 60 закреплён за ARM64/NEON — этот план получает номер 61).

## Цель

Заменить в `src/backend/x86_64/lower.rs` статическое продвижение слотов в
постоянные регистры (вес «число обращений × глубина цикла», переборный
`CAP_SCHEDULE`) и LIFO-скретч-пул выражений в `src/backend/x86_64/codegen.rs`
глобальным аллокатором регистров по интервалам жизни (Linear Scan) на уровне
типизированного IR.

## Исходное состояние (проверено 26.12.2026, `HEAD 7fe977e`)

* Дерево: отслеживаемые файлы чистые, неотслеживаемый `GG.md` (к этапу не
  относится). `STATUS.md` facts: `tests: 591` (530 интеграционных + 61 unit),
  `test_files: 67`, `src_files: 49`, `src_loc: 32647`, `projects: 16`,
  `examples: 6`, `benchmarks: 7`; `--dump-spec` 39 043 Б, sha256
  `65a9e3aa00c32795f8f83368c88abb501d554d626d4dc69f0b4fcbf346c2569e`.
* `b3_collatz`: в `_start` занято 7 GPR, но продвижение ограничено
  `int_max = 5` (первая строка `CAP_SCHEDULE (5, 10)`): 6-й слот живёт в
  кадре `[rbp-40]`, и в теле цикла это 2 обращения к памяти на итерацию
  (`mov [rbp-40], r8` в `__ir_bb_0_2`, `mov rsi, [rbp-40]` в `__ir_bb_0_4`).
  Медианы `STATUS.md` (блок `bench`): 799 861 851 инстр. / 717 586 463 такта
  против `c_O2_sb` 566 566 013 / 620 535 793 — 1,41× по инструкциям и 1,16×
  по тактам.
* `CAP_SCHEDULE` — переборный ретрай: при `E_CODEGEN scratch_exhausted`
  модуль эмитится заново с меньшими пределами; глубокое одиночное выражение
  (вложенные `i64.shl` ≥ 10) всё равно даёт фатальную ошибку
  (`tests/e2e_stage54.rs::too_deep_single_expression_reports_function_and_live`).
* Все 9 GPR пула caller-saved (`rax`, `rcx`, `rdx`, `rsi`, `rdi`, `r8`–`r11`),
  поэтому живые продвинутые слоты сохраняются/восстанавливаются push/pop вокруг
  каждого call/syscall/guard (`save_live_for_call`/`restore_live`);
  callee-saved (`rbx`, `r12`–`r15`) не используются вообще.
* Продвижение — сквозное на всю функцию (не «локальная промоция циклов»),
  поэтому регистр слота, мёртвого после цикла, простаивает до конца функции.
* Liveness/Live Intervals в `src/` отсутствуют — анализ пишется с нуля;
  `__rt_*` в `runtime.rs` callee-saved регистры не трогают (важно для
  размещения crosses_call-интервалов).

## Инварианты (не нарушать)

1. Никаких запрещённых инструкций Sandy Bridge (AVX2, FMA, BMI1/2, AVX-512,
   VAES); факты цели — только в `src/target/`, регистры — только в
   `src/backend/x86_64/` и `src/target/` (стражи `tests/e2e_stage55.rs`,
   `tests/e2e_stage56.rs::backend_boundary_guard`).
2. 100% детерминизм `.asm` и ELF: `BTreeMap`/`BTreeSet`, монотонные счётчики,
   никаких `HashMap`/`HashSet`; при равных ключах сортировка по `SlotId`.
3. Семантика неизменна: `sldiff` L1–L6 — 0 расхождений во всех 6 вариантах
   (`default`, `no-vec`, `no-inline`, `vec-reduce`, `no-vec-reduce`,
   `bounds-check`); вывод, коды возврата, trap-поведение — как у эталонной
   модели.
4. Регрессионный гейт: `python3 bench/vs_c/run_all.py`, затем
   `python3 bench/vs_c/check.py` (инструкции ≤ +3 %, такты ≤ +5 % к
   `baseline.json`); `baseline.json` в этом этапе не перезаписывать.
5. Не ослаблять и не удалять существующие проверки; обновлять golden-хэши
   (`.asm` и `--dump-spec`) только после того, как поведение подтверждено
   `sldiff` и тестами L1–L5; изменение `--dump-spec` (структура `registers`)
   оформляется осознанно: инкремент `spec_version` (4 → 5) и правка `SPEC.md`
   §10.
6. Спец-понижения сохраняются: `Rvalue::Select` (cmov/shr-чётность Коллатца),
   `Rvalue::MulAddConst` (lea), нулевые аккумуляторы, `defer_latch_increment`,
   IR-инлайн и IR-векторизация не меняются; `--no-vec`/`--no-inline`/
   `--vec-reduce` работают как раньше.

## Объём и порядок работ

### E61-01. Liveness и Live Intervals на IR

Статус: **запланирован**.

* Где: новый модуль `src/ir/liveness.rs` (подключить в `src/ir/mod.rs`);
  `RegClass` — в `src/target/mod.rs` (не в `ir`: это понятие цели; `ir`
  остаётся архитектурно-нейтральным).
* Что сделать:
  1. `ProgramPoint`: линейная нумерация в порядке обхода блоков (RPO из
     `src/ir/loops.rs`/CFG, тела естественных циклов непрерывны). Чётные
     номера — инструкции, нечётные — точки между ними; терминаторы блока
     (`Branch` cond, `Ret` value) получают позиции в конце блока. Операнды
     инструкции читаются ДО записи в `dst` (IR не SSA: слот может
     переопределяться — одна инструкция может и читать, и писать один слот).
  2. Для каждого блока — use/def множества (`BTreeSet<SlotId>`) и backward
     dataflow `live_in`/`live_out` до неподвижной точки.
  3. `LiveInterval` для каждого `Slot` (кроме `Ty::Void`/`Ty::Never`): сегменты
     `[start, end]` (у переопределяемого слота их несколько, с «дырами»),
     `use_positions`, `crosses_call: bool` (внутри интервала есть точка
     вызова/клоббера), вес для spill-эвристики с учётом глубины цикла. Класс
     регистра — физический: `Gpr` (`i64`/`u64`/`ptr`) либо `Xmm` (`f32`, `f64`,
     `vec4i`, `vec4f`, `vec8f`, `vec4d` — скалярные float и векторы делят один
     пул xmm/ymm; `Cls::Float` и `Cls::Vec` — один физический класс!).
     Точки вызова/клоббера: `Rvalue::Call`, `Rvalue::Spawn`, `Rvalue::Builtin`
     для `sys.*` (syscall разрушает `rcx`/`r11`/`rax`), `print.*`, `atomic.*`,
     `futex`, `mmap`/`munmap`-хелперы, а также guard `--bounds-check` при
     включённом `bounds_check`.
  4. Детерминированный дамп интервалов (сортировка по `SlotId`).
* Критерии приёмки:
  * Unit-тесты в `src/ir/liveness.rs`: линейный блок; ромб if/else; цикл
    while (продление интервала до конца обратной дуги); интервал через
    `Rvalue::Call` (`crosses_call = true`); переопределение слота (не-SSA);
    скалярный `f64` и `vec8f` попадают в один Xmm-класс; терминаторы
    (`Branch`/`Ret`) учитывают использования.

### E61-02. Регистровые пулы, ABI-ограничения и списки клобберов

Статус: **запланирован**.

* Где: `src/target/mod.rs`, `src/target/sandybridge.rs`,
  `src/backend/x86_64/abi.rs`, `src/spec.rs` (`--dump-spec`).
* Что сделать:
  1. GPR: 9 caller-saved (`rax`, `rcx`, `rdx`, `rsi`, `rdi`, `r8`–`r11`) +
     5 callee-saved (`rbx`, `r12`–`r15`); `rsp`/`rbp` не аллоцируются.
     Скретч-резерв — 2 caller-saved: `rcx` (`cl` для переменных сдвигов и
     клоббер syscall) и `r11` (клоббер syscall, временный регистр
     параллельных пересылок). Итого аллоцируемых GPR: 7 caller-saved (`rax`,
     `rdx`, `rsi`, `rdi`, `r8`, `r9`, `r10`) + 5 callee-saved (`rbx`,
     `r12`–`r15`) = 12.
  2. XMM/YMM (16, все caller-saved по System V AMD64): 2 скретч (`xmm14`,
     `xmm15`) → 14 аллоцируемых; `f32`/`f64` и `vec*` используют один пул.
  3. В `TargetDescription::Registers` — явные списки (`caller_saved`,
     `callee_saved`, `scratch`; `vec_scratch`) и формы имён 8/16/32/64 для
     новых регистров (`ebx`, `r12d`…, `bx`…, `bl`, `r12b`…). Рассмотреть
     замену плоских массивов `INT_POOL`/`INT_POOL32/16/8` индексом `PhysReg`,
     чтобы не рассинхронизировать ширины; `gpr_pool = 14` (все, кроме `rsp`/
     `rbp`), `vec_pool = 16`. Обновить unit-тест
     `pools_match_registers_field` и `tests/e2e_stage55.rs` (строки 161,
     169–180), `docs/spec/target-sandybridge.md`, `SPEC.md` §8,
     `docs/spec/platform-linux-x86_64.md` §3; решить инкремент
     `spec_version` (по умолчанию — 5).
  4. В `abi.rs` описать ограничения инструкций (fixed register constraints):
     аргументы `Call` — `rdi`, `rsi`, `rdx`, `rcx`, `r8`, `r9` (int) и
     `xmm0`–`xmm7` (float/vec), возврат — `rax`/`xmm0`; `idiv`/`div` — пара
     `rdx:rax`; переменный сдвиг — `cl`; атомарные lock-операции — без
     фиксированных регистров; syscall — аргументы `rdi`, `rsi`, `rdx`, `r10`,
     `r8`, `r9`, возврат `rax`, клоббер `rcx`/`r11`; `Spawn` (clone) — `rdi`,
     `rsi`, `rdx`, `r10`, `r8`, `rax`, клоббер `rcx`/`r11`.
  5. Клобберы рантайм-хелперов: сейчас `__rt_*` в `runtime.rs` не трогают
     callee-saved (проверено grep) — закрепить это отдельным тестом-стражем;
     на первом шаге консервативно считать, что любой вызов хелпера/guard/
     `print.*` затирает ВСЕ caller-saved GPR и ВСЕ XMM/YMM; таблицу точных
     клобберов по хелперам — только если замер покажет выигрыш (например,
     целочисленные хелперы не трогают XMM).
* Критерии приёмки:
  * Проходит страж `tests/e2e_stage55.rs` (обновлённый на новые константы;
    литералы цели — только в `src/target/`).
  * Тест-страж: `runtime.rs` не использует `rbx`/`r12`–`r15`.
  * `--dump-spec` собирается, JSON-поля `registers` согласованы с `target`.

### E61-03. Алгоритм Linear Scan со spill и hole-aware интервалами

Статус: **запланирован**.

* Где: новый модуль `src/backend/x86_64/regalloc.rs`.
* Что сделать:
  1. Отдельные проходы для Gpr и Xmm/Ymm; интервалы сортируются по `start`
     (при равенстве — по `SlotId`). Поддержка «дыр» (IR не SSA): списки
     active/inactive; пересечение сегментов проверяется с учётом дыр (это
     расширение Poletto–Sarkar, а не «классический» LS без дыр — зафиксировать
     в комментарии модуля).
  2. `crosses_call`: приоритет callee-saved GPR (`rbx`, `r12`–`r15`). Если
     callee-saved не хватило — интервал НЕ «спасается» save/restore вокруг
     call, а спиливается в стековый слот на весь участок пересечения вызова
     (интервал разрезается в точке вызова: caller-saved регистр на этой
     позиции запрещён). Прежний механизм `save_live_for_call` вокруг каждого
     call/syscall/spawn — удалить (именно он даёт лишние push/pop в цикле с
     вызовами). XMM/YMM все caller-saved → любой вектор/float, живой через
     вызов, уходит в слот кадра (рематериализация — вне объёма).
  3. Spill-эвристика: вытеснять интервал с наибольшим `end` / наименьшим весом
     использований с учётом глубины цикла. Размер слота по типу: `i64`/`u64`/
     `ptr`/`f64`/`f32` — 8 Б, `vec4i`/`vec4f` — 16 Б, `vec8f`/`vec4d` — 32 Б.
     Выравнивание: 16 Б (кадр кратен 16); 32-байтные векторы хранить/читать
     через невыровненные `vmovups`/`vmovdqu` (как сегодня), либо выравнивать
     `rbp`/`rsp` по 32 в прологе — выбрать одно и зафиксировать.
  4. Фиксированные ограничения и параллельные пересылки: копии
     (`Rvalue::Copy`, аргументы call, результаты) коалесцируются (`dst` и `src`
     в одном регистре, если интервалы не пересекаются); для набора
     фиксированных регистров (`idiv` `rdx:rax`, сдвиг `cl`, аргументы call,
     возврат) — разрешение параллельных пересылок через 2 скретч-регистра
     класса; константы материализуются прямо в целевой регистр аргумента.
  5. Результат — `RegAllocMap`: для каждой инструкции — расположение
     операндов/`dst`: `Reg(PhysReg)` | `Frame(offset)`; список использованных
     callee-saved (для пролога/эпилога); размер кадра (кратно 16); список
     spill-слотов; детерминированный ASCII-дамп для тестов и `-v`.
* Критерии приёмки:
  * Unit-тесты в `regalloc.rs`: >15 живых целых (корректный spill/reload);
    вызов внутри цикла (callee-saved для `crosses_call`, spill для избытка);
    16+ живых `vec8f` (спилы без потерь); интервал с дырой; переопределение
    слота; live `rax`/`rdx` вокруг `idiv`; переменный сдвиг с занятым `cl`;
    коалесцирование Copy; детерминизм (два прогона — один дамп).

### E61-04. Перевод `lower.rs`/`codegen.rs` на `RegAllocMap`, удаление старого механизма

Статус: **запланирован**.

* Где: `src/backend/x86_64/lower.rs`, `src/backend/x86_64/codegen.rs`.
* Что сделать:
  1. Разделить на два коммита для бисектируемости:
     (a) новый эмиттер инструкций по `RegAllocMap` (операнды — из
     `RegAllocMap`, spilled — через скретч с reload после чтения и store после
     записи), пролог/эпилог: push только реально использованных callee-saved,
     число push-ов приводится к чётному (добивка или резерв в кадре), чтобы
     `rsp % 16 == 0` перед каждым `call`; `sub rsp, frame` (кратно 16).
     Переключение на новый путь — в этом же коммите; старый код ещё не
     удалён;
     (b) удаление старого: `CAP_SCHEDULE` и цикл повторной эмиссии,
     `promoted`/`promoted_slots`, LIFO-скретч-пул (`alloc_or`/`free` и
     `debug_assert` «стековый порядок»), `save_live_for_call`/`restore_live`,
     `spill_reg`/`spill_named` там, где они больше не нужны.
  2. Сохранить спец-понижения: `Rvalue::Select` → cmov/shr-чётность,
     `MulAddConst` → lea, нулевые аккумуляторы; свёртка одноразовых временных
     слотов (fold) больше не нужна — её роль берут аллокация и коалесцирование
     Copy; если замер покажет лишние `mov` на горячем пути — вернуть точечный
     peephole по факту замера, а не заранее.
  3. Клоббер-точки: syscall/`print.*`/guard `--bounds-check`/atomic/futex/
     mmap-хелперы/вызовы — по списку E61-01/E61-02; guard обязан использовать
     только скретч-регистры (как сейчас `rdi`/`rsi` push/pop — переписать на
     скретч, чтобы не задевать аллоцированные регистры; `--bounds-check` не
     должен портить живые значения).
  4. Решить судьбу `E_CODEGEN`/`scratch_exhausted`: при глобальной аллокации
     исчерпание пула одним выражением невозможно — reason и тест
     `tests/e2e_stage54.rs::too_deep_single_expression_reports_function_and_live`
     (и упоминания в `SPEC.md` §9.2, `tests/e2e_stage49.rs:426`,
     `diagnostic.rs`) заменить на позитивный тест «глубокое выражение
     компилируется и совпадает с моделью»; если каталог кодов менять в этом
     этапе не хочется — оставить reason в каталоге с пометкой «не выдаётся» и
     отдельным решением. По умолчанию — удалить, обновив `SPEC.md` §9.2 и
     `--dump-spec` (`spec_version` уже инкрементируется в E61-02).
  5. Обновить тесты, привязанные к старому механизму (не удалять, а переписать
     на поведение): `tests/e2e_stage55.rs` (`gpr_pool`, `SPEC_BYTES`/
     `SPEC_SHA256`), `tests/e2e_stage56.rs` `asm_baseline_unchanged`,
     `tests/e2e_stage58.rs` `cli_asm_and_spec_baseline_unchanged` и
     `ir_lowering_asm_golden_and_deterministic`, `tests/e2e_stage38.rs`
     `atomic_guards_keep_pool_registers_in_dense_functions`, `tests/e2e_stage3.rs`
     `nested_vector_expr_stays_in_registers`, `tests/e2e_stage54.rs`
     (спил/liveness-тесты).
* Критерии приёмки:
  * `env -u DISPLAY cargo test` — 100% зелёный (число тестов брать из блока
    `facts` `STATUS.md`, не хардкодить; счётчики обновить через
    `python3 scripts/status.py --write`).
  * `scripts/diff-fuzz.sh` для каждого L1–L6: 150 seed-ов × 6 вариантов —
    0 расхождений (запуск: `scripts/diff-fuzz.sh L 150 1` для L=1..6).
  * Все 22 программы `projects/` и `examples/` (16 + 6) собираются и
    исполняются в `default` и `--bounds-check`, вывод/код возврата совпадают с
    моделью.
  * `scripts/ci.sh` — `CI OK`.

### E61-05. Бенчмаркинг, детерминизм и синхронизация CI/документации

Статус: **запланирован**.

* Где: `bench/vs_c/`, `scripts/ci.sh`, `SPEC.md` §8 и §10,
  `docs/spec/target-sandybridge.md`, `docs/spec/platform-linux-x86_64.md`,
  `STATUS.md`, `docs/results.md`, `docs/plans/README.md`, `docs/ai/*`
  (`scripts/ai-docs.py`).
* Что сделать:
  1. `python3 bench/vs_c/run_all.py`, затем `python3 bench/vs_c/check.py`
     (гейт: инструкции ≤ +3 %, такты ≤ +5 % к `baseline.json`; baseline не
     перезаписывать). Ожидание: `b3_collatz` теряет 2 обращения к памяти на
     итерацию (было 799 861 851 инстр. / 717 586 463 такта; фактические числа
     после изменения обязательны — без заранее заданного порога); паритет
     1.00× с gcc — желаемая цель, а не критерий приёмки; `b1`, `b2`, `b4`–`b7`
     — без регрессий.
  2. `scripts/check-determinism.sh` (побайтовое совпадение `.asm` и ELF двух
     прогонов) и `scripts/check-elf.py` (статические EXEC, 0 запрещённых
     инструкций).
  3. Документация: `SPEC.md` §8 (ABI: пулы, caller/callee, клобберы syscall,
     контракт аллокатора), §10 (`--dump-spec` `registers`, `spec_version`),
     `docs/spec/target-sandybridge.md` (регистровый аллокатор Linear Scan,
     таблица пулов), `docs/spec/platform-linux-x86_64.md` §3 (caller/
     callee-saved, syscall `rcx`/`r11`), `docs/ai/language-spec.json`/
     `capabilities.json` (`python3 scripts/ai-docs.py --write`), `STATUS.md`
     (`python3 scripts/status.py --write`), `docs/results.md` (числа
     до/после), `docs/plans/README.md`.
  4. Зафиксировать run GitHub Actions после пуша.
* Критерии приёмки:
  * Полный проход `scripts/ci.sh` без ошибок (включая `status.py --check` и
    `ai-docs.py --check`).
  * `check.py` зелёный; числа замеров внесены в `docs/results.md`.

## Границы этапа (сознательно не делаем)

Удаление frame pointer (`rbp`), инструкционный планировщик, рематериализация
значений, spill-to-memory-операнды, перевод IR в SSA/SSI, графовая раскраска,
ARM64/NEON (этап 60).

## Риски и решения

* Риск регрессий на векторизованных `b4`–`b7`: аллокатор XMM запускается
  отдельным проходом, `crosses_call` для векторов — spill в слот кадра; замер
  `check.py` после каждого подэтапа с кодогеном (E61-03/E61-04).
* Риск потерять спец-паттерны (`b3_collatz` чётность, `MulAddConst`): они
  вынесены отдельным пунктом E61-04 и покрыты `sldiff` L6 и `b3`.
* Риск сломать `--bounds-check` (guard вызывает хелпер и использует регистры):
  guard отнесён к клоббер-точкам и переписывается на скретч-регистры.
* Бисектируемость: E61-04 разделён на (a) ввод нового эмиттера и (b) удаление
  старого — откат одного коммита возвращает прежний кодоген.
* Обновление golden-хэшей и `--dump-spec` — только после подтверждения
  семантики (`sldiff`/модель), с записью новых размеров/sha в
  `docs/results.md`.

## Критерии приёмки

1. `env -u DISPLAY cargo test` — 100% зелёный; `scripts/ci.sh` — `CI OK`.
2. `sldiff` L1–L6: 150 seed-ов × 6 вариантов, 0 расхождений; все 22
   программы `projects/`/`examples/` в `default` и `--bounds-check`.
3. `bench/vs_c/check.py` зелёный; `b3_collatz` без обращений к кадру в теле
   цикла; числа замеров — в `docs/results.md`.
4. `scripts/check-determinism.sh` и `scripts/check-elf.py` чистые.
5. Документация (`SPEC.md`, `docs/spec/*`, `docs/ai/*`, `STATUS.md`,
   `docs/plans/README.md`, `docs/results.md`) согласована со счётчиками и
   `--dump-spec`; GitHub Actions на `master` зелёный.

## Открытые решения (согласовать до старта)

1. Номер этапа: 61 (по умолчанию, этап 60 закреплён за ARM64 в RFC) — или 60,
   если ARM64 снимается с очереди и ROADMAP правится.
2. Удалять ли `E_CODEGEN`/`scratch_exhausted` из каталога диагностик (по
   умолчанию — да) и инкремент `spec_version` 4 → 5.
3. Выравнивание 32-байтных слотов: невыровненные `vmovups` (как сейчас) или
   `rbp`/`rsp` по 32.
4. Судьба свёртки временных слотов: полагаться на коалесцирование Copy;
   вернуть точечный peephole только по замеру.

## Результат этапа (заполняется по факту)

Заполняется по мере закрытия E61-01…E61-05: что сделано, фактические числа
замеров, число тестов, sha256 `--dump-spec` и `.asm`, статусы CI/run.
