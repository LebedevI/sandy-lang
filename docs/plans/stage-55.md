# Этап 55. Target Description: единый источник истины о цели сборки

Статус: **завершён 24.12.2026**. Итоги — в разделе «Результат этапа» ниже.
Основание:
[`docs/architecture/multi-target-design.md`](../architecture/multi-target-design.md)
(§3, этап 55), `AGENTS.md`, `SPEC.md` §1, `STATUS.md`.

## Цель

Описание цели сборки (Linux, x86-64, Sandy Bridge, разрешённые и запрещённые
наборы инструкций, ширина вектора, кэш-линия, ABI, регистровые пулы) перестаёт
быть размазанным по девяти файлам и становится данными в `src/target/`. Кодоген,
`spec` (`--dump-spec`), `context`, `sema`, диагностика и справка читают эти
данные оттуда. Поведение компилятора, генерируемый код, JSON-схемы и тексты
сообщений не меняются.

## Исходное состояние (проверено 24.12.2026, `HEAD 0fc8a02`)

* Дерево: отслеживаемые файлы чистые; неотслеживаемые `GG.md` и
  `docs/architecture/` (RFC этапов 55–60).
* `src` — 22 файла, 22 596 строк; `cargo test` — 425 тестов, 64 suite;
  `scripts/ci.sh` — `CI OK` (по `STATUS.md` этапа 50, run 51407200051).
* `--dump-spec` (схема 3): 37 371 Б, sha256
  `8a546eb9936ff7efc689849f517ee9b797982a3737ff5655657b2504a7c2c6d1`.
* Baseline `.asm` (сборка `target/release/sandyc` из `HEAD`): 29 исходников
  (`examples/*.sl` — 6, `projects/*/*.sl` — 16, `bench/vs_c/b*.sl` — 7); файлы
  названы `<каталог>_<stem>.asm`, сводный sha256 листинга `sha256sum *.asm |
  sort -k2` — `c21538bda04b276cf911c93b5a7c3ac341171b68d7b37fbf809aec2bb0d97e41`
  (27 без `projects/snake_10x10_ai` — `d9ce2080…`).
* Упоминания цели в `src/` (вне комментариев):
  - `spec.rs`: `target_json()` — жёстко заданная JSON-строка; `unsupported_json()`
    — жёсткий список `["AVX2","FMA","BMI1","BMI2","AVX-512","VAES"]`;
    `SEMANTIC_RULES` — «операции запрещённых для Sandy Bridge наборов
    отвергаются»;
  - `sema.rs`: `hint_unsupported()` — 5 сообщений «…на Sandy Bridge …»;
  - `diagnostic.rs`: 5 рекомендаций `SemaUnsupportedInstruction`;
  - `suggestions.rs`: 2 описания `SemaUnsupportedInstruction`;
  - `simd.rs`: текст `avx.rsqrt_ps не моделируется: … зависит от таблицы Sandy
    Bridge…`;
  - `codegen.rs`: `INT_POOL`, `INT_POOL32`, `INT_POOL16`, `INT_POOL8`,
    `VEC_POOL = 16`; заголовок `.asm` «; Цель: x86-64 (Sandy Bridge, AVX 1.0,
    без AVX2/FMA/BMI)»;
  - `main.rs`: первая строка `USAGE_TEXT` «(x86-64 / Sandy Bridge)».

## Объём работ

### 1. Модуль `src/target/`

* `src/target/mod.rs`:
  - `struct Registers { gpr_pool: usize, vec_pool: usize }`;
  - `struct TargetDescription { os, arch, arch_display, microarch,
    microarch_display, features, forbidden, vector_width_bits,
    cache_line_bytes, abi, asm_syntax, registers, asm_target_comment }` —
    все поля `&'static`/копируемые;
  - `pub fn active() -> &'static TargetDescription` — единственная точка выбора
    профиля; `TargetDescription::display() -> String` («x86-64 / Sandy Bridge»);
  - unit-тесты: пулы совпадают с полями `registers`, `display()` совпадает с
    ожиданием, `features` и `forbidden` не пересекаются.
