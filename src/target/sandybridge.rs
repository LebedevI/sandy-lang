//! Профиль цели: Intel Xeon E3-1270 (Sandy Bridge, x86-64-v2 + AVX 1.0).
//!
//! Это единственное место в компиляторе, где записаны имя микроархитектуры,
//! состав разрешённых и запрещённых наборов инструкций, ширина вектора,
//! кэш-линия, ABI и регистровые пулы. Комментарии других модулей могут
//! ссылаться на Sandy Bridge, но код и тексты сообщений берут данные отсюда.

use super::{Registers, TargetDescription};

/// Пул скретч-регистров общего назначения: всё, кроме `rsp` и `rbp`.
pub const INT_POOL: [&str; 9] = ["rax", "rcx", "rdx", "rsi", "rdi", "r8", "r9", "r10", "r11"];
/// Те же регистры в 32-битной форме.
pub const INT_POOL32: [&str; 9] = [
    "eax", "ecx", "edx", "esi", "edi", "r8d", "r9d", "r10d", "r11d",
];
/// Те же регистры в 16-битной форме.
pub const INT_POOL16: [&str; 9] = ["ax", "cx", "dx", "si", "di", "r8w", "r9w", "r10w", "r11w"];
/// Те же регистры в 8-битной форме.
pub const INT_POOL8: [&str; 9] = ["al", "cl", "dl", "sil", "dil", "r8b", "r9b", "r10b", "r11b"];
/// Количество векторных регистров (xmm0–xmm15 / ymm0–ymm15).
pub const VEC_POOL: usize = 16;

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
        gpr_pool: INT_POOL.len(),
        vec_pool: VEC_POOL,
    },
    asm_target_comment: "; Цель: x86-64 (Sandy Bridge, AVX 1.0, без AVX2/FMA/BMI)",
};
