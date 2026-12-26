//! Таблицы System V AMD64 ABI и фиксированные регистровые ограничения
//! инструкций x86-64 (этап 56; расширено в E61-02).
//!
//! Имена регистров аргументов и их порядок; лимиты параметров проверяет
//! `sema` (`MAX_INT_PARAMS = 6`, `MAX_VEC_PARAMS = 8`). Здесь же — явное
//! описание fixed register constraints и консервативная модель клобберов для
//! будущего глобального аллокатора регистров (E61-03): кодоген E61-02 это
//! описание не использует, поведение `.asm` не меняется.

use crate::target::{GPR_CALLER_SAVED, PhysReg, VEC_CALLER_SAVED};

/// Целочисленные регистры аргументов `Call` (System V AMD64 ABI):
/// `rdi`, `rsi`, `rdx`, `rcx`, `r8`, `r9`.
pub const ARG_REGS: [&str; 6] = ["rdi", "rsi", "rdx", "rcx", "r8", "r9"];
/// Векторные/плавающие регистры аргументов `Call`: `xmm0`–`xmm7`.
pub const XMM_REGS: [&str; 8] = [
    "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7",
];

/// Возврат `Call` для целых/указателей — `rax`.
pub const INT_RETURN: &str = "rax";
/// Возврат `Call` для float/векторов — `xmm0` (`ymm0` для 256-битных).
pub const VEC_RETURN: &str = "xmm0";

/// `idiv`/`div`: делимое — пара `rdx:rax` (старшая половина `rdx`, младшая
/// `rax`), результат/остаток тоже в `rax`/`rdx`.
pub const DIV_LOW: &str = "rax";
pub const DIV_HIGH: &str = "rdx";

/// Переменный сдвиг: счётчик строго в `cl` (младший байт `rcx`); `rcx` входит
/// в скретч-резерв цели.
pub const SHIFT_COUNT: &str = "cl";

/// Атомарные lock-операции (`atomic.*`): фиксированных регистров нет —
/// адрес и значение аллоцируются свободно (инструкция сама берёт адрес из
/// памяти/регистра).
pub const ATOMIC_FIXED_REGS: [&str; 0] = [];

/// `syscall`: аргументы ядра — `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9`
/// (пятый — `r10`, не `rcx`); возврат — `rax`.
pub const SYSCALL_ARG_REGS: [&str; 6] = ["rdi", "rsi", "rdx", "r10", "r8", "r9"];
pub const SYSCALL_RETURN: &str = "rax";
/// `syscall` разрушает `rcx` (адрес возврата) и `r11` (rflags).
pub const SYSCALL_CLOBBERS: [&str; 2] = ["rcx", "r11"];

/// `thread.spawn` (`clone`): `rdi`, `rsi`, `rdx`, `r10`, `r8`, `rax` (номер
/// вызова и возврат tid); клоббер — `rcx`/`r11`.
pub const SPAWN_REGS: [&str; 6] = ["rdi", "rsi", "rdx", "r10", "r8", "rax"];
pub const SPAWN_CLOBBERS: [&str; 2] = ["rcx", "r11"];

/// Консервативная модель клобберов вызова для аллокатора (E61-02): любой
/// пользовательский `call`, рантайм-хелпер `__rt_*`, guard границ и
/// `print.*` может затирать ВСЕ caller-saved GPR (включая скретч `rcx`/`r11`)
/// и ВСЕ XMM/YMM; callee-saved GPR (`rbx`, `r12`–`r15`) вызываемый обязан
/// сохранять, и `__rt_*` в `runtime.rs` их не трогают (страж в тестах).
/// Точная таблица клобберов по хелперам — отдельное решение по замеру.
pub const CALL_GPR_CLOBBERS: &[PhysReg] = &GPR_CALLER_SAVED;
pub const CALL_VEC_CLOBBERS: &[&str] = &VEC_CALLER_SAVED;
