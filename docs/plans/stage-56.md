# Этап 56. Backend trait, `backend/x86_64` и платформенный слой

Статус: **завершён 24.12.2026**. Итоги — в разделе «Результат этапа» ниже.
Основание:
[`docs/architecture/multi-target-design.md`](../architecture/multi-target-design.md)
(§3, этап 56), `docs/plans/stage-55.md` (единый `TargetDescription`).

## Цель

Ввести границу «frontend → backend → platform → тулчейн»: генерация x86-64
переезжает в `src/backend/x86_64/` как реализация трейта `Backend`, вызов
`nasm`/`ld` и поиск тулчейна — в `src/platform/linux_x86_64.rs`. Логика
кодогенерации, ABI, автовекторизация и вывод не меняются: `.asm` побайтово
совпадает с `HEAD 0352add`, `--dump-spec` и тексты диагностик не меняются.

## Исходное состояние (проверено 24.12.2026, `HEAD 0352add`)

* `src` — 24 файла; 436 тестов, 65 suites; `CI OK` (run 51595162695);
  `--dump-spec` 37 371 Б sha256 `8a546eb9…`; `.asm` 29 исходников — сводный
  sha256 листинга `c21538bd…`.
* `src/codegen.rs` — 5 792 строки, 133 функции, без unit-тестов; публичные
  имена: `CodegenError`, `Codegen`, `CodegenConfig`, `MMAP_CAP`, `generate`,
  `generate_with`. Внешние потребители: `main.rs` (`CodegenConfig`,
  `generate_with`), `spec.rs` и `tests/e2e_stage47.rs` (`MMAP_CAP`).
* Внутри `codegen.rs` чётко отделяются: ABI-константы (`ARG_REGS`, `XMM_REGS`),
  рантайм-хелперы (`RT_CHECK_BOUNDS_HEAD`, `RT_MMAP_TABLE`, `RT_ALIGN_FAIL`,
  `RT_ARGV_FAIL`, `RT_PRINT_I64/HEX64/F64`, `MMAP_CAP` — ~670 строк asm-строк),
  классификация векторных операций (`vec_mnemonic`, `is_vec_bin_op`,
  `vec_commutative`), текстовые пепхолы (`operand_words`, `operand_mentions`,
  `line_rw`, `deferred_insert_offset`, `stmt_blocks_deferred`,
  `expr_blocks_deferred`).
* `main.rs` (строки 937–1125): вызывает `codegen::generate_with`, сам ищет
  `nasm`/`ld` (`find_tool`, `SANDY_NASM`/`SANDY_LD`), сам собирает строки
  `nasm -f elf64 -o …` и `ld -o … [-s -z noseparate-code] …`, формирует
  диагностики `E_TOOL_NOT_FOUND`/`E_TOOL_FAILED` и `tool_message`.

## Объём работ

### 1. `src/backend/mod.rs` — граница

* `pub struct Artifact { pub asm: String }` — результат кодогенерации.
* `pub struct EmitOptions { pub bounds_check: bool, pub source_path: Option<String> }` —
  переносимые опции (не `CodegenConfig`, чтобы backend'ы не зависели от
  x86-специфичного типа).
* `pub trait Backend { fn name(&self) -> &'static str; fn target(&self)
  -> &'static crate::target::TargetDescription; fn emit(&self, prog: &Program,
  opts: &EmitOptions) -> Result<Artifact, Vec<CodegenError>>; }`.
* `pub fn active() -> &'static dyn Backend` — единственная точка выбора
  backend'а (`x86_64`).

### 2. `src/backend/x86_64/` — перенос генерации

* `mod.rs` — `pub mod abi; pub mod codegen; pub mod peephole; pub mod registers;
  pub mod runtime;`, `pub struct X86_64Backend;`, `impl Backend for X86_64Backend`
  (делегирует в `codegen::generate_with`, `name() == "x86_64"`,
  `target() == target::active()`), `pub static X86_64: X86_64Backend`.
* `codegen.rs` — перенос `src/codegen.rs` 1:1 (`git mv`), из него изъяты и
  вынесены только блоки ниже; всё остальное (аллокатор, промоция, эмиттеры,
  оптимизации) не меняется ни на строку.
* `registers.rs` — `vec_mnemonic`, `is_vec_bin_op`, `vec_commutative`
  (`pub(super)`), ссылка на пулы из `crate::target` и комментарий-заглушка.
* `abi.rs` — `ARG_REGS`, `XMM_REGS` (System V AMD64) + комментарий о
  размещении параметров.
