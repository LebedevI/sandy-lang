# Этап 58. Typed IR и перенос оптимизаций

Статус: **закрыт 25.12.2026 (E58-01…E58-07)**.
Основание:
[`docs/architecture/multi-target-design.md`](../architecture/multi-target-design.md)
(§3, этап 58), `docs/plans/stage-55.md` (`src/target/`), `docs/plans/stage-56.md`
(граница `backend/x86_64`), `docs/plans/stage-57.md` (`--opt-report`).

## Цель

Оптимизации и автовекторизация перестают зависеть от AST и x86-имён: между
frontend и backend появляется типизированное промежуточное представление
`src/ir/` с явным присваиванием (без SSA, чтобы не менять семантику порядка
вычислений и trap-поведения). Старый путь `AST → codegen` живёт рядом и
остаётся путём по умолчанию до выполнения критериев переключения (E58-07).

Этап разбит на подэтапы; каждый — отдельный коммит с зелёным CI и без
изменения поведения существующих сборок (`.asm`/ELF/`--dump-spec`/CLI байт в
байт), кроме `--ir`-пути, который появляется на E58-02 как явный флаг.

## Исходное состояние (проверено 25.12.2026, `HEAD a825861`)

* Дерево: отслеживаемые файлы чистые, неотслеживаемый `GG.md` (текст задания,
  к этапу не относится).
* `src` — 34 файла, 23 314 строки (`STATUS.md`: `src_files: 34`,
  `src_loc: 23314`, `tests: 454`, `test_files: 61`; 454 теста / 67 suites на
  этапе 57, `CI OK`).
* `--dump-spec` (схема 3): 37 389 Б, sha256
  `89ee73d81d351b1c47eef4c23561696eadcae0cb53751a22b0bdf237fcf68023`.
* `.asm` baseline: 29 исходников (`examples/*.sl`, `projects/*/*.sl`,
  `bench/vs_c/b*.sl`), собранных `sandyc -S` в копиях каталога:
  сводный sha256 листинга `e3c7e63b6c71273f2cd753ad15cb8d5fba4164cd90c76e33bc746867b4eab648`
  (27 без `snake_10x10_ai`: `ab6959a2bcd08b16fdccbb406929f8bf53bc09f2852c11738421e86956221301`).
* Конвейер: `.sl` → `lexer` → `parser` → `ast` → `sema` → `inline` →
  `vectorize` (AST→AST) → `backend::active().emit` (`x86_64`) → `.asm` →
  `nasm` + `ld`. IR отсутствует; `vectorize.rs` (2 353 строки) и
  `backend/x86_64/codegen.rs` (4 918 строк) работают с AST.
* `sema::builtin_sig(op)` — единственный источник правды о 171 операции;
  `hint_unsupported(op)` — частная классификация запрещённых для цели имён
  (avx2/fma/bmi/avx512); `target::active()` — профиль цели
  (`TargetDescription`).
* Пинящие тесты: `tests/e2e_stage45.rs` (`facts` в `STATUS.md`, счётчики
  README по живым `cargo test --list`), `tests/e2e_stage55.rs`
  (`SPEC_BYTES`/`SPEC_SHA256`, `(src_files >= 34)`), `tests/e2e_stage48.rs`
  (поля `capabilities`), `tests/e2e_stage56.rs` (страж «нет x86 вне
  backend/target/platform» — новый `src/ir/` не должен упоминать имена
  регистров и ассемблера), `tests/e2e_stage47/49/50/57.rs`.

## Объём и порядок работ

### E58-01. Ядро IR: типы, инструкции, CFG, builder и верификатор

Статус: **закрыт 25.12.2026**.

Модуль `src/ir/` (публичный: `pub mod ir;` в `src/lib.rs`):

* `types.rs` — рабочие типы IR: `pub use crate::ast::Ty` + предикаты классов
  (`is_gpr` = i64/u64/ptr, `is_float` = f32/f64, `is_vector`, `is_256bit`),
  `type_supported_on_target(ty, target)` — 256-битные векторы (`Vec8f`,
  `Vec4d`) только при `target.vector_width_bits >= 256`, `const_matches(ty,
  value_kind)` — совместимость константы и типа.
* `inst.rs` — типизированные операции и эффекты:
  * `SlotId(usize)`, `Operand { Slot(SlotId), Const(Const) }`,
    `Const { ty: Ty, value: ConstValue }`, `ConstValue { Int(i64),
    Float(f64), Str(String) }` (Int с `ty` из `I64/U64/Ptr`, Float — `F64`,
    Str — `Ptr` с текстом литерала для lowering);
  * `Inst { kind: InstKind, span: Span }`; `InstKind::Assign { dst, value }`
    (`dst = value`, явное присваивание; `dst` может совпадать со слотом
    аргумента — операнды читаются до записи) и `InstKind::Eval { value }`
    (вызов с `void`/`!` результатом);
  * `Rvalue { Const(Const), Copy(SlotId), Builtin { op, args },
    Call { callee, args }, Spawn { worker, stack_top, arg } }` —
    `call`/`thread.spawn` не выражаются через `Builtin`: имя функции у них
    не значение, а идентификатор AST; `Spawn` типизирован (ptr, ptr → i64,
    воркер `(ptr) -> void`);
  * `Slot { id, name, ty, kind: SlotKind (Param|Local|Temp), span }`.
* `block.rs` — `BlockId(usize)`, `Block { id, label, insts, term }`,
  `Term { Jump { target, span }, Branch { cond, then_bb, else_bb, span },
  Ret { value: Option<Operand>, span }, Unreachable { span } }`;
  `successors`, `predecessors`, `reachable`, `rpo` (детерминированные,
  `BTreeMap`/`BTreeSet`).
* `mod.rs` — `Module { fns: Vec<Func> }`, `Func { name, params: Vec<SlotId>,
  ret, slots, blocks, entry, span, inline }`, `IrError { code: &'static str,
  message, span }`; список кодов ошибок — в `IrError`-документации.
* `builder.rs` — `pub fn build(prog: &ast::Program) -> Result<Module,
  Vec<IrError>>`: спуск по AST после sema, вычисление выражений слева направо
  в temps (`$tN`), литералы получают тип ожидания (`let`/`set`/`ret`/
  параметры операции/условие), `let`/`set` пишут прямо в слот переменной,
  `if`/`while` — базовые блоки с `Branch`, `sys.exit`/`Never` —
  `Eval` + `Term::Unreachable`, недостижимые блоки (обе ветви разошлись)
  выбрасываются с перенумерацией. Ошибки builder — только внутренние
  инварианты (`slot_not_found`, `missing_terminator`, `bad_call_form`).
