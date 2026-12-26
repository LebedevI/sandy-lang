//! Этап 59а (E59-01): спецификация разделена на три контракта —
//! `SPEC.md` (язык), `docs/spec/target-sandybridge.md` (ISA, лимиты, запреты,
//! стоимость инструкций) и `docs/spec/platform-linux-x86_64.md` (ABI, syscall,
//! ELF, рантайм). Нумерация разделов `SPEC.md` и ссылки сохранены.

use std::fs;
use std::path::{Path, PathBuf};

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    fs::read_to_string(repo().join(rel)).unwrap_or_else(|err| panic!("не читается {rel}: {err}"))
}

fn section<'a>(text: &'a str, start_heading: &str, end_heading: &str) -> &'a str {
    let start = text
        .find(start_heading)
        .unwrap_or_else(|| panic!("нет заголовка {start_heading:?}"));
    let rest = &text[start + start_heading.len()..];
    let end = rest
        .find(end_heading)
        .unwrap_or_else(|| panic!("нет заголовка {end_heading:?} после {start_heading:?}"));
    &rest[..end]
}

fn contains_all(text: &str, needles: &[&str], what: &str) {
    for needle in needles {
        assert!(text.contains(needle), "{what}: нет {needle:?}");
    }
}

fn markdown_links(text: &str) -> Vec<String> {
    let mut links = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find("](") {
        rest = &rest[pos + 2..];
        if let Some(end) = rest.find(')') {
            let target = rest[..end].trim();
            if !target.is_empty()
                && !target.starts_with("http://")
                && !target.starts_with("https://")
                && !target.starts_with("mailto:")
                && !target.starts_with('#')
            {
                links.push(target.split('#').next().unwrap().to_string());
            }
            rest = &rest[end + 1..];
        } else {
            break;
        }
    }
    links
}

#[test]
fn spec_split_three_contracts_exist_and_cross_link() {
    let spec = read("SPEC.md");
    let target = read("docs/spec/target-sandybridge.md");
    let platform = read("docs/spec/platform-linux-x86_64.md");
    assert!(spec.len() > 100_000, "SPEC.md слишком мал: {}", spec.len());
    assert!(
        target.len() > 4_000,
        "target-контракт слишком мал: {}",
        target.len()
    );
    assert!(
        platform.len() > 15_000,
        "platform-контракт слишком мал: {}",
        platform.len()
    );
    contains_all(
        &spec,
        &[
            "Состав спецификации",
            "docs/spec/target-sandybridge.md",
            "docs/spec/platform-linux-x86_64.md",
        ],
        "SPEC.md",
    );
    contains_all(
        &target,
        &["../../SPEC.md", "platform-linux-x86_64.md"],
        "target-контракт",
    );
    contains_all(
        &platform,
        &["../../SPEC.md", "target-sandybridge.md"],
        "platform-контракт",
    );
    let docs_readme = read("docs/README.md");
    contains_all(
        &docs_readme,
        &["target-sandybridge.md", "platform-linux-x86_64.md"],
        "docs/README.md",
    );
}