* `src/target/sandybridge.rs`:
  - `SANDYBRIDGE: TargetDescription` — `linux` / `x86_64` / `sandybridge`,
    features `x86-64-v2, AVX, SSE4.2, AES-NI, PCLMULQDQ, POPCNT`, forbidden
    `AVX2, FMA, BMI1, BMI2, AVX-512, VAES`, 256 бит, кэш-линия 64 Б,
    `System V AMD64 ABI`, `NASM`, `gpr_pool: INT_POOL.len()`, `vec_pool:
    VEC_POOL`, `asm_target_comment`;
  - регистровые пулы `INT_POOL`, `INT_POOL32`, `INT_POOL16`, `INT_POOL8`,
    `VEC_POOL` (перенос из `codegen.rs` без изменений).

### 2. Потребители (поведение и текст не меняются)

* `codegen.rs`: `use crate::target::sandybridge::{INT_POOL, INT_POOL32,
  INT_POOL16, INT_POOL8, VEC_POOL};`; заголовок `.asm` — из
  `asm_target_comment`, `asm_syntax`, `abi`.
* `spec.rs`: `target_json()` собирается из полей профиля (порядок ключей
  прежний); `unsupported_json().instruction_sets` — `forbidden`;
  `SEMANTIC_RULES` получает шаблон `{target}` и подстановку
  `microarch_display` в `semantic_rules_json()`.
* `sema.rs`: `hint_unsupported()` возвращает `Option<(&'static str, String)>`,
  сообщения формируются с `microarch_display`.
* `diagnostic.rs`, `suggestions.rs`, `simd.rs`: тексты с именем
  микроархитектуры — через `target::active().microarch_display`.
* `main.rs`: `fn usage_text() -> String` с первой строкой из `arch_display`,
  `microarch_display` и `env!("CARGO_PKG_VERSION")`.

### 3. Тесты (`tests/e2e_stage55.rs`)

1. `profile_matches_contract` — поля `active()` совпадают с контрактом
   (списки features/forbidden, 256 бит, 64 Б, пулы 9/16, ABI, OS, arch).
2. `dump_spec_unchanged` — `--dump-spec` ровно 37 371 Б и sha256 `8a546eb9…`;
   `target` в манифесте равен профилю.
3. `spec_lists_target_data` — `unsupported.instruction_sets` = `forbidden`;
   `semantics.rules` содержит имя микроархитектуры; `target.features`/
   `forbidden` — массивы из профиля.
4. `guard_no_target_literals_outside_target` — в `src/**/*.rs` вне
   `src/target/` (после удаления комментариев) нет строк `Sandy Bridge`,
   `sandybridge`, `x86-64-v2`, `PCLMULQDQ`, `AES-NI`, `SSE4.2`, `POPCNT`.
5. `asm_header_from_target` — `.asm` примера содержит строку профиля
   `asm_target_comment` и совпадает с `.asm` из `HEAD` (эталонный sha256).
6. `usage_text_from_target` — первая строка `sandyc -h` совпадает с
   `display()` и версией из `Cargo.toml`.
7. `diagnostics_use_target_name` — для `avx2`/`fma`/`bmi`/`avx512` диагностика
   `E_SEMA_UNSUPPORTED_INSTRUCTION` в `--llm --check` содержит имя
   микроархитектуры из профиля и не меняет код/`details`.
8. `stage_closed_in_docs` — `docs/plans/README.md` содержит строку этапа 55,
   `STATUS.md` — факты (число тестов, `src_files`, `src_loc`).

### 4. Документация и закрытие

`STATUS.md` (`scripts/status.py --write` + пункт в «Реализованные
возможности»), `README.md` (счётчики тестов), `SPEC.md` §1 (ссылка на
`src/target/sandybridge.rs` как источник истины в коде), `docs/results.md`,
`docs/plans/README.md`, `docs/README.md`, `AGENTS.md` (модуль `target` в
описании раскладки), статус RFC в `docs/architecture/multi-target-design.md`.

## Границы

* Не меняются: `--dump-spec` (байты и sha256), `.asm`/ELF, ABI, автовекторизация,
  `operations` (171), `types` (11), коды/`details`/`recommendations`/
  `suggestions`, тексты диагностик, CLI.
