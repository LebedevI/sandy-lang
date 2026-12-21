# Этап 40. CI и воспроизводимость

Статус: **запланирован** (21.12.2026).  
Основание: [`ROADMAP.md`](ROADMAP.md), этап 40; реестр —
[`docs/audit-stage-36.md`](../audit-stage-36.md) (A36-08, A36-10).

## Цель

Сделать обязательные проверки проекта автоматическими и повторяемыми: чистый
checkout должен проходить `cargo fmt --check`, `cargo test`, сборку, компиляцию
всех прикладных примеров, проверку ELF/ISA Sandy Bridge, детерминизм генерации и
ограниченный differential-прогон с сохранением repro при ошибке — как в GitHub
Actions, так и одной локальной командой с закреплёнными версиями инструментов.
Закрыть A36-08 (проверки не обязательны для каждого изменения).

## Исходное состояние (проверено на 21.12.2026, после этапа 39)

* HEAD — `5958bd6` (закрытие этапа 39), `git status` чист; на GitHub не
  отправлено (`origin/master..master` пуст, remote — HTTPS `LebedevI/sandy-lang`).
* `cargo test`: **321 passed**, 0 failed, 48 suites; `cargo fmt --check` и
  `cargo build --release` проходят.
* `.github/` отсутствует; GitHub Actions не настроены. В `scripts/` только
  `diff-fuzz.sh` (расширенный differential-прогон этапа 39).
* Версии инструментов не закреплены: `rust-toolchain.toml` нет, локально
  `rustup` показывает один `stable` (фактически `rustc 1.100.1`), NASM 2.16.03,
  GNU ld 2.47, Python 3.14, gcc 16.2.1. В CI раннера версии будут другими,
  если их не закрепить.
* Прикладных программ: 14 в `projects/` (20 `.sl`-файлов с двумя в
  `ml_runtime`) + 6 в `examples/` — 40 сборок в двух режимах (`default` и
  `--bounds-check`); ручной приёмочный прогон этапа 39 это подтвердил.
* Готовые кирпичи для CI: `sandyc` (`--check`, `--diagnostics=json`,
  `--dump-spec`, `-S`), `slref`, `slgen` L1–L5, `sldiff`
  (`--seed/--count/--level/--variants/--repro-dir/--timeout-ms/--max-steps`,
  коды 0/1/2), `scripts/diff-fuzz.sh [[level] [count] [seed0]]`;
  `tests/e2e_stage39.rs` уже содержит ограниченный прогон стенда
  (L1–L2 по 8 seed-ов, L3–L5 по 4) и mutation-проверку подменённого компилятора.
* Проверка ISA/ELF в тестах есть только точечно (`tests/e2e_stage31.rs`,
  `e2e_stage32.rs` ищут AVX2-мнемоники в `.asm` своих примеров; `readelf`/`objdump`
  в обязательных проверках не участвуют). Проверка детерминизма — только тест
  `e2e_stage20` на примерах; на крупных проектах (`fastgrep`, `mlp_engine`) и в
  двух режимах в автоматическом прогоне не повторяется.
* В `bench/vs_c/build.sh` жёстко зашит `/home/felixtt/...` — стенд не переносим
  на чистый checkout (A36-10; исправление относится к этапу 41, здесь только
  фиксируется факт и не тащится в обязательный CI).

## Подтверждённые пробелы

* A36-08: нет ни одного обязательного автоматического прогона — форматирование,
  тесты, сборка примеров, ELF/ISA, детерминизм и differential проверяются
  вручную перед коммитом.
* Нет закреплённой версии Rust-тулчейна (`rust-toolchain.toml`) и нет
  документированной процедуры локального повторения проверок CI.
* Нет машинной проверки структуры ELF (статический `EXEC` без `INTERP`/
  `DYNAMIC`) и отсутствия запрещённых для Sandy Bridge инструкций по ВСЕМ
  собранным бинарникам (только выборочно в тестах по `.asm`).
* Нет отдельной процедуры проверки на физическом Sandy Bridge (A36-08/PLANS §8).

## Гипотезы (требуют проверки при прогоне)

* Тесты, зависящие от окружения, в чистом CI не должны падать: `e2e_stage29`
  пропускается без `/tmp/.X11-unix/X0`; сетевые тесты (`e2e_stage18`,
  `e2e_stage38`) используют `bind` на порт 0; внешние `nasm` и `ld` в CI
  ставятся явно (`apt-get install nasm binutils`). Проверить прогоном на чистом
  клоне репозитория.