* `verify.rs` — `pub fn verify(module: &Module, target: &TargetDescription)
  -> Result<(), Vec<IrError>>` (порядок проверок детерминирован):
  1) уникальность имён функций;
  2) слоты: параметры — ровно первые слоты c `SlotKind::Param`, типы не
     `Void`/`Never`, тип поддержан целью;
  3) операция `Builtin` есть в `sema::builtin_sig` (неизвестная —
     `unknown_op`; запрещённая целью по `sema::unsupported_feature` —
     `forbidden_op`), арность и типы аргументов совпадают с сигнатурой
     точно (литералы уже типизированы builder'ом), `void`/`Never`-результат
     — только `Eval`, иначе `Assign` с типом результата;
  4) `Call`/`Spawn`: функция существует (`unknown_fn`), арность/типы
     параметров/результата совпадают (`arity_mismatch`/`type_mismatch`);
  5) терминаторы: цели переходов существуют, условие `Branch` — `i64`,
     `Ret` совпадает с типом функции, `Term::Unreachable` стоит только после
     `Eval` операции с результатом `Never`;
  6) достижимость: все блоки достижимы из `entry` (`unreachable_block`);
  7) определённость: прямой анализ над множествами определённых слотов по
     CFG (in = пересечение out предшественников, параметры определены на
     входе) — чтение неопределённого слота `use_before_def`.
* `dump.rs` — детерминированный текстовый дамп `Module` для отладки и тестов
  (`pub fn dump(module: &Module) -> String`).
* `sema.rs`: добавить `pub fn unsupported_feature(op: &str) -> Option<&'static
  str>` (обёртка над существующим `hint_unsupported`, поведение и тексты не
  меняются).
* `main.rs`: после `inline`/`vectorize` и перед `backend::active().emit`
  собирать и верифицировать IR; ошибка сборки/верификации — диагностика
  `E_CODEGEN` с `details.reason = "ir_build_failed"`/`"ir_verify_failed"`
  (новых кодов не заводим, схема отчёта 3 не меняется). На корректных
  программах артефакты не меняются: `.asm` 29/29 = baseline,
  `--dump-spec` = 37 389 Б `89ee73d8…`, `-h` прежний.
* Тесты: `tests/e2e_stage58.rs` — (1) build+verify всех 29 `.sl` после
  `sema` и после `inline`(+`vectorize`); (2) дамп детерминирован (два
  прогона и повторная сборка совпадают), в дампе есть `bb`-метки, ветвления,
  `ret`, вызванные ops; (3) верификатор ловит синтетически испорченный IR:
  `type_mismatch`, `arity_mismatch`, `unknown_op`, `forbidden_op`,
  `unknown_fn`, `use_before_def`, `unreachable_block`, `bad_return`,
  `unreachable_without_never`, `bad_slot`, `bad_target`, `void_in_value`
  (по одному тесту на класс); (4) `target`-проверка: `Vec8f`/`Vec4d` при
  `vector_width_bits = 128` отвергаются; (5) сборка через CLI не изменилась
  (`.asm` examples/02_while_sum.sl и 03_vec8f.sl совпадает с baseline
  этапа 55/56, `--dump-spec` sha прежний); (6) страж: `src/ir/` не содержит
  имён x86-регистров/ассемблера и литералов микроархитектуры; (7) доки
  этапа 58 зарегистрированы.
  Unit-тесты в `src/ir/verify.rs`/`builder.rs` — 3–4 минимальных случая.

### E58-02. Понижение IR → x86_64 и флаг `--ir`

Статус: **закрыт 25.12.2026**.

Новый lowering `src/backend/x86_64/lower.rs` (`codegen::lower::generate_ir`,
подмодуль `codegen`, поэтому переиспользует приватные эмиттеры операций и
рантайма) читает `ir::Module` и эмитит NASM: целочисленные/float/векторные
операции, память, `Builtin`/`Call`/`Spawn`, ветвления/циклы, возвраты;
`sys.exit`; рантайм-хелперы и `alloc_aligned` — те же, что у текущего кодогена.
Слоты IR живут в кадре `[rbp-N]` (векторные слоты выровнены на 16 байт:
`aesenc xmm, m128` — legacy-форма), операнды читаются из слотов до записи в
`dst`, блоки — метки `__ir_bb_<fn>_<id>`, терминаторы `jmp`/`jnz`/`leave; ret`,
`Unreachable` после `sys.exit` без эпилога. `Backend::emit_ir` и флаг `--ir`
(по умолчанию путь прежний); `--ir` + `--no-inline`/`--no-vec`/`--vec-reduce`/
`--bounds-check`/`-S`/`-o`/`--strip`/`--check` работают, конфликты с
`--verify`/`--opt-report`/`--dump-spec`/`--context`/`--dump-capabilities` —
`E_CLI_CONFLICT`. Критерии E58-02: `slgen`-L1–L6 + `examples/` + `projects/`
дают одинаковый `stdout`/код возврата под `--ir` и default; `sldiff` всех
вариантов зелёный; `.asm` побайтово совпадает на golden-наборе (или каждое
отличие описано и обосновано замером).

### E58-03. AST-оптимизации кодогена → IR-проходы

Статус: **закрыт 25.12.2026**. `zero_add_arms`, `cmov_rombus`, `mul_scale`,
`vec_swap`, `left_spine_only`, `int_pure` перенесены в `src/ir/opt.rs`
архитектурно-нейтральными IR-проходами (`optimize(&mut Module) -> Stats`):
`canonicalize_commutative` (приёмник коммутативной векторной операции —
первый операнд), `fuse_mul_add` (`(i64.mul x 3/5/9)+(i64.add c)` →
`Rvalue::MulAddConst`), `coalesce_left_spine` (цепочка через темп → in-place
присваивания), `select_diamonds` (`int_pure` + ромб `if/else` с общим
приёмником `i64`/`u64` → `Rvalue::Select`), `hoist_loop_invariants` (подъём
цикло-инвариантных чистых нетрапящих инструкций, включая нулевой broadcast,
в preheader). Верификатор, дамп и lowering знают новые формы (`test`+`cmovnz`,
`lea` с масштабом); `generate_ir` прогоняет `optimize` и повторный `verify`
перед понижением. Путь по умолчанию (AST-кодоген) байт-в-байт не изменился;
`--ir` с проходами эквивалентен по поведению (`sldiff` L1–L6 + 29/29
исходников). Копии оптимизаций в AST-кодогене (`codegen.rs`) удаляются на
E58-07 вместе со старым путём. Каждый проход закрыт unit-тестом и
e2e-тестом эквивалентности.