#[test]
fn spec_keeps_language_contract_and_numbering() {
    let spec = read("SPEC.md");
    contains_all(
        &spec,
        &[
            "## 1. Платформа",
            "### 1.1. Что ЗАПРЕЩЕНО",
            "## 2. Лексика",
            "## 3. Типы",
            "## 4. Грамматика",
            "### 4.1. Обязательные требования к программе",
            "## 5. Формы",
            "## 6. Полный список операций",
            "### 6.1.",
            "### 6.9. Системные вызовы",
            "### 6.10. AES-NI",
            "### 6.14. Атомики, futex и потоки",
            "## 7. Модель памяти и выравнивание",
            "### 7.1. Проверка границ (`--bounds-check`)",
            "### 7.2. Гарантии и ограничения `--bounds-check`",
            "## 8. Кодогенерация и ABI",
            "### 8.1. Автовекторизация циклов",
            "## 9. Диагностика компилятора",
            "### 9.1. JSON-отчёт сборки, схема 3",
            "### 9.2. Стабильные коды",
            "### 9.3. Причины автовекторизации",
            "## 10. CLI",
            "### 10.1. Машинная спецификация, схема 4",
            "### 10.2. Контекстная помощь",
            "### 10.3. Машинный ответ возможностей",
            "### 10.4. Верификация",
            "### 10.5. Отчёт об оптимизациях",
            "## 11. Примеры",
            "## 12. Чек-лист генератора кода",
            "## 13. Эталонная модель семантики",
        ],
        "SPEC.md (языковой контракт)",
    );
    contains_all(
        &spec,
        &["src/ir/", "E58-07", "ограничена 256"],
        "SPEC.md (IR и лимиты языка)",
    );
}

#[test]
fn moved_sections_are_pointer_stubs_without_duplicate_bodies() {
    let spec = read("SPEC.md");
    let target = read("docs/spec/target-sandybridge.md");
    let platform = read("docs/spec/platform-linux-x86_64.md");

    let forbidden = section(&spec, "### 1.1. Что ЗАПРЕЩЕНО", "## 2. Лексика");
    assert!(
        forbidden.contains("docs/spec/target-sandybridge.md"),
        "§1.1 не указывает на target-контракт"
    );
    let syscalls = section(&spec, "### 6.9. Системные вызовы", "### 6.10. AES-NI");
    assert!(
        syscalls.contains("docs/spec/platform-linux-x86_64.md"),
        "§6.9 не указывает на platform-контракт"
    );
    let bounds = section(&spec, "### 7.1. Проверка границ", "## 8. Кодогенерация");
    assert!(bounds.contains("docs/spec/platform-linux-x86_64.md"));
    let abi = section(
        &spec,
        "## 8. Кодогенерация и ABI",
        "### 8.1. Автовекторизация",
    );
    assert!(abi.contains("docs/spec/platform-linux-x86_64.md"));

    // Полные нормативные тексты живут ровно в одном месте — в новых контрактах.
    contains_all(
        &target,
        &[
            "**Правило 256 бит:**",
            "**Ловушка, проверенная на железе:**",
        ],
        "target-контракт",
    );
    contains_all(
        &platform,
        &[
            "Все сетевые вызовы возвращают",
            "`__rt_check_bounds(rdi=addr, rsi=bytes)`",
            "Каждая функция получает стандартный пролог",
            "Под флагом гарантируется:",
        ],
        "platform-контракт",
    );
    for needle in [
        "Нет в Sandy Bridge",
        "mov eax, 231; syscall",
        "__rt_check_bounds(rdi=addr, rsi=bytes)",
        "Каждая функция получает стандартный пролог",
        "Все сетевые вызовы возвращают",
    ] {
        assert!(
            !spec.contains(needle),
            "в SPEC.md остался дублированный текст: {needle:?}"
        );
    }
}

#[test]
fn target_contract_covers_isa_limits_prohibitions_and_costs() {
    let target = read("docs/spec/target-sandybridge.md");
    contains_all(
        &target,
        &[
            "Intel Xeon E3-1270",
            "Sandy Bridge",
            "AVX 1.0",
            "x86-64-v2",
            "AVX2",
            "FMA",
            "BMI1",
            "BMI2",
            "AVX-512",
            "VAES",
            "SIGILL",
            "vbroadcastss",
            "YMM",
            "256 бит",
            "Кэш-линия",
            "64 байта",
            "не больше 6 целочисленных",
            "не больше 8 векторных/плавающих",
            "9 целых",
            "16 векторных",
            "0 тактов",
            "8 тактов вместо 16",
            "14 тактов",
            "src/target/sandybridge.rs",
        ],
        "target-контракт",
    );
}