* `runtime.rs` — константы рантайм-хелперов (`RT_*`) и `pub const MMAP_CAP`.
* `peephole.rs` — текстовые проходы по готовому `.asm` (`operand_words`,
  `operand_mentions`, `line_rw`, `deferred_insert_offset`, `stmt_blocks_deferred`,
  `expr_blocks_deferred`), импорт `crate::ast::{Expr, Stmt}`.
* `src/codegen.rs` остаётся совместимым реэкспортом
  (`pub use crate::backend::x86_64::codegen::{…}`), чтобы `spec.rs`,
  `tests/e2e_stage47.rs` и `main.rs` не меняли импортов `sandyc::codegen::*`.

### 3. `src/platform/` — платформа и тулчейн

* `src/platform/mod.rs` — `pub mod linux_x86_64;`.
* `src/platform/linux_x86_64.rs`:
  * константы `ASSEMBLER_NAME = "nasm"`, `ASSEMBLER_ENV = "SANDY_NASM"`,
    `LINKER_NAME = "ld"`, `LINKER_ENV = "SANDY_LD"`;
  * `pub struct ToolRun { ok, stdout, stderr, exit_code, spawn_error }`;
  * `pub fn find_assembler()`, `pub fn find_linker()` — перенос `find_tool`;
  * `pub fn assemble(assembler: &Path, asm: &Path, obj: &Path) -> ToolRun`
    (`nasm -f elf64 -o <obj> <asm>`);
  * `pub fn link(linker: &Path, obj: &Path, exe: &Path, strip: bool) -> ToolRun`
    (`ld -o <exe> [-s -z noseparate-code] <obj>`).
* `main.rs`: удаляются `Command`, `find_tool` и ручная сборка команд; остаются
  те же диагностики (`E_TOOL_NOT_FOUND` с `details.env/tool`, `E_TOOL_FAILED` с
  `reason: spawn_failed|nonzero_exit`, `exit_code`, `tool_output`, `tool_message`),
  поэтому тексты и JSON не меняются. `main.rs` вызывает
  `backend::active().emit(&prog, &EmitOptions{…})` вместо
  `codegen::generate_with`.
* `src/lib.rs`: `pub mod backend; pub mod platform;`.

### 4. Тесты (`tests/e2e_stage56.rs`)

1. `backend_trait_contract` — `backend::active().name() == "x86_64"`,
   `target()` совпадает с `target::active()`, `emit()` даёт тот же `.asm`, что и
   `codegen::generate_with` (включая `bounds_check`/`source_path`), ошибки
   кодогена приходят как `Vec<CodegenError>`; трейт используется как
   `&dyn Backend`; `sandyc::codegen::MMAP_CAP == 64` (совместимость реэкспорта).
2. `asm_baseline_unchanged` — сборка `examples/02_while_sum.sl` и
   `examples/03_vec8f.sl` через CLI `-S` даёт sha256 из baseline этапа 55
   (`ae73a6ab…`, `dad5d94e…`); заголовок `.asm` из `target`.
3. `platform_layer_owns_toolchain` — страж исходников: в `src/main.rs` (вне
   комментариев) нет строк `Command::new`, `"-f", "elf64"`, `noseparate-code`;
   в `src/platform/linux_x86_64.rs` они есть; `find_tool`/`SANDY_NASM` — в
   платформе (в `main.rs` только константы `diagnostic`/`suggestions` в
   `src/*`, допустимый список — явный).
4. `backend_boundary_no_x86_in_frontend` — страж: вне `src/backend/` и
   `src/target/` в некомментарном коде нет `rax|rbx|…|xmm|ymm` и `nasm -f elf64`
   (проверяется регуляркой по словам) — frontend и эталонная модель не знают
   регистров; `verify.rs`/`simd.rs` проходят страж.
5. `cli_behaviour_unchanged` — `-S` не требует тулчейна (`SANDY_NASM`/`SANDY_LD`
   в несуществующий путь), `--strip` даёт ELF без символов (размер меньше, чем
   без `--strip`), ошибка нахождения `nasm` (`SANDY_NASM=/nonexistent` и
   `PATH=/nonexistent` — `E_TOOL_NOT_FOUND`, `details.env: SANDY_NASM`,
   `details.tool: nasm`, код 1), полная сборка и запуск `examples/exit42.sl`
   по-прежнему дают код 42.
6. `determinism_asm_elf` — две сборки одного исходника дают побайтово равные
   `.asm` и ELF (в tmp-каталоге).