### E58-04. `inline` → IR-инлайн

Статус: **закрыт 25.12.2026**. Встраивание перенесено в `src/ir/inline.rs`
(`run(&mut Module, Options { auto_inline }) -> usize`) и выполняется на пути
`--ir` после построения IR; правила те же, что у AST-версии: явные
`(inline fn ...)` встраиваются всегда и удаляются из модуля, автоинлайнинг
малых целочисленных функций (не `_start`, не воркеры `thread.spawn`, не
рекурсивные, без `thread.spawn`/`alloc_aligned`, ≤ одного `ret`, оценка
`body_cost ≤ 20`, бюджет роста `2×`) отключается `--no-inline`. Слоты и
блоки клонируются с префиксом `__inl_<id>_`, параметры получают копии
фактических аргументов, `Term::Ret` заменяется копией возврата и переходом
в блок продолжения; недостижимые продолжения удаляются с перенумерацией.
AST-проход `src/inline.rs` и AST-кодоген не тронуты до E58-07 (путь по
умолчанию байт-в-байт прежний). `main.rs` пропускает AST-инлайн при `--ir`,
вызывает `ir::inline::run` после `check_ir` и повторно верифицирует IR
(`ir_verify_failed`). Эмиссия на `--ir` эквивалентна по поведению (29/29
исходников, `sldiff` L1–L6 24/24); `.asm` `--ir` изменился только у
программ со встраиванием (12/29), у остальных 17 — байт-в-байт как в E58-03.

### E58-05. `vectorize` → `ir::loops` + `ir::plan` + lowering

Статус: **закрыт 25.12.2026**. Анализ естественных циклов по CFG IR и
восстановление тела (`Val`/`StmtIr`) — `src/ir/loops.rs`; проверка правил,
алиас-анализ по происхождению указателей IR, выбор стратегии по
`TargetDescription` (`vector_width_bits`) и те же 12 причин отказа —
`src/ir/plan.rs`; понижение плана обратно в IR-блоки (`vec_enter`/
`vec_header`/`vec_body`/`vec_exit`/финализация редукции, broadcast-ы и guard
в preheader, `avx.*` операции) — `lower_plan` в `src/ir/loops.rs`. На `--ir`
AST-векторизация пропускается, `ir::loops::run` идёт после `ir::inline` и
повторного `verify`; `--opt-report` строит заметки через
`ir::loops::analyze` и остаётся побайтово прежним (схема 1), `slgen`
L6/sldiff L1–L6 зелёные.

### E58-06. Текстовые пепхолы

Статус: **закрыт 25.12.2026**. Решение по замеру: `peephole.rs` остаётся
явно помеченным **временным текстовым этапом только AST-кодогена** (путь по
умолчанию), на `--ir` не используется и удаляется/заменяется при E58-07.
`line_rw`/`deferred_insert_offset` обслуживают единственную оптимизацию
`codegen::try_deferred_increment` и опираются на промотированные регистры и
имена NASM; перенос этого текстового анализа в `src/ir/` нарушил бы
архитектурную нейтральность IR. Замер отключения: `b1_int` такты
`400 834 919 → 493 983 661` (+23 %), остальные бенчмарки в шуме; пробный
IR-проход перестановки инкремента на текущем стековом `--ir`-lowering
выигрыша не дал (`b1_int` `1 632 735 267 → 1 711 804 685`).

### E58-07. Переключение пути по умолчанию и удаление старого

Закрыт 25.12.2026. Дефолт `sandyc` — IR-путь (`sema → ir::build →
ir::verify → ir::inline → ir::loops → ir::opt::optimize → lowering`);
`--ir` удалён из CLI (неизвестная опция, код 2); старый AST-кодоген и
AST-оптимизации удалены (`src/inline.rs`, `src/vectorize.rs`,
`src/backend/x86_64/peephole.rs`, AST-функции `codegen.rs`); IR-верификатор
обязателен после `build`/`inline`/`loops`; все 498 тестов зелёные, 29 `.asm`
golden нового дефолта зафиксированы, `bench/vs_c` в допуске, `--dump-spec`/
JSON-схемы без изменений.

## Границы

* E58-01 не меняет: байты `.asm`/ELF 29 исходников, `--dump-spec` (37 389 Б,
  `89ee73d8…`), `operations` (171), `types` (11), схему отчёта 3, `-h`, CLI-
  флаги, семантику языка, ABI, `vectorize`/`inline`/`codegen`.
* Новых JSON-схем/полей и диагностических кодов не вводится (ошибки IR
  внутри CLI — `E_CODEGEN` с `details.reason`).
* Внешних crate'ов нет (`[dependencies]` пуст), обходы — только
  `BTreeMap`/`BTreeSet`; `src/ir/` архитектурно-нейтрален (ни имён регистров,
  ни имён инструкций x86, ни литералов микроархитектуры — страж
  `e2e_stage56`/`e2e_stage58`).
* Не делаются: `vec.*`-операции языка (E58/59б), второй backend (60),
  изменения `vectorize` до E58-05, переключение дефолта до E58-07.

## Риски и решения

| Риск | Решение |
|---|---|
| IR незаметно меняет семантику порядка вычислений/trap | Явное присваивание, операнды читаются до записи, `Eval` для side-effect вызовов; эквивалентность подтверждается `sldiff` L1–L6 на E58-02 |
| Верификатор слишком строг и ломает валидные программы | `build+verify` включается в CLI-конвейер на E58-01 и прогоняется на всех 29 исходниках, `slgen`-программах L1–L6 и всех e2e-тестах; ошибки — `E_CODEGEN` с `reason` |
| Неявные приведения литералов теряются в IR | Builder типизирует `Const` по ожидаемому типу (`let`/`set`/`ret`/сигнатура); verifier требует точного совпадения типов |
| `thread.spawn`/`call` не вписываются в обобщённый `Builtin` | Отдельные `Rvalue::Spawn` (worker + 2 ptr) и `Rvalue::Call` (callee + args) |
| Недостижимые блоки после расходящихся ветвей | Builder удаляет недостижимые блоки с перенумерацией; verifier требует достижимости всех блоков |
| Рост числа тестов ломает счётчики | `status.py --write` + правка всех форм README (`e2e_stage45`) после `cargo fmt` |