* `tests/e2e_stage25.rs::self_bench_speeds_up` требует >35 GFLOPS на 20 млн
  итераций `vec8f` — на медленном/загруженном CI-раннере порог может быть
  впритык. Не ослаблять порог без факта падения; проверить на доступном железе
  (здесь — Sandy Bridge, >50 GFLOPS) и зафиксировать риск в `docs/ci.md`, если
  он останется.
* GitHub-раннеры используют современный x86-64 CPU, а не Sandy Bridge: CI
  проверяет сборку и отсутствие запрещённых инструкций статически (ELF/ISA), а
  отсутствие `SIGILL` на реальном Sandy Bridge — отдельной процедурой
  `scripts/check-sandybridge.sh` (гейт по флагам `/proc/cpuinfo`).

## Объём работ

### 1. Воспроизводимый тулчейн и локальные скрипты проверок

* `rust-toolchain.toml`: канал `1.100.1`, компонент `rustfmt`, профиль
  `minimal` — одна и та же версия Rust локально и в CI.
* `scripts/check-elf.py FILE...` (только stdlib Python): для каждого ELF
  проверяет `readelf -hW` (ELF64, x86-64, `Type: EXEC`), отсутствие `INTERP` и
  `DYNAMIC` (статическая сборка без libc), затем сканирует `objdump -d` на
  запрещённые Sandy Bridge инструкции: 256-битные целочисленные AVX2 (`vp*` на
  `ymm`, кроме разрешённых AVX1 `vmov*/vperm*/vinsertf128/vextractf128/vblend*/`
  `vbroadcast*` из памяти, `vzeroupper`/`vzeroall`/`vptest`), `vbroadcastss/sd`
  с регистровым источником (`%xmm`), `vpbroadcast*`, FMA (`vfmadd*`/`vfmsub*`/
  `vfnmadd*`/`vfnmsub*`), BMI (`shlx/shrx/sarx/rorx/mulx/pdep/pext/bzhi/andn/`
  `bextr/bls*/tzcnt/lzcnt`), AVX-512 (`zmm`/`kmov`), `vaes*`, `vpclmul*`,
  `gf2p8*`. Код 0 — чисто, 1 — есть нарушения (с указанием файла и инструкции),
  2 — ошибка запуска.
* `scripts/check-determinism.sh [файл.sl...]`: для каждого исходника (по
  умолчанию `projects/fastgrep/fastgrep.sl` и `projects/mlp_engine/mlp_engine.sl`)
  копирует его в отдельный каталог и дважды собирает текущим `sandyc` с разными `-o`
  в обычном режиме и с `--bounds-check`, сравнивает `.asm` (сохранённую копию
  первого прогона) и ELF (`cmp`).
* `scripts/ci.sh`: единая обязательная проверка —
  1. печать версий (`rustc`, `cargo`, `nasm`, `ld`, `python3`);
  2. `cargo fmt --check`;
  3. `cargo build --release`;
  4. `cargo test` (с выводом числа passed/failed/suites);
  5. сборка всех 20 `.sl` (14 `projects/` + 6 `examples/`) в два каталога
     (`default` и `--bounds-check`) — 40/40, имена `<proj>_<stem>`;
  6. `scripts/check-elf.py` по всем 40 бинарникам;
  7. `scripts/check-determinism.sh`;
  8. ограниченный differential-прогон `sldiff` с `timeout` (L1–L5, фиксированные
     seed-ы, отдельные от `cargo test`, каталог repro `target/ci-repro`), код 1
     при расхождении; расширенный прогон — отдельной командой
     `scripts/diff-fuzz.sh`;
  9. итоговая строка `CI OK`.
  Рабочие каталоги — `target/ci-work` (очищаются на старте, не попадают в git).
* `scripts/check-sandybridge.sh`: гейт по `/proc/cpuinfo` — обязательны
  `sse4_2`, `avx`, `aes`, `pclmulqdq`, `popcnt`; запрещены `avx2`, `fma`,
  `bmi1`, `bmi2`, `avx512f`, `vaes`; при несовпадении — понятная ошибка и код 1
  (на современном CPU скрипт осознанно отказывается: проверка на нём не
  доказывает Sandy Bridge). Затем запускает `scripts/ci.sh` — `cargo test`
  исполняет ELF нативным CPU и ловит `SIGILL`.

### 2. GitHub Actions

* `.github/workflows/ci.yml`: триггеры `push` и `pull_request`, `ubuntu-24.04`,
  `timeout-minutes: 30`, `actions/checkout@v4`, установка Rust по
  `rust-toolchain.toml` (`rustup show` + печать версий), `apt-get install -y
  nasm binutils`, запуск `scripts/ci.sh`; при падении — `actions/upload-artifact@v4`
  с `target/ci-repro` и `target/ci-work` (seed, исходник, отчёт `.report.txt`,
  минимизированный `.min.sl`), `if-no-files-found: ignore`.