* Не переносим кодоген в `backend/` (этап 56) и не вводим IR (этап 58).
* Комментарии в `codegen.rs` и других модулях не переписываются (стража
  смотрит только на некомментарные строки).

## Критерии приёмки

* `cargo fmt --check`, `cargo build --release`, `env -u DISPLAY cargo test` —
  все тесты (425 + новые) проходят, 0 failed.
* `env -u DISPLAY ./scripts/ci.sh` — `CI OK`; GitHub Actions на `master` —
  success.
* `--dump-spec` побайтово совпадает с baseline (`8a546eb9…`); `.asm` всех 29
  исходников побайтово совпадает с baseline (`c21538bd…`), ELF не изменился.
* Тест-страж 4 зелёный: вне `src/target/` нет некомментарных литералов цели.
* `STATUS.md` сверен `scripts/status.py --check`.

## Результат этапа (24.12.2026)

* **Код**: новый `src/target/mod.rs` (`TargetDescription`, `Registers`,
  `active()`, `display()`, 3 unit-теста) и `src/target/sandybridge.rs`
  (`SANDYBRIDGE`, регистровые пулы `INT_POOL`, `INT_POOL32`, `INT_POOL16`,
  `INT_POOL8`, `VEC_POOL`, `asm_target_comment`); `pub mod target;` в
  `src/lib.rs`; `src` — 24 файла.
* **Потребители профиля** (тексты и вывод не изменились):
  `codegen.rs` — пулы и заголовок `.asm` (`asm_target_comment`, `asm_syntax`,
  `abi`); `spec.rs` — `target_json()`, `unsupported.instruction_sets`
  (`forbidden`), шаблон `{target}` в `semantic_rules_json()`;
  `sema.rs::hint_unsupported()` → `Option<(&'static str, String)>`;
  `diagnostic.rs` (5 рекомендаций `SemaUnsupportedInstruction`),
  `suggestions.rs` (2 описания), `simd.rs` (текст `avx.rsqrt_ps`),
  `main.rs` (`usage_text()` с версией пакета и `target.display()`).
* **Инварианты**: `--dump-spec` побайтово — 37 371 Б, sha256
  `8a546eb9936ff7efc689849f517ee9b797982a3737ff5655657b2504a7c2c6d1`;
  `.asm` 29 исходников (`examples/*.sl`, `projects/*/*.sl`, `bench/vs_c/b*.sl`)
  побайтово совпал с baseline `HEAD 0fc8a02` (сводный sha256 листинга
  `c21538bda04b276cf911c93b5a7c3ac341171b68d7b37fbf809aec2bb0d97e41`);
  `-h` первая строка «sandyc — компилятор SandyLang v3.0.0 (x86-64 / Sandy
  Bridge)»; диагностика `E_SEMA_UNSUPPORTED_INSTRUCTION` по-прежнему
  рекомендует «Sandy Bridge не поддерживает …».
* **Тесты**: `tests/e2e_stage55.rs` — 8 тестов (контракт профиля, baseline
  `--dump-spec` с sha256, `spec`/`context` из профиля, страж литералов,
  заголовок `.asm` + sha256 эталона, справка, 4 диагностики, закрытие этапа
  в документации) + 3 unit-теста `src/target/mod.rs`; всего **436 тестов,
  65 suites** (418 интеграционных + 18 unit), 59 файлов тестов;
  `status.py --write` (`src_files: 24`).
* **Проверки**: `cargo fmt --check`, `cargo build --release`,
  `env -u DISPLAY cargo test` — 0 failed; `env -u DISPLAY ./scripts/ci.sh` —
  `CI OK`; GitHub Actions на `master` — success (run 51595162695, `fbe9a69`).
* **Документы**: `STATUS.md`, `README.md`, `SPEC.md` §1,
  `docs/README.md`, `docs/results.md`, `docs/plans/README.md`,
  `docs/architecture/multi-target-design.md`; `AGENTS.md` не менялся
  (защищённый файл, запись отклонена).