## Критерии приёмки (E58-01)

* `cargo fmt --check`, `cargo build --release`, `env -u DISPLAY cargo test`
  — все тесты зелёные (454 + новые), `env -u DISPLAY ./scripts/ci.sh` —
  `CI OK`.
* `--dump-spec` 37 389 Б sha256 `89ee73d8…`; `.asm` 29/29 = baseline
  `e3c7e63b…` (27 без `snake_10x10_ai` — `ab6959a2…`); `-h`/диагностики без
  изменений; поведение собранных ELF прежнее (CI-смоук).
* `src/ir/` — 7 файлов (`mod.rs`, `types.rs`, `inst.rs`, `block.rs`,
  `builder.rs`, `verify.rs`, `dump.rs`), компилируется без предупреждений;
  `build`+`verify` проходят на 29/29 исходниках, `examples/` и `projects/`.
* Верификатор отвергает каждый класс испорченного IR (тесты), `target`-
  проверка ширины вектора работает.
* `STATUS.md` сверен `scripts/status.py --check`; README-счётчики, `docs/
  results.md`, `docs/plans/README.md`, `docs/architecture/multi-target-
  design.md` обновлены.

## Результат этапа (заполняется по факту)

### E58-01 (25.12.2026)

* **Код**: `src/ir/` — 7 файлов: `mod.rs` (`Module`/`Func`/`IrError`),
  `types.rs` (`Ty` + предикаты классов и `type_supported_on_target`),
  `inst.rs` (`Slot`/`Const`/`Operand`/`Rvalue`/`InstKind`), `block.rs`
  (`Block`/`Term`/`successors`/`reachable`/`predecessors`/`rpo`), `builder.rs`
  (`build`: `AST → IR`, типизация литералов по ожиданию, `if`/`while` →
  блоки, `Eval`+`Unreachable` для `!`, удаление недостижимых блоков и
  перенумерация; одноимённые `let` из `vectorize` в непересекающихся блоках
  переиспользуют слот — как плоская раскладка кодогена), `verify.rs`
  (коды: `duplicate_fn`, `unknown_op`, `forbidden_op`, `arity_mismatch`,
  `type_mismatch`, `unknown_fn`, `bad_worker`, `bad_slot`, `bad_block`,
  `bad_target`, `bad_type`, `type_not_supported`, `bad_const`, `bad_return`,
  `unreachable_block`, `unreachable_without_never`, `use_before_def`,
  `void_in_value`, `never_in_value`, `unused_value`, `bad_eval`), `dump.rs`
  (детерминированный текстовый дамп). `sema::unsupported_feature` —
  публичная обёртка над `hint_unsupported` (поведение и тексты не менялись).
  `src/main.rs` — `check_ir()` после `inline`/`vectorize` и перед
  `backend::active().emit`: ошибка IR → `E_CODEGEN` с `details.reason`
  `ir_build_failed`/`ir_verify_failed` (новых кодов диагностики нет).
  `src/lib.rs` — `pub mod ir;`.
* **Инварианты**: `.asm` 29 исходников — `e3c7e63b…` (27 без
  `snake_10x10_ai` — `ab6959a2…`), `--dump-spec` 37 389 Б sha256
  `89ee73d8…`, `-h` и диагностики без изменений; `--bounds-check` 29/29
  собираются; `build`+`verify` проходят на всех 29 исходниках после `sema`,
  `inline` и `vectorize` (обычный и `--vec-reduce`).
* **Тесты**: `tests/e2e_stage58.rs` — 8 тестов (29 исходников × все стадии
  конвейера; детерминизм и структура дампа; 19 мутаций верификатора на
  «испорченном» IR; ширина вектора цели; `.asm`/`--dump-spec` baseline;
  архитектурная нейтральность и отсутствие `HashMap`/`HashSet` в `src/ir/`;
  регистрация этапа в доках) + 8 unit-тестов `src/ir` (`block` 1, `builder`
  3, `dump` 1, `verify` 3); всего **470 теста, 68 suites** (442 интеграционных
  + 28 unit, 62 файла), `status.py --write` (`tests: 470`, `test_files: 62`,
  `src_files: 41`).
* **Проверки**: `cargo fmt --check`, `cargo build --release`,
  `env -u DISPLAY cargo test` — 0 failed; `env -u DISPLAY ./scripts/ci.sh` —
  `CI OK`; GitHub Actions — **success** (run 51797063700, `40863a7`).
* **Документы**: `STATUS.md`, `README.md`, `SPEC.md` §1, `docs/results.md`,
  `docs/plans/README.md`, `docs/plans/stage-58.md`,
  `docs/architecture/multi-target-design.md`, `docs/ci.md`.

### E58-02 (25.12.2026)

* **Код**: `src/backend/x86_64/lower.rs` (405 строк, `codegen::lower`,
  подключён как подмодуль `codegen` через `#[path = "lower.rs"]` — доступ к
  приватной эмиссии операций); `Codegen::emit_header_for` (общий заголовок
  AST- и IR-пути, `.asm` AST-пути не меняется); `Backend::emit_ir` в трейте
  (`src/backend/mod.rs`) и его реализация в `X86_64Backend`; `check_ir()`
  возвращает `ir::Module`, `compile()` выбирает `emit_ir` при `--ir`;
  `Options.ir_path`, разбор `--ir`, конфликты, строка справки. Понижение:
  кадр по слотам IR (векторные слоты 16-байтно выровнены), `Assign`/`Eval`
  через `eval_op` (171 операция, `Call`/`Spawn` синтезируют форму AST),
  терминаторы `Jump`/`Branch`/`Ret`/`Unreachable`, fallthrough без лишнего
  `jmp`.
* **Инварианты**: путь по умолчанию байт-в-байт совпадает с `HEAD` на всех 29
  исходниках (проверено сборкой `git worktree` на `f61a670`), `--dump-spec`
  37 389 Б `89ee73d8…`; `.asm` пути `--ir` детерминирован, `02_while_sum` —
  `a9adbb2d…`, `03_vec8f` — `4dfc3b28…`, сводный sha256 29 файлов (в порядке
  `source_list()`) — `46277490670531dfae25afdaef7a8b9bf7c1f30dd369ccb804d82e7cb9b41923`;
  24/29 `.asm` больше AST-варианта (×1.06…×1.52), `demo_report` −2 %,
  `http_server` −5 %.