#[test]
fn platform_contract_covers_abi_syscalls_elf_and_runtime() {
    let platform = read("docs/spec/platform-linux-x86_64.md");
    contains_all(
        &platform,
        &[
            "System V AMD64 ABI",
            "Arch Linux",
            "`nasm -f elf64`",
            "`ld`",
            "статический ELF64 без libc",
            "_start",
            "rdi, rsi, rdx, rcx, r8, r9",
            "xmm0",
            "`rsp` выровнен по 16 байт",
            "`sys.exit`",
            "`sys.write`",
            "`sys.getdents64`",
            "`sys.mmap`",
            "`sys.munmap`",
            "`sys.clock_gettime`",
            "`time.now_ns`",
            "`sys.futex_wait`",
            "`thread.spawn`",
            "`__rt_check_bounds`",
            "`__rt_oob_report`",
            "кодом **101**",
            "64 живых",
            "`--bounds-check`",
            "`sys.argv`",
            "src/platform/linux_x86_64.rs",
        ],
        "platform-контракт",
    );
}

#[test]
fn contracts_relative_links_resolve() {
    for rel in [
        "SPEC.md",
        "docs/spec/target-sandybridge.md",
        "docs/spec/platform-linux-x86_64.md",
    ] {
        let text = read(rel);
        let base = repo().join(rel).parent().unwrap().to_path_buf();
        for link in markdown_links(&text) {
            let target = base.join(&link);
            assert!(
                target.exists(),
                "{rel}: битая относительная ссылка {link} (нет {})",
                target.display()
            );
        }
    }
}

#[test]
fn moved_normative_text_has_single_source() {
    let all = format!(
        "{}\n{}\n{}",
        read("SPEC.md"),
        read("docs/spec/target-sandybridge.md"),
        read("docs/spec/platform-linux-x86_64.md")
    );
    for needle in [
        "**Правило 256 бит:**",
        "**Ловушка, проверенная на железе:**",
        "Все сетевые вызовы возвращают",
        "`__rt_check_bounds(rdi=addr, rsi=bytes)`",
        "Каждая функция получает стандартный пролог",
        "Под флагом гарантируется:",
        "**Оценка точного отслеживания объектов.**",
    ] {
        let count = all.matches(needle).count();
        assert_eq!(
            count, 1,
            "нормативный фрагмент {needle:?} должен встречаться ровно один раз, а не {count}"
        );
    }
}

#[test]
fn docs_record_stage59_e59_01() {
    let plan = read("docs/plans/stage-59.md");
    contains_all(
        &plan,
        &[
            "E59-01",
            "59а",
            "docs/spec/target-sandybridge.md",
            "platform-linux-x86_64.md",
        ],
        "docs/plans/stage-59.md",
    );
    let plans = read("docs/plans/README.md");
    contains_all(&plans, &["stage-59.md", "E59-01"], "docs/plans/README.md");
    let status = read("STATUS.md");
    contains_all(
        &status,
        &[
            "E59-01",
            "docs/spec/target-sandybridge.md",
            "docs/spec/platform-linux-x86_64.md",
        ],
        "STATUS.md",
    );
    let arch = read("docs/architecture/multi-target-design.md");
    contains_all(&arch, &["E59-01", "59б"], "architecture RFC");
    let readme = read("README.md");
    contains_all(
        &readme,
        &[
            "docs/spec/target-sandybridge.md",
            "docs/spec/platform-linux-x86_64.md",
        ],
        "README.md",
    );
    assert!(
        !readme.contains("[--ir]"),
        "README.md: в CLI остался удалённый флаг [--ir]"
    );
    let results = read("docs/results.md");
    assert!(
        results.contains("## Этап 59") && results.contains("E59-01"),
        "docs/results.md: нет записи E59-01"
    );
    let ci = read("docs/ci.md");
    assert!(
        ci.contains("E59-01") || ci.contains("E59-02"),
        "docs/ci.md: нет текущего состояния этапа 59"
    );
}
