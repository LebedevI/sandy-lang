//! Профиль цели: Intel Xeon E3-1270 (Sandy Bridge, x86-64-v2 + AVX 1.0).
//!
//! Это единственное место в компиляторе, где записаны имя микроархитектуры,
//! состав разрешённых и запрещённых наборов инструкций, ширина вектора,
//! кэш-линия, ABI и регистровые пулы. Комментарии других модулей могут
//! ссылаться на Sandy Bridge, но код и тексты сообщений берут данные отсюда.

use super::{PhysReg, Registers, TargetDescription};

// Целочисленные регистры цели (этап 61, E61-02): одна запись на регистр
// хранит все формы имени 64/32/16/8 бит, чтобы ширины не расходились.
pub const RAX: PhysReg = PhysReg {
    name64: "rax",
    name32: "eax",
    name16: "ax",
    name8: "al",
};
pub const RBX: PhysReg = PhysReg {
    name64: "rbx",
    name32: "ebx",
    name16: "bx",
    name8: "bl",
};
pub const RCX: PhysReg = PhysReg {
    name64: "rcx",
    name32: "ecx",
    name16: "cx",
    name8: "cl",
};
pub const RDX: PhysReg = PhysReg {
    name64: "rdx",
    name32: "edx",
    name16: "dx",
    name8: "dl",
};
pub const RSI: PhysReg = PhysReg {
    name64: "rsi",
    name32: "esi",
    name16: "si",
    name8: "sil",
};
pub const RDI: PhysReg = PhysReg {
    name64: "rdi",
    name32: "edi",
    name16: "di",
    name8: "dil",
};
pub const R8: PhysReg = PhysReg {
    name64: "r8",
    name32: "r8d",
    name16: "r8w",
    name8: "r8b",
};
pub const R9: PhysReg = PhysReg {
    name64: "r9",
    name32: "r9d",
    name16: "r9w",
    name8: "r9b",
};
pub const R10: PhysReg = PhysReg {
    name64: "r10",
    name32: "r10d",
    name16: "r10w",
    name8: "r10b",
};
pub const R11: PhysReg = PhysReg {
    name64: "r11",
    name32: "r11d",
    name16: "r11w",
    name8: "r11b",
};
pub const R12: PhysReg = PhysReg {
    name64: "r12",
    name32: "r12d",
    name16: "r12w",
    name8: "r12b",
};
pub const R13: PhysReg = PhysReg {
    name64: "r13",
    name32: "r13d",
    name16: "r13w",
    name8: "r13b",
};
pub const R14: PhysReg = PhysReg {
    name64: "r14",
    name32: "r14d",
    name16: "r14w",
    name8: "r14b",
};
pub const R15: PhysReg = PhysReg {
    name64: "r15",
    name32: "r15d",
    name16: "r15w",
    name8: "r15b",
};

/// Caller-saved GPR по System V AMD64 (9): `rax`, `rcx`, `rdx`, `rsi`, `rdi`,
/// `r8`–`r11`.
pub const GPR_CALLER_SAVED: [PhysReg; 9] = [RAX, RCX, RDX, RSI, RDI, R8, R9, R10, R11];
/// Callee-saved GPR по System V AMD64 (5): `rbx`, `r12`–`r15`.
pub const GPR_CALLEE_SAVED: [PhysReg; 5] = [RBX, R12, R13, R14, R15];
/// Скретч-резерв GPR (2 caller-saved), не выдаётся аллокатору: `rcx` (`cl`
/// для переменных сдвигов и клоббер syscall) и `r11` (клоббер syscall,
/// временный регистр параллельных пересылок).
pub const GPR_SCRATCH: [PhysReg; 2] = [RCX, R11];
/// Весь целочисленный пул цели (14): все GPR, кроме `rsp`/`rbp`.
pub const GPR_ALL: [PhysReg; 14] = [
    RAX, RCX, RDX, RSI, RDI, R8, R9, R10, R11, RBX, R12, R13, R14, R15,
];

/// Фактический пул целочисленных регистров текущего кодогена: прежние
/// 9 caller-saved. E61-02 добавляет `rbx`/`r12`–`r15` только в метаданные цели
/// и ABI-описание; кодоген и `.asm` до E61-03 не меняются.
pub const INT_POOL: [&str; 9] = [
    RAX.name64, RCX.name64, RDX.name64, RSI.name64, RDI.name64, R8.name64, R9.name64, R10.name64,
    R11.name64,
];
/// Те же регистры в 32-битной форме.
pub const INT_POOL32: [&str; 9] = [
    RAX.name32, RCX.name32, RDX.name32, RSI.name32, RDI.name32, R8.name32, R9.name32, R10.name32,
    R11.name32,
];
/// Те же регистры в 16-битной форме.
pub const INT_POOL16: [&str; 9] = [
    RAX.name16, RCX.name16, RDX.name16, RSI.name16, RDI.name16, R8.name16, R9.name16, R10.name16,
    R11.name16,
];
/// Те же регистры в 8-битной форме.
pub const INT_POOL8: [&str; 9] = [
    RAX.name8, RCX.name8, RDX.name8, RSI.name8, RDI.name8, R8.name8, R9.name8, R10.name8, R11.name8,
];

/// Все векторные регистры цели (xmm0–xmm15 / ymm0–ymm15): по System V AMD64
/// все caller-saved; скалярные float и векторы делят один пул.
pub const VEC_CALLER_SAVED: [&str; 16] = [
    "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7", "xmm8", "xmm9", "xmm10",
    "xmm11", "xmm12", "xmm13", "xmm14", "xmm15",
];
/// Скретч-резерв векторных регистров (2), не выдаётся аллокатору:
/// `xmm14`, `xmm15`.
pub const VEC_SCRATCH: [&str; 2] = ["xmm14", "xmm15"];
/// Количество векторных регистров (xmm0–xmm15 / ymm0–ymm15).
pub const VEC_POOL: usize = VEC_CALLER_SAVED.len();

/// Профиль Sandy Bridge: `--dump-spec` → `target`.
///
/// `forbidden` перечисляет наборы в том виде, в каком они попадают в
/// `--dump-spec` (`unsupported.instruction_sets` и `target.forbidden`).
pub const SANDYBRIDGE: TargetDescription = TargetDescription {
    os: "linux",
    arch: "x86_64",
    arch_display: "x86-64",
    microarch: "sandybridge",
    microarch_display: "Sandy Bridge",
    features: &[
        "x86-64-v2",
        "AVX",
        "SSE4.2",
        "AES-NI",
        "PCLMULQDQ",
        "POPCNT",
    ],
    forbidden: &["AVX2", "FMA", "BMI1", "BMI2", "AVX-512", "VAES"],
    vector_width_bits: 256,
    cache_line_bytes: 64,
    abi: "System V AMD64 ABI",
    asm_syntax: "NASM",
    registers: Registers {
        gpr_pool: GPR_ALL.len(),
        vec_pool: VEC_POOL,
        caller_saved: &GPR_CALLER_SAVED,
        callee_saved: &GPR_CALLEE_SAVED,
        scratch: &GPR_SCRATCH,
        vec_scratch: &VEC_SCRATCH,
    },
    asm_target_comment: "; Цель: x86-64 (Sandy Bridge, AVX 1.0, без AVX2/FMA/BMI)",
};