* **Эквивалентность**: `examples/` + `projects/` + `bench/vs_c/b*.sl` — 29/29
  под `--ir` дают тот же `stdout`/код возврата (у `nbody`/`self_bench`/`synth`
  различаются только строки с таймингом; `mandelbrot_zoom`/`train_evo`
  упираются в таймаут на обоих путях); флаги `--no-vec`/`--no-inline`/
  `--vec-reduce`/`--bounds-check` на representatives; `sldiff` L1–L6
  `--count 4 --seed 9000` через обёртку `sandyc --ir` — 24/24 ok; ELF 29/29
  проходят `scripts/check-elf.py` (Sandy Bridge ISA, 0 нарушений).
* **Замер** (min из 5, `taskset -c 0`, мс; AST → IR): `b1_int` 0.9→0.9 (×1.03),
  `b2_dot` 46.0→445.4 (×9.67), `b3_collatz` 205.5→642.6 (×3.13),
  `b4_axpy_f64` 85.4→402.4 (×4.71), `b5_scale_f32` 64.9→373.6 (×5.75),
  `b6_dot_f64` 171.7→1011.1 (×5.89), `b7_mask_f32` 66.0→592.5 (×8.98);
  `nbody` 12.5→22.1 с. Причина — слоты IR в стеке вместо прижатых регистров,
  промоции циклов, `cmov` и AST-свёрток адресов; это предмет E58-03…E58-06,
  корректность при этом совпадает.
* **Тесты**: `tests/e2e_stage58.rs` — 13 тестов (+5: поведение `--ir` vs
  default на 6 примерах и 4 наборах флагов; семантика рекурсии/цикла/f64 и
  `--bounds-check`; golden `.asm` + сводный sha256 29 файлов + детерминизм;
  `Backend::emit_ir` = CLI `--ir -S`, `emit` = `codegen::generate_with`;
  CLI-контракт `--ir`/конфликты/`-h`); всего **475 теста, 68 suites** (447
  интеграционных + 28 unit, 62 файла), `status.py --write` (`tests: 475`,
  `test_files: 62`, `src_files: 42`, `src_loc: 26271`).
* **Проверки**: `cargo fmt --check`, `cargo build --release`,
  `env -u DISPLAY cargo test` — 475 passed / 0 failed / 68 suites,
  `python3 scripts/status.py --check` — OK, `env -u DISPLAY ./scripts/ci.sh` —
  `CI OK`, GitHub Actions — **success** (run 51807148854, `fc5a194`).
* **Документы**: `STATUS.md`, `README.md`, `SPEC.md` §1/§10,
  `docs/results.md`, `docs/plans/README.md`, `docs/plans/stage-58.md`,
  `docs/architecture/multi-target-design.md`.

### E58-03 (25.12.2026)

* **Код**: `src/ir/opt.rs` (1017 строк, `pub mod opt`): `optimize(&mut Module)
  -> Stats` и пять детерминированных проходов — `canonicalize_commutative`
  (`vec_swap`), `fuse_mul_add` (`mul_scale`: `Rvalue::MulAddConst`),
  `coalesce_left_spine` (`left_spine_only`), `select_diamonds`
  (`int_pure`/`cmov_rombus`: `Rvalue::Select`, перенумерация блоков),
  `hoist_loop_invariants` (`zero_add_arms`: естественные циклы по
  доминантам, подъём чистых нетрапящих инвариантов в preheader). `inst.rs`
  — `Rvalue::{Select, MulAddConst}`; `verify.rs` — проверки типов/области
  значений (`bad_eval`, `type_mismatch`, `bad_const`) и определённости;
  `dump.rs` — `select`/`muladd`; `lower.rs` — `Select` (`test`+`cmovnz`) и
  `MulAddConst` (`lea`/`imul+add`), прогон `ir::opt::optimize` + повторный
  `verify` в `generate_ir` (`ir_verify_failed`). AST-кодоген и его копии
  оптимизаций не тронуты до E58-07.
* **Инварианты**: `.asm` пути по умолчанию 29/29 байт-в-байт (сводный
  `0cc6fde1…`, sha256 файлов совпадают с `HEAD`), `--dump-spec` 37 389 Б
  `89ee73d8…`; `--ir` .asm детерминирован: `02_while_sum` `a9adbb2d…` и
  `03_vec8f` `4dfc3b28…` прежние, сводный sha256 29 файлов —
  `00d033f1fefa3da9731258c8c6c63efbcda8f72d3dcf526a29c9f44d66483030`
  (20/29 файлов изменились); 29/29 исходников под `--ir` дают тот же
  `stdout`/код возврата (кроме строк тайминга); `--bounds-check`/`--no-inline`
  на representatives; `verify` до и после `optimize` — 29/29.
* **Замер** (инструкции, `perf stat`, старый `--ir` → новый `--ir`):
  `b1_int` без изменений, `b2_dot` 1 171 922 121 → 1 122 817 554 (−4.2 %,
  подъём `to_f32`-нулей из цикла), `b3_collatz` 3 668 593 412 → 4 370 594 689
  (+19.1 %, общий `Select` считает обе ветви ромба; AST-кодоген сохраняет
  частный parity-трюк `shr`+`cmovc`), `b4_axpy_f64`/`b5_scale_f32`/
  `b6_dot_f64`/`b7_mask_f32` — без изменений (±0.001 %).
* **Тесты**: `tests/e2e_stage58.rs` — 15 тестов (+2: срабатывание всех
  проходов + детерминизм дампа/верификатор; эквивалентность `--ir` vs
  default на программе со всеми паттернами при `[]`/`--no-inline`/
  `--bounds-check` + `cmovnz`/`lea` в `.asm`); 13 unit-тестов `src/ir`
  (+5 в `opt.rs`); всего **482 теста, 68 suites** (449 интеграционных + 33
  unit, 62 файла), `status.py --write` (`tests: 482`, `test_files: 62`,
  `src_files: 43`, `src_loc: 27455`).
* **Проверки**: `cargo fmt --check`, `cargo build --release`,
  `env -u DISPLAY cargo test` — 482 passed / 0 failed / 68 suites;
  `python3 scripts/status.py --check` — OK; `env -u DISPLAY ./scripts/ci.sh` —
  `CI OK`; GitHub Actions — **success** (run 51810873795, `c5b164d`).
* **Документы**: `STATUS.md`, `README.md`, `SPEC.md` §1, `docs/results.md`,
  `docs/plans/README.md`, `docs/plans/stage-58.md`,
  `docs/architecture/multi-target-design.md`.

### E58-04 (25.12.2026)

