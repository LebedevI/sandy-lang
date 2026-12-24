//! Платформа linux/x86-64 (этап 56): тулчейн `nasm -f elf64` + `ld` и
//! соглашения об именах инструментов/переменных окружения.
//!
//! Перенесено из `src/main.rs` без изменения поведения: те же переменные
//! `SANDY_NASM`/`SANDY_LD`, тот же поиск в `PATH` и `~/.local/bin`, те же
//! командные строки (`nasm -f elf64 -o <obj> <asm>`, `ld -o <exe>
//! [-s -z noseparate-code] <obj>`). Диагностики (`E_TOOL_NOT_FOUND`/
//! `E_TOOL_FAILED`) по-прежнему формирует CLI по результату [`ToolRun`].

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Имя ассемблера платформы.
pub const ASSEMBLER_NAME: &str = "nasm";
/// Переменная окружения с путём к ассемблеру.
pub const ASSEMBLER_ENV: &str = "SANDY_NASM";
/// Имя компоновщика платформы.
pub const LINKER_NAME: &str = "ld";
/// Переменная окружения с путём к компоновщику.
pub const LINKER_ENV: &str = "SANDY_LD";

/// Аргументы ассемблера: формат объекта ELF64.
const ASSEMBLER_ARGS: [&str; 2] = ["-f", "elf64"];
/// Флаги минимального ELF (`--strip`): без таблицы символов и без раздельных
/// страниц кода/данных.
const LINKER_STRIP_ARGS: [&str; 3] = ["-s", "-z", "noseparate-code"];

/// Результат запуска внешнего инструмента тулчейна.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRun {
    /// Инструмент завершился с кодом 0.
    pub ok: bool,
    /// stdout инструмента (UTF-8 с заменой).
    pub stdout: String,
    /// stderr инструмента (UTF-8 с заменой).
    pub stderr: String,
    /// Код возврата, если процесс стартовал и завершился сам.
    pub exit_code: Option<i32>,
    /// Ошибка запуска процесса (`Err` от `Command::output`).
    pub spawn_error: Option<String>,
}

/// Поиск инструмента: переменная окружения → `PATH` → `~/.local/bin`.
pub fn find_tool(name: &str, env_var: &str) -> Option<PathBuf> {
    if let Ok(p) = env::var(env_var) {
        let path = PathBuf::from(p);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Ok(path_env) = env::var("PATH") {
        for dir in path_env.split(':') {
            if dir.is_empty() {
                continue;
            }
            let cand = Path::new(dir).join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    // Запасной вариант: ~/.local/bin (наша сборка без root).
    if let Ok(home) = env::var("HOME") {
        let cand = Path::new(&home).join(".local/bin").join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// Ассемблер платформы (`nasm`, переменная `SANDY_NASM`).
pub fn find_assembler() -> Option<PathBuf> {
    find_tool(ASSEMBLER_NAME, ASSEMBLER_ENV)
}

/// Компоновщик платформы (`ld`, переменная `SANDY_LD`).
pub fn find_linker() -> Option<PathBuf> {
    find_tool(LINKER_NAME, LINKER_ENV)
}

/// Запуск ассемблера: `nasm -f elf64 -o <obj> <asm>`.
pub fn assemble(assembler: &Path, asm: &Path, obj: &Path) -> ToolRun {
    let mut cmd = Command::new(assembler);
    cmd.args(ASSEMBLER_ARGS).arg("-o").arg(obj).arg(asm);
    run(&mut cmd)
}

/// Запуск компоновщика: `ld -o <exe> [-s -z noseparate-code] <obj>`.
pub fn link(linker: &Path, obj: &Path, exe: &Path, strip: bool) -> ToolRun {
    let mut cmd = Command::new(linker);
    cmd.arg("-o").arg(exe);
    if strip {
        cmd.args(LINKER_STRIP_ARGS);
    }
    cmd.arg(obj);
    run(&mut cmd)
}

fn run(cmd: &mut Command) -> ToolRun {
    match cmd.output() {
        Ok(out) => ToolRun {
            ok: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            exit_code: out.status.code(),
            spawn_error: None,
        },
        Err(error) => ToolRun {
            ok: false,
            stdout: String::new(),
            stderr: String::new(),
            exit_code: None,
            spawn_error: Some(error.to_string()),
        },
    }
}