7. `stage_closed_in_docs` — `docs/plans/README.md` содержит строку этапа 56,
   `STATUS.md` — `src_files` 30 (+6: `backend/mod.rs`, 5 файлов `x86_64`,
   `platform/mod.rs`, `platform/linux_x86_64.rs` → фактическое число фиксируется
   после `status.py --write`), `docs/results.md` — раздел этапа 56.

### 5. Документация

`STATUS.md` (`status.py --write` + пункт «Backend и платформа»), `README.md`
(таблица модулей: `src/backend/`, `src/platform/`; счётчики тестов), `SPEC.md`
§1 (граф конвейера: `backend/x86_64` + `platform/linux_x86_64`), `AGENTS.md`
(раздел «Какие конструкции языка разрешены» и обзор раскладки — правка
согласована пользователем), `docs/results.md`, `docs/plans/README.md`,
`docs/architecture/multi-target-design.md` (статус этапа 56), `docs/README.md`.

## Границы

* Не меняются: байты `.asm`/ELF (сборка до/после), `--dump-spec` (37 371 Б,
  `8a546eb9…`), `operations` (171), `types` (11), JSON-схемы, тексты диагностик,
  справка, CLI-флаги, автовекторизация, ABI.
* Не делаются: `remote` IR (этап 58), универсальные `vec.*` (этап 59), новые
  оптимизации, `Value`-уровень backend API.
* `backend/x86_64/codegen.rs` остаётся монолитным ядром (аллокатор, эмиттеры,
  оптимизации); в отдельные модули выносятся только описанные блоки.

## Критерии приёмки

* `cargo fmt --check`, `cargo build --release`,
  `env -u DISPLAY cargo test` — все тесты (436 + новые) проходят.
* `env -u DISPLAY ./scripts/ci.sh` — `CI OK`; GitHub Actions — success.
* `.asm` 29 исходников побайтово = baseline (`c21538bd…`); `--dump-spec`
  побайтово = `8a546eb9…`; `-h` и диагностики тулчейна без изменений.
* `git diff --stat -M HEAD` показывает перемещение `codegen.rs` (R) без
  логических правок; новые файлы — только `backend/`, `platform/`,
  `tests/e2e_stage56.rs`, документы.
* `STATUS.md` сверен `scripts/status.py --check`.

## Результат этапа (24.12.2026)

* **Код**: `src/backend/mod.rs` (`Backend`, `Artifact`, `EmitOptions`,
  `active()`), `src/backend/x86_64/` (`mod.rs` — `X86_64Backend`/`X86_64`;
  `codegen.rs` — перенос `src/codegen.rs` 1:1 через `git mv`, 4 918 строк;
  `abi.rs` 11; `registers.rs` 83; `runtime.rs` 682; `peephole.rs` 125),
  `src/codegen.rs` — реэкспорт (10 строк), `src/platform/mod.rs` (9) и
  `src/platform/linux_x86_64.rs` (118: `ToolRun`, `find_tool`,
  `find_assembler`, `find_linker`, `assemble`, `link`, `ASSEMBLER_*`,
  `LINKER_*`). `main.rs` (1 083 строки) — `backend::active().emit` и
  `platform::linux_x86_64::*`. Для стража границы переименованы без изменения
  логики: локальная переменная `rsp` → `reduction_span` в `vectorize.rs` и
  `Ty::is_ymm` → `Ty::is_256bit` в `ast.rs` (8 вызовов в codegen). `src` —
  33 файла.
* **Инварианты**: `--dump-spec` — 37 371 Б, sha256 `8a546eb9…`; `.asm` 29
  исходников — `c21538bd…` (baseline этапа 55); `-h` и тексты диагностик не
  изменились; `-S` без тулчейна работает; без `nasm` — `E_TOOL_NOT_FOUND`
  (`tool: nasm`, `env: SANDY_NASM`, код 1).
* **Тесты**: `tests/e2e_stage56.rs` — 8 тестов; всего **444 теста,
  66 suites** (426 интеграционных + 18 unit, 60 файлов), `status.py --write`
  (`src_files: 33`, `tests: 444`, `test_files: 60`).
* **Проверки**: `cargo fmt --check`, `cargo build --release`,
  `env -u DISPLAY cargo test` — 0 failed; `env -u DISPLAY ./scripts/ci.sh` —
  `CI OK`; GitHub Actions на `master` — success (run 51598639222, `3bfab69`).
* **Документы**: `STATUS.md`, `README.md`, `SPEC.md` §1, `AGENTS.md` (правка
  согласована пользователем), `docs/plans/README.md`, `docs/results.md`,
  `docs/plans/stage-56.md`, `docs/architecture/multi-target-design.md`.