* **Код**: `src/ir/inline.rs` (718 строк, `pub mod inline`):
  `run(&mut Module, Options { auto_inline }) -> usize` — две фазы, как у
  AST-версии: явные `(inline fn ...)` (`Func::inline`) встраиваются всегда и
  удаляются из модуля; автоинлайнинг малых функций — кандидаты не `_start`,
  не воркеры `Spawn`, не рекурсивные (обход графа `Rvalue::Call`), без
  `Spawn`/`Builtin alloc_aligned`, с `i64`/`u64` параметрами и возвратом
  `void`/`i64`/`u64`, ≤ одного `Term::Ret`, оценка `body_cost` (присваивания
  локальным слотам/параметрам, `Eval`, `Branch`, `Ret`) ≤ 20, бюджет роста
  `2×` от исходной оценки; раскрытие: клоны слотов (`__inl_<id>_<имя>`,
  параметры → `Local`) и блоков, привязка аргументов клонами `Copy`/`Const`,
  `Term::Ret` → копия возврата в `dst` (для `Assign`) + `Jump` в блок
  продолжения (хвост исходного блока с его терминатором), удаление
  недостижимых блоков с перенумерацией, удаление авто-функций без оставшихся
  вызовов. `src/main.rs`: на `--ir` AST-инлайн пропускается, после
  `check_ir` вызывается `ir::inline::run` и `verify_ir_checked` (вынесена из
  `check_ir`, `ir_verify_failed`); `-v` печатает `встроено вызовов (IR)`.
  AST-`src/inline.rs`/AST-кодоген не тронуты (путь по умолчанию —
  байт-в-байт).
* **Инварианты**: `.asm` пути по умолчанию 29/29 байт-в-байт с `HEAD`
  `a072ca9` (сводный `0cc6fde1…`), `--dump-spec` 37 389 Б `89ee73d8…`;
  `--ir` `.asm` изменился у 12/29 программ, где AST-инлайн встраивал вызовы
  (`demo_report`, `b3_collatz`, `export_model`, `fastgrep`, `mandelbrot_zoom`,
  `ml_infer`, `mlp_engine`, `snake`, `snake10`, `synth`, `train_evo`,
  `x11_window`), остальные 17 — байт-в-байт как в E58-03; сводный sha256
  29 `.asm` `--ir` — `9de8c003690ad9134ac3e66c21e5ee110268e925bb8a1f63125e9fd282f6e363`.
  Число раскрытий AST vs IR совпало на 11/12 программ (на `snake10` 33 vs
  38 — IR встраивает больше вызовов в позициях выражений, где AST-версия
  ограничивала аргументы `Ident`/`Int`); `verify` до и после инлайна —
  29/29.
* **Эквивалентность**: 29/29 исходников под `--ir` дают тот же
  `stdout`/код возврата, что default (кроме строк тайминга; `nbody` —
  таймаут на `--ir`, как и в E58-03); представитель с явным `inline fn`,
  авто-кандидатом, рекурсией и `alloc_aligned` — при `[]`, `--no-inline`,
  `--bounds-check`, `--no-inline --bounds-check`; `sldiff` L1–L6 через
  обёртку `sandyc --ir` (`--count 4 --seed 9000`) — 24/24 ok.
* **Замер** (`perf stat -e instructions`, `--ir` до → после, `taskset -c 0`):
  `b1_int` 314 613 → 314 610, `b2_dot` 1 122 818 817 → 1 122 817 433,
  `b3_collatz` 4 370 593 660 → 4 371 593 761 (+0.023 %, изменённый `.asm`),
  `b4_axpy_f64` 1 918 759 427 → 1 918 759 477, `b5_scale_f32` 1 576 572 371 →
  1 576 572 330, `b6_dot_f64` 6 881 655 408 → 6 881 655 216, `b7_mask_f32`
  2 166 411 578 → 2 166 411 532 — вклад IR-инлайна в производительность
  нейтрален.
* **Тесты**: `tests/e2e_stage58.rs` — 17 тестов (+2:
  `inline_ir_matches_ast_behavior_and_removes_calls` — эквивалентность на
  4 наборах флагов + отсутствие `add3:`/`sq:` и наличие `rec:`/`withalloc:`
  в `.asm`, `--no-inline` оставляет `add3`; `inline_ir_passes_all_sources_and_is_deterministic`
  — 29 исходников × `vec_reduce`, `verify` до/после, детерминизм дампа и
  счётчика, режим `auto_inline=false`); 4 unit-теста в `inline.rs`
  (явный+авто инлайн и удаление, `--no-inline`, отказ для рекурсии/
  `alloc_aligned`/больших/нецелых, детерминизм и вложенные вызовы);
  всего **488 тестов, 68 suites** (451 интеграционный + 37 unit, 62 файла),
  `status.py --write` (`tests: 488`, `test_files: 62`, `src_files: 44`,
  `src_loc: 28203`).
* **Проверки**: `cargo fmt --check`, `cargo build --release`,
  `env -u DISPLAY cargo test` — 488 passed / 0 failed / 68 suites;
  `python3 scripts/status.py --check` — OK; `env -u DISPLAY ./scripts/ci.sh` —
  `CI OK`; GitHub Actions — **success** (run 51813154219, `f824cc0`).
* **Документы**: `STATUS.md`, `README.md`, `SPEC.md` §1, `docs/results.md`,
  `docs/plans/README.md`, `docs/plans/stage-58.md`,
  `docs/architecture/multi-target-design.md`.


### E58-05 (25.12.2026)

* **Код**: `src/ir/loops.rs` (1853 строки, `pub mod loops`): естественные
  циклы по доминантам CFG, восстановление `Val`/`StmtIr` из блоков builder'а,
  порядок обхода/`span`/причины 1:1 с AST-проходом; `pub fn analyze` (заметки
  без изменения модуля), `pub fn run` (анализ + понижение планов) и
  `lower_plan` — preheader получает all-ones/нулевые векторные аккумуляторы/
  broadcast-ы и guard `i64.ge N (i64::MIN+step)`, создаются блоки
  `vec_enter` (`vid = i`), `vec_header` (`i64.le vid (N-step)`),
  `vec_body` (векторные операции + `vid += step`), `vec_exit` (`i = vid`) и
  финализация редукции, исходный цикл остаётся скалярным хвостом.
  `src/ir/plan.rs` (1691 строка, `pub mod plan`): `Elem`/`elem_for_scalar` по
  ширине вектора цели, `Strategy` (`avx_256`/`masked`/`reduction`), `Plan`/
  `PlanOutcome`, порт валидации (`affine`, `validate_value`, `validate_mask`,
  сканы `first_mem_op`/`has_conditional_*`/`find_acc_sets`/`detect_int_*`),
  алиас-анализ `pointer_origins`/`independent_access` по IR и правила
  `parse_ops`; те же 12 `OptimizationReason` и точные `span` (включая
  `stmt_span`/`arg_spans` инструкций). `src/ir/inst.rs` — поля
  `Inst::stmt_span`/`arg_spans` (builder помечает корень оператора и позиции
  аргументов, `inline`/`opt` сохраняют; на кодоген/дамп не влияют).
  `src/main.rs`: на `--ir` AST-векторизация пропускается, после
  `ir::inline` и `verify` вызывается `ir::loops::run` и повторный
  `verify_ir_checked`; `src/optreport.rs` строит заметки через
  `ir::loops::analyze` на IR после AST-инлайна. AST-`src/vectorize.rs` и
  путь по умолчанию не тронуты до E58-07.