* Никаких новых Rust-зависимостей; workflow только вызывает проверенный
  локально скрипт, поэтому «зелёный» локальный прогон и CI выполняют одно и то
  же.

### 3. Документация

* `docs/ci.md`: что проверяет CI (таблица шагов), локальные команды (полный
  прогон и отдельные шаги), закреплённые версии инструментов (и что версия NASM
  в CI — из `ubuntu-24.04`, печатается в логе), где искать артефакты failing
  seed, ограниченный и расширенный differential, процедура на физическом Sandy
  Bridge (`scripts/check-sandybridge.sh`), известные риски (порог GFLOPS
  `e2e_stage25`, современный CPU раннера).
* `README.md`: раздел «CI и воспроизводимость» со ссылкой на `docs/ci.md`,
  командами `scripts/ci.sh`/`scripts/check-sandybridge.sh`, обновлённые счётчики
  тестов; `rust-toolchain.toml` в быстром старте.
* `tests/e2e_stage40.rs`: регрессии для новых скриптов — `check-elf.py`
  принимает собранный `sandyc`-бинарник и отвергает специально собранный ELF с
  AVX2-инструкцией (`vpmulld %ymm…`) и с регистровым `vbroadcastss %xmm…`;
  `check-determinism.sh` проходит на примере; workflow ссылается на
  `scripts/ci.sh`, `rust-toolchain.toml` и загрузку repro-артефактов;
  `bash -n` для всех скриптов.
* `docs/results.md` (числа приёмки), `ROADMAP.md` (итог этапа 40, следующий —
  41), `docs/plans/README.md`, `docs/plans/stage-40.md` (статус), при
  необходимости `docs/audit-stage-36.md` (A36-08 закрыт).

## Порядок выполнения

1. `rust-toolchain.toml`, `scripts/check-elf.py`, `scripts/check-determinism.sh`,
   `scripts/ci.sh`, `scripts/check-sandybridge.sh`; прогнать `scripts/ci.sh`
   локально (здесь — физический Sandy Bridge).
2. `.github/workflows/ci.yml`, `docs/ci.md`, раздел в `README.md`.
3. `tests/e2e_stage40.rs`; `cargo fmt && cargo test`.
4. Чистый клон репозитория (`git clone` в `/tmp`) → `scripts/ci.sh` (проверка
   воспроизводимости без локальных артефактов); приёмка: fmt, тесты, 40/40
   сборок, ELF/ISA 0 нарушений, детерминизм, ограниченный diff, артефакты repro
   при подменённом компиляторе.
5. Обновить `docs/results.md`, ROADMAP, `docs/plans/README.md`, статус
   `stage-40.md`, коммит «Этап 40: ...».

## Границы

* Не менять кодоген, семантику и ABI: этап только про инфраструктуру проверок
  и документацию.
* Не добавлять Rust-зависимостей; скрипты — bash и Python stdlib.
* Не ослаблять существующие тесты и пороги (в т.ч. GFLOPS >35) ради CI.
* Вне этапа: перенос `bench/vs_c` на относительные пути и расширение
  benchmark-стенда (этап 41, A36-10), оптимизации (42), автовекторизация (43),
  JSON-схема (44), `STATUS.md`/релиз (45). GitHub Actions не запускается из
  этого окружения — workflow проверяется локально вызовом того же скрипта и
  статической проверкой файла; факт первого запуска на GitHub фиксируется
  отдельно.

## Критерии приёмки

* Чистый checkout (клон без `target/`) проходит `scripts/ci.sh`: fmt, сборка,
  все тесты, 40/40 сборок примеров в двух режимах, ELF/ISA-проверка (0
  запрещённых инструкций, статический `EXEC`), детерминизм `.asm` и ELF на
  крупных программах, ограниченный differential L1–L5 с сохранением repro.
* `.github/workflows/ci.yml` валиден, вызывает тот же скрипт, закрепляет Rust
  через `rust-toolchain.toml` и сохраняет repro-артефакты при ошибке.
* Проверки не пустые: тесты этапа 40 доказывают, что `check-elf.py` ловит
  запрещённую AVX2-инструкцию, а `sldiff`/CI сохраняет seed и repro.
* Есть документированная процедура проверки на физическом Sandy Bridge
  (`scripts/check-sandybridge.sh`, `docs/ci.md`), выполненная на этой машине.
* `cargo fmt --check` и `cargo test` зелёные; README, `docs/ci.md`,
  `docs/results.md`, ROADMAP, `docs/plans/README.md` обновлены; A36-08 закрыт.
