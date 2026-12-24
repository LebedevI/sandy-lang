//! Таблицы System V AMD64 ABI для x86-64 backend'а (этап 56).
//!
//! Имена регистров аргументов и их порядок; лимиты параметров проверяет
//! `sema` (`MAX_INT_PARAMS = 6`, `MAX_VEC_PARAMS = 8`).

/// Целочисленные регистры аргументов (System V AMD64 ABI).
pub(super) const ARG_REGS: [&str; 6] = ["rdi", "rsi", "rdx", "rcx", "r8", "r9"];
/// Векторные/плавающие регистры аргументов.
pub(super) const XMM_REGS: [&str; 8] = [
    "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7",
];