* **Инварианты**: `.asm` пути по умолчанию 29/29 байт-в-байт с `HEAD`
  (`0cc6fde1…`), `--dump-spec` 37 389 Б `89ee73d8…`, `-h`/диагностики без
  изменений; `--opt-report` побайтово совпал со старым на всех 29 исходниках ×
  5 наборов флагов (`[]`, `--no-inline`, `--vec-reduce`, `--no-vec`,
  `--no-inline --vec-reduce`); `--ir` `.asm` детерминирован, сводный sha256
  29 файлов — `56e36acb672ba1eb2ad2f1eee5c7377f04c53c22ab58f19bd4133b37f9612929`
  (`02_while_sum` `a9adbb2d…` и `03_vec8f` `4dfc3b28…` без изменений);
  `verify` до/после `ir::inline`/`ir::loops` — 29/29.
* **Эквивалентность**: представители трёх стратегий — `[]`, `--vec-reduce`,
  `--no-vec`, `--bounds-check` (`stdout`/код возврата); bench `b4_axpy_f64`,
  `b5_scale_f32`, `b6_dot_f64` (`--vec-reduce`), `b7_mask_f32` — тот же
  вывод/код; `sldiff` L1–L6 через обёртку `sandyc --ir` (`--count 4 --seed
  9000`) — 24/24 ok.
* **Замер** (`perf stat -e instructions:u`, `taskset -c 0`, `--ir` E58-04 →
  E58-05): `b1_int` 3 600 062 161 → 3 600 059 043, `b2_dot` 1 122 561 155 →
  1 122 562 978, `b3_collatz` 4 371 345 744 → 4 371 345 554, `b4_axpy_f64`
  1 918 506 520 → 1 918 500 672, `b5_scale_f32` 1 576 319 147 → 1 576 313 053,
  `b6_dot_f64` 1 499 447 455 → 1 499 432 940, `b7_mask_f32` 2 166 155 249 →
  2 166 149 496 — вклад переноса в производительность нейтрален (≤0.001 %).
* **Тесты**: `tests/e2e_stage58.rs` — 21 тест (+4: совпадение заметок
  `ir::loops::analyze` с AST-векторизатором на 29 исходниках × inline ×
  `vec_reduce`; `--ir`-векторизация трёх стратегий, `avx.*` в IR/`.asm` и
  эквивалентность поведения на 4 наборах флагов; 29 исходников через
  `ir::inline` + `ir::loops::run` с `verify` и детерминизмом; отказ на
  128-битной цели); unit-тесты `src/ir/loops.rs` (3) и `src/ir/plan.rs` (2);
  всего **497 тестов, 68 suites** (455 интеграционных + 42 unit, 62 файла),
  `status.py --write` (`tests: 497`, `test_files: 62`, `src_files: 46`,
  `src_loc: 31841`).
* **Проверки**: `cargo fmt --check`, `cargo build --release`,
  `env -u DISPLAY cargo test` — 497 passed / 0 failed / 68 suites;
  `python3 scripts/status.py --check` — OK; `env -u DISPLAY ./scripts/ci.sh` —
  `CI OK`; GitHub Actions — **success** (run 51816527270, `d2839e4`).
* **Документы**: `STATUS.md`, `README.md`, `SPEC.md` §1, `docs/results.md`,
  `docs/plans/README.md`, `docs/plans/stage-58.md`,
  `docs/architecture/multi-target-design.md`, `docs/ci.md`.

### E58-06 (25.12.2026, GitHub Actions run 51818895922 — success)

* **Код**: изменения только в пометках/документации и тесте-страже (поведение
  и `.asm` не менялись): `src/backend/x86_64/peephole.rs` — модульный
  комментарий E58-06 о решении (текстовый этап только AST-кодогена,
  опирается на промотированные регистры, на `--ir` не используется,
  удалить/заменить при E58-07) и такие же пометки у `line_rw`/
  `deferred_insert_offset`/`stmt_blocks_deferred`; `codegen.rs` — пометка у
  `try_deferred_increment` и в модульном комментарии; `mod.rs` и `lower.rs` —
  явное указание, что `--ir` от `peephole` не зависит. `line_rw`/
  `deferred_insert_offset` в `src/ir/` не переносились.
* **Замер** (`perf stat -e instructions:u,cycles:u`, `taskset -c 0`, min из 3,
  путь по умолчанию; временное отключение `try_deferred_increment`):
  `b1_int` инструкции 1 200 018 327 → 1 200 018 354, такты 400 834 919 →
  493 983 661 (+23 %, +93 млн); `b2_dot` 286 792 473 → 286 792 471 инстр.,
  410 942 386 → 405 618 143 тактов (`.asm` совпадает, шум); `b3_collatz`
  799 606 858 → 799 606 858 инстр., 711 931 680 → 711 949 838 тактов
  (`.asm` совпадает); `b4_axpy_f64` 295 246 607 → 295 246 609 инстр.,
  388 274 835 → 388 313 726 тактов; `b5_scale_f32` 295 806 855 → 295 806 854,
  343 507 446 → 343 330 357; `b6_dot_f64` (`--vec-reduce`) 184 548 454 →
  184 548 453, 329 371 856 → 329 508 717; `b7_mask_f32` 541 587 875 →
  541 587 875, 393 491 717 → 393 434 058. У b4–b7 `.asm` отличается на 4–6
  строк (перестановка `add/sub` счётчика), но эффект в шуме. Пробный
  IR-проход перестановки того же инкремента после последнего чтения слота на
  `--ir` выигрыша не дал: `b1_int` 3 600 058 675 → 3 600 058 700 инстр.,
  1 632 735 267 → 1 711 804 685 тактов (остальные в шуме), поэтому в
  E58-06 не принят.
* **Инварианты**: `.asm` пути по умолчанию 29/29 байт-в-байт с `HEAD`
  (`0cc6fde1…`), `--dump-spec` 37 389 Б `89ee73d8…`, `--ir` сводный sha256
  29 файлов — `56e36acb672ba1eb2ad2f1eee5c7377f04c53c22ab58f19bd4133b37f9612929`
  (без изменений); `verify` 29/29, `sldiff` L1–L6 24/24.
* **Тесты**: `tests/e2e_stage58.rs` — 22 теста (+1:
  `peephole_is_marked_ast_only_text_stage` — пометки E58-06/E58-07, отсутствие
  ссылок на `peephole`/`deferred_insert_offset`/`try_deferred_increment`/
  `line_rw` в `lower.rs` и `src/ir/`, фиксация замера в плане и результатах,
  сохранение AST-пути); unit-тестов без изменений (42); всего **498 тестов,
  68 suites** (456 интеграционных + 42 unit, 62 файла), `status.py --write`
  (`tests: 498`, `test_files: 62`, `src_files: 46`, `src_loc: 31896`).
* **Проверки**: `cargo fmt --check`, `cargo build --release`,
  `env -u DISPLAY cargo test` — 498 passed / 0 failed / 68 suites;
  `python3 scripts/status.py --check` — OK; `env -u DISPLAY ./scripts/ci.sh` —
  `CI OK`; GitHub Actions — **success** (run 51818895922, `4cf44da`).
* **Документы**: `STATUS.md`, `README.md`, `SPEC.md` §1, `docs/results.md`,
  `docs/plans/README.md`, `docs/plans/stage-58.md`,
  `docs/architecture/multi-target-design.md`, `docs/ci.md`.

### E58-07 (25.12.2026, GitHub Actions run 51824491525 — success, `cf31dad`)

* **Код**: IR-путь стал единственным и по умолчанию. `src/main.rs`: убраны
  `Options.ir_path`, разбор и конфликты `--ir`, AST-инлайн/AST-векторизация в
  `compile()`; конвейер — `check_ir()` (`AST → IR` + `verify`) → `ir::inline::run`
  → `verify` → `ir::loops::run` (`--no-vec`/`--bounds-check` пропускают) →
  `verify` → `backend::active().emit_ir` (`lower` внутри вызывает
  `ir::opt::optimize`). `src/optreport.rs` строит отчёт только через
  `ir::loops::analyze` (типы заметок вынесены в `src/optnote.rs`).
  Удалены `src/inline.rs`, `src/vectorize.rs`, `src/backend/x86_64/peephole.rs`
  и AST-кодоген (`generate_with`/`gen_stmt`/`gen_fn`/`gen_block`,
  `try_deferred_increment`, `cmov_rombus`, `zero_add_arms`,
  `begin_loop_promotion`, `try_mem_rmw`, поля `pinned`/`zero_loop`, AST-часть
  `promoted`); `codegen.rs` оставлен как эмиссия операций/рантайма для
  `lower.rs` (3 452 строки), `registers.rs` — без `is_vec_bin_op`.
  В `lower.rs` исправлены семантические и качественные дефекты:
  чистота свёрток (`FoldDef.pure` — `load`/вызовы не отбрасываются как
  мёртвые под `--bounds-check`), клоббер-проверка листьев дерева, порядок
  `gen_select_ir` (`else` → `then` → `cond`), планировщик `compute_layout`
  (тело цикла перед заголовком), веса промоции баз memory-операций,
  `Rvalue::MulAddConst` → `lea` для `mul ∈ {3,5,9}`, `parity`-план,
  `defer_latch_increment` не вклинивается между `and`-маской и сравнением с
  нулём (маска сворачивается в `test`+`setcc`).
* **Инварианты**: `--dump-spec` 37 389 Б `89ee73d8…` (без изменений);
  golden `.asm` дефолта: `02_while_sum` `a2c910f1…`, `03_vec8f` `304c14ed…`,
  сводный sha256 29 файлов `662202899e99e7b07c1ca4aed51456978bf087d06a0eea6c49095ca664fc834f`;
  `--llm --opt-report` побайтово совпал со старым бинарником на 145
  комбинациях (29 исходников × 5 наборов флагов); `verify` 29/29,
  `sldiff` L1–L6 24/24, `check-determinism` совпал, `check-elf` 44/44;
  `check.py` — все 7 бенчмарков в допуске (инструкции 1.000–1.002×, такты
  0.971–1.003×; `b1_int` 402 374 605, `b5_scale_f32` 341 454 935,
  `b7_mask_f32` 390 518 797 тактов).
* **Тесты**: `tests/e2e_stage58.rs` (22 теста) приведён к новому пути:
  цепочка `build → inline → loops` на 29 исходниках, golden/детерминизм,
  `Backend::emit_ir` = CLI `-S`, `--ir` отвергнут (код 2, `-h` без него),
  поведение на наборах флагов (`[]`/`--no-inline`/`--no-vec`/`--vec-reduce`/
  `--bounds-check`), IR-инлайн/векторизация/заметки детерминированы, страж
  `ast_path_removed_from_codebase`; обновлены тесты, проверявшие AST-метки
  `.asm` (`e2e_stage6/7/8/9/25/33/42/55/56`), типы заметок
  (`e2e_stage43_diag/44/47` — `optnote`); `ir::loops::analyze` при
  неразобранном регионе (например, `ret` в теле) выдаёт rejected
  `unsupported_expression`, как прежний AST-векторизатор. Всего **498
  тестов, 68 suites** (456 интеграционных + 42 unit, 62 файла); `status.py
  --write` (`src_files: 44`, `src_loc: 29041`).
* **Проверки**: `cargo fmt --check`, `cargo build --release`,
  `env -u DISPLAY cargo test` — 498 passed / 0 failed / 68 suites;
  `python3 scripts/status.py --check` — OK; `env -u DISPLAY ./scripts/ci.sh` —
  `CI OK`; GitHub Actions — **success** (run 51824491525, `cf31dad`).
* **Документы**: `STATUS.md`, `README.md`, `SPEC.md` §1/§13,
  `docs/results.md`, `docs/plans/README.md`, `docs/plans/stage-58.md`,
  `docs/architecture/multi-target-design.md`.
