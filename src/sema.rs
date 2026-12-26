//! Семантический анализатор и проверка типов.
//!
//! Задача модуля — жёстко пресекать всё, что не имеет смысла или не влезает
//! в набор инструкций Sandy Bridge: неизвестные операции, неверные типы,
//! обращения к необъявленным переменным, функции без `ret` и т.п.
//!
//! Таблица `builtin_sig` — единственный источник истины о допустимых
//! операциях. Всё, чего в ней нет (AVX2, FMA, BMI, AVX-512, ...), отвергается
//! с диагностикой, объясняющей причину.

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{Expr, FnDef, Program, Span, Stmt, Ty};
use crate::diagnostic::{Diagnostic, DiagnosticCode, Stage};
use crate::suggestions::{nearest, nearest_operation};

pub type SemaError = Diagnostic;

fn sema_error(code: DiagnosticCode, message: impl Into<String>, span: Span) -> SemaError {
    Diagnostic::source(code, Stage::Sema, span, message)
}

/// Сигнатура встроенной операции.
/// Пределы ABI System V AMD64 на параметры функции (единый источник для
/// проверки в `check_fn` и экспорта `--dump-spec`).
pub const MAX_INT_PARAMS: usize = 6;
pub const MAX_VEC_PARAMS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sig {
    pub params: &'static [Ty],
    pub ret: Ty,
}

const fn sig(params: &'static [Ty], ret: Ty) -> Sig {
    Sig { params, ret }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltinOp {
    pub name: &'static str,
    pub sig: Sig,
}

pub static BUILTIN_OPS: &[BuiltinOp] = &[
    BuiltinOp {
        name: "aes.dec",
        sig: sig(&[Ty::Vec4i, Ty::Vec4i], Ty::Vec4i),
    },
    BuiltinOp {
        name: "aes.dec_last",
        sig: sig(&[Ty::Vec4i, Ty::Vec4i], Ty::Vec4i),
    },
    BuiltinOp {
        name: "aes.enc",
        sig: sig(&[Ty::Vec4i, Ty::Vec4i], Ty::Vec4i),
    },
    BuiltinOp {
        name: "aes.enc_last",
        sig: sig(&[Ty::Vec4i, Ty::Vec4i], Ty::Vec4i),
    },
    BuiltinOp {
        name: "aes.imc",
        sig: sig(&[Ty::Vec4i], Ty::Vec4i),
    },
    BuiltinOp {
        name: "alloc_aligned",
        sig: sig(&[Ty::I64, Ty::I64], Ty::Ptr),
    },
    BuiltinOp {
        name: "atomic.add_i64",
        sig: sig(&[Ty::Ptr, Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "atomic.load_i64",
        sig: sig(&[Ty::Ptr, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "atomic.store_i64",
        sig: sig(&[Ty::Ptr, Ty::I64, Ty::I64], Ty::Void),
    },
    BuiltinOp {
        name: "avx.add_pd",
        sig: sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.add_ps",
        sig: sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.all_ones_pd",
        sig: sig(&[], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.all_ones_ps",
        sig: sig(&[], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.and_pd",
        sig: sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.and_ps",
        sig: sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.blendv_pd",
        sig: sig(&[Ty::Vec4d, Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.blendv_ps",
        sig: sig(&[Ty::Vec8f, Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.broadcast_sd",
        sig: sig(&[Ty::F64], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.broadcast_ss",
        sig: sig(&[Ty::F32], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.cast_f128_lo",
        sig: sig(&[Ty::Vec8f], Ty::Vec4f),
    },
    BuiltinOp {
        name: "avx.cmp_eq_pd",
        sig: sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.cmp_eq_ps",
        sig: sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.cmp_ge_pd",
        sig: sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.cmp_ge_ps",
        sig: sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.cmp_gt_pd",
        sig: sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.cmp_gt_ps",
        sig: sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.cmp_le_pd",
        sig: sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.cmp_le_ps",
        sig: sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.cmp_lt_pd",
        sig: sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.cmp_lt_ps",
        sig: sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.cmp_ne_pd",
        sig: sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.cmp_ne_ps",
        sig: sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.div_pd",
        sig: sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.div_ps",
        sig: sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.extract_f128_hi",
        sig: sig(&[Ty::Vec8f], Ty::Vec4f),
    },
    BuiltinOp {
        name: "avx.hadd_pd",
        sig: sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.hadd_ps",
        sig: sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.load_pd",
        sig: sig(&[Ty::Ptr, Ty::I64], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.load_ps",
        sig: sig(&[Ty::Ptr, Ty::I64], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.max_pd",
        sig: sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.max_ps",
        sig: sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.min_pd",
        sig: sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.min_ps",
        sig: sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.movemask_pd",
        sig: sig(&[Ty::Vec4d], Ty::I64),
    },
    BuiltinOp {
        name: "avx.movemask_ps",
        sig: sig(&[Ty::Vec8f], Ty::I64),
    },
    BuiltinOp {
        name: "avx.mul_pd",
        sig: sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.mul_ps",
        sig: sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.or_pd",
        sig: sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.or_ps",
        sig: sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.reduce_add_pd",
        sig: sig(&[Ty::Vec4d], Ty::F64),
    },
    BuiltinOp {
        name: "avx.reduce_add_ps",
        sig: sig(&[Ty::Vec8f], Ty::F32),
    },
    BuiltinOp {
        name: "avx.rsqrt_ps",
        sig: sig(&[Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.sqrt_pd",
        sig: sig(&[Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.sqrt_ps",
        sig: sig(&[Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.store_pd",
        sig: sig(&[Ty::Ptr, Ty::I64, Ty::Vec4d], Ty::Void),
    },
    BuiltinOp {
        name: "avx.store_ps",
        sig: sig(&[Ty::Ptr, Ty::I64, Ty::Vec8f], Ty::Void),
    },
    BuiltinOp {
        name: "avx.sub_pd",
        sig: sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.sub_ps",
        sig: sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "avx.xor_pd",
        sig: sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
    },
    BuiltinOp {
        name: "avx.xor_ps",
        sig: sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
    },
    BuiltinOp {
        name: "cpu.pause",
        sig: sig(&[], Ty::Void),
    },
    BuiltinOp {
        name: "f32.add",
        sig: sig(&[Ty::F32, Ty::F32], Ty::F32),
    },
    BuiltinOp {
        name: "f32.div",
        sig: sig(&[Ty::F32, Ty::F32], Ty::F32),
    },
    BuiltinOp {
        name: "f32.eq",
        sig: sig(&[Ty::F32, Ty::F32], Ty::I64),
    },
    BuiltinOp {
        name: "f32.ge",
        sig: sig(&[Ty::F32, Ty::F32], Ty::I64),
    },
    BuiltinOp {
        name: "f32.gt",
        sig: sig(&[Ty::F32, Ty::F32], Ty::I64),
    },
    BuiltinOp {
        name: "f32.le",
        sig: sig(&[Ty::F32, Ty::F32], Ty::I64),
    },
    BuiltinOp {
        name: "f32.lt",
        sig: sig(&[Ty::F32, Ty::F32], Ty::I64),
    },
    BuiltinOp {
        name: "f32.mul",
        sig: sig(&[Ty::F32, Ty::F32], Ty::F32),
    },
    BuiltinOp {
        name: "f32.ne",
        sig: sig(&[Ty::F32, Ty::F32], Ty::I64),
    },
    BuiltinOp {
        name: "f32.sub",
        sig: sig(&[Ty::F32, Ty::F32], Ty::F32),
    },
    BuiltinOp {
        name: "f32.to_f64",
        sig: sig(&[Ty::F32], Ty::F64),
    },
    BuiltinOp {
        name: "f32.to_i64",
        sig: sig(&[Ty::F32], Ty::I64),
    },
    BuiltinOp {
        name: "f64.add",
        sig: sig(&[Ty::F64, Ty::F64], Ty::F64),
    },
    BuiltinOp {
        name: "f64.div",
        sig: sig(&[Ty::F64, Ty::F64], Ty::F64),
    },
    BuiltinOp {
        name: "f64.eq",
        sig: sig(&[Ty::F64, Ty::F64], Ty::I64),
    },
    BuiltinOp {
        name: "f64.ge",
        sig: sig(&[Ty::F64, Ty::F64], Ty::I64),
    },
    BuiltinOp {
        name: "f64.gt",
        sig: sig(&[Ty::F64, Ty::F64], Ty::I64),
    },
    BuiltinOp {
        name: "f64.le",
        sig: sig(&[Ty::F64, Ty::F64], Ty::I64),
    },
    BuiltinOp {
        name: "f64.lt",
        sig: sig(&[Ty::F64, Ty::F64], Ty::I64),
    },
    BuiltinOp {
        name: "f64.mul",
        sig: sig(&[Ty::F64, Ty::F64], Ty::F64),
    },
    BuiltinOp {
        name: "f64.ne",
        sig: sig(&[Ty::F64, Ty::F64], Ty::I64),
    },
    BuiltinOp {
        name: "f64.sub",
        sig: sig(&[Ty::F64, Ty::F64], Ty::F64),
    },
    BuiltinOp {
        name: "f64.to_f32",
        sig: sig(&[Ty::F64], Ty::F32),
    },
    BuiltinOp {
        name: "f64.to_i64",
        sig: sig(&[Ty::F64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.add",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.and",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.ctz",
        sig: sig(&[Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.div",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.eq",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.ge",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.gt",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.le",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.lt",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.mul",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.ne",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.or",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.rem",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.sar",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.shl",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.shr",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.sub",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "i64.to_f32",
        sig: sig(&[Ty::I64], Ty::F32),
    },
    BuiltinOp {
        name: "i64.to_f64",
        sig: sig(&[Ty::I64], Ty::F64),
    },
    BuiltinOp {
        name: "i64.xor",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "load.f32",
        sig: sig(&[Ty::Ptr, Ty::I64], Ty::F32),
    },
    BuiltinOp {
        name: "load.f64",
        sig: sig(&[Ty::Ptr, Ty::I64], Ty::F64),
    },
    BuiltinOp {
        name: "load.i64",
        sig: sig(&[Ty::Ptr, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "load.ptr",
        sig: sig(&[Ty::Ptr, Ty::I64], Ty::Ptr),
    },
    BuiltinOp {
        name: "load.u16",
        sig: sig(&[Ty::Ptr, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "load.u32",
        sig: sig(&[Ty::Ptr, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "load.u8",
        sig: sig(&[Ty::Ptr, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "print.f64",
        sig: sig(&[Ty::F64], Ty::Void),
    },
    BuiltinOp {
        name: "print.hex64",
        sig: sig(&[Ty::I64], Ty::Void),
    },
    BuiltinOp {
        name: "print.i64",
        sig: sig(&[Ty::I64], Ty::Void),
    },
    BuiltinOp {
        name: "print.str",
        sig: sig(&[Ty::Ptr], Ty::Void),
    },
    BuiltinOp {
        name: "ptr.add",
        sig: sig(&[Ty::Ptr, Ty::I64], Ty::Ptr),
    },
    BuiltinOp {
        name: "sse.add_epi32",
        sig: sig(&[Ty::Vec4i, Ty::Vec4i], Ty::Vec4i),
    },
    BuiltinOp {
        name: "sse.add_ps",
        sig: sig(&[Ty::Vec4f, Ty::Vec4f], Ty::Vec4f),
    },
    BuiltinOp {
        name: "sse.and_epi32",
        sig: sig(&[Ty::Vec4i, Ty::Vec4i], Ty::Vec4i),
    },
    BuiltinOp {
        name: "sse.broadcast_epi32",
        sig: sig(&[Ty::I64], Ty::Vec4i),
    },
    BuiltinOp {
        name: "sse.broadcast_ss",
        sig: sig(&[Ty::F32], Ty::Vec4f),
    },
    BuiltinOp {
        name: "sse.broadcast_u8",
        sig: sig(&[Ty::I64], Ty::Vec4i),
    },
    BuiltinOp {
        name: "sse.cmpeq_epi8",
        sig: sig(&[Ty::Vec4i, Ty::Vec4i], Ty::Vec4i),
    },
    BuiltinOp {
        name: "sse.div_ps",
        sig: sig(&[Ty::Vec4f, Ty::Vec4f], Ty::Vec4f),
    },
    BuiltinOp {
        name: "sse.extract_f32_0",
        sig: sig(&[Ty::Vec4f], Ty::F32),
    },
    BuiltinOp {
        name: "sse.hadd_ps",
        sig: sig(&[Ty::Vec4f, Ty::Vec4f], Ty::Vec4f),
    },
    BuiltinOp {
        name: "sse.load_epi32",
        sig: sig(&[Ty::Ptr, Ty::I64], Ty::Vec4i),
    },
    BuiltinOp {
        name: "sse.load_ps",
        sig: sig(&[Ty::Ptr, Ty::I64], Ty::Vec4f),
    },
    BuiltinOp {
        name: "sse.movemask_epi8",
        sig: sig(&[Ty::Vec4i], Ty::I64),
    },
    BuiltinOp {
        name: "sse.mul_epi32",
        sig: sig(&[Ty::Vec4i, Ty::Vec4i], Ty::Vec4i),
    },
    BuiltinOp {
        name: "sse.mul_ps",
        sig: sig(&[Ty::Vec4f, Ty::Vec4f], Ty::Vec4f),
    },
    BuiltinOp {
        name: "sse.store_epi32",
        sig: sig(&[Ty::Ptr, Ty::I64, Ty::Vec4i], Ty::Void),
    },
    BuiltinOp {
        name: "sse.store_ps",
        sig: sig(&[Ty::Ptr, Ty::I64, Ty::Vec4f], Ty::Void),
    },
    BuiltinOp {
        name: "sse.sub_epi32",
        sig: sig(&[Ty::Vec4i, Ty::Vec4i], Ty::Vec4i),
    },
    BuiltinOp {
        name: "sse.sub_ps",
        sig: sig(&[Ty::Vec4f, Ty::Vec4f], Ty::Vec4f),
    },
    BuiltinOp {
        name: "sse.xor_si128",
        sig: sig(&[Ty::Vec4i, Ty::Vec4i], Ty::Vec4i),
    },
    BuiltinOp {
        name: "sse4.crc32_u64",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "store.f32",
        sig: sig(&[Ty::Ptr, Ty::I64, Ty::F32], Ty::Void),
    },
    BuiltinOp {
        name: "store.f64",
        sig: sig(&[Ty::Ptr, Ty::I64, Ty::F64], Ty::Void),
    },
    BuiltinOp {
        name: "store.i64",
        sig: sig(&[Ty::Ptr, Ty::I64, Ty::I64], Ty::Void),
    },
    BuiltinOp {
        name: "store.ptr",
        sig: sig(&[Ty::Ptr, Ty::I64, Ty::Ptr], Ty::Void),
    },
    BuiltinOp {
        name: "store.u16",
        sig: sig(&[Ty::Ptr, Ty::I64, Ty::I64], Ty::Void),
    },
    BuiltinOp {
        name: "store.u32",
        sig: sig(&[Ty::Ptr, Ty::I64, Ty::I64], Ty::Void),
    },
    BuiltinOp {
        name: "store.u8",
        sig: sig(&[Ty::Ptr, Ty::I64, Ty::I64], Ty::Void),
    },
    BuiltinOp {
        name: "str.len",
        sig: sig(&[Ty::Ptr], Ty::I64),
    },
    BuiltinOp {
        name: "str.ptr",
        sig: sig(&[Ty::Ptr], Ty::Ptr),
    },
    BuiltinOp {
        name: "sys.accept",
        sig: sig(&[Ty::I64, Ty::Ptr, Ty::Ptr], Ty::I64),
    },
    BuiltinOp {
        name: "sys.argc",
        sig: sig(&[], Ty::I64),
    },
    BuiltinOp {
        name: "sys.argv",
        sig: sig(&[Ty::I64], Ty::Ptr),
    },
    BuiltinOp {
        name: "sys.bind",
        sig: sig(&[Ty::I64, Ty::Ptr, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "sys.clock_gettime",
        sig: sig(&[Ty::I64, Ty::Ptr], Ty::I64),
    },
    BuiltinOp {
        name: "sys.close",
        sig: sig(&[Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "sys.connect",
        sig: sig(&[Ty::I64, Ty::Ptr, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "sys.exit",
        sig: sig(&[Ty::I64], Ty::Never),
    },
    BuiltinOp {
        name: "sys.fstat",
        sig: sig(&[Ty::I64, Ty::Ptr], Ty::I64),
    },
    BuiltinOp {
        name: "sys.futex_wait",
        sig: sig(&[Ty::Ptr, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "sys.futex_wake",
        sig: sig(&[Ty::Ptr, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "sys.getdents64",
        sig: sig(&[Ty::I64, Ty::Ptr, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "sys.getuid",
        sig: sig(&[], Ty::I64),
    },
    BuiltinOp {
        name: "sys.listen",
        sig: sig(&[Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "sys.mmap",
        sig: sig(
            &[Ty::Ptr, Ty::I64, Ty::I64, Ty::I64, Ty::I64, Ty::I64],
            Ty::Ptr,
        ),
    },
    BuiltinOp {
        name: "sys.munmap",
        sig: sig(&[Ty::Ptr, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "sys.open",
        sig: sig(&[Ty::Ptr, Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "sys.read",
        sig: sig(&[Ty::I64, Ty::Ptr, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "sys.setsockopt",
        sig: sig(&[Ty::I64, Ty::I64, Ty::I64, Ty::Ptr, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "sys.sig_ignore",
        sig: sig(&[Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "sys.socket",
        sig: sig(&[Ty::I64, Ty::I64, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "sys.write",
        sig: sig(&[Ty::I64, Ty::Ptr, Ty::I64], Ty::I64),
    },
    BuiltinOp {
        name: "thread.spawn",
        sig: sig(&[Ty::Ptr, Ty::Ptr, Ty::Ptr], Ty::I64),
    },
    BuiltinOp {
        name: "time.now_ns",
        sig: sig(&[], Ty::I64),
    },
    // Переносимые операции `vec.*` (E59-02): `sig` — образец специализации
    // T = vec4f; реальные сигнатуры параметричны по T и вычисляются
    // `crate::vec::concrete_sig`, `--dump-spec` печатает параметрический вид.
    BuiltinOp {
        name: "vec.add",
        sig: sig(&[Ty::Vec4f, Ty::Vec4f], Ty::Vec4f),
    },
    BuiltinOp {
        name: "vec.load",
        sig: sig(&[Ty::Ptr, Ty::I64], Ty::Vec4f),
    },
    BuiltinOp {
        name: "vec.mul",
        sig: sig(&[Ty::Vec4f, Ty::Vec4f], Ty::Vec4f),
    },
    BuiltinOp {
        name: "vec.splat",
        sig: sig(&[Ty::F32], Ty::Vec4f),
    },
    BuiltinOp {
        name: "vec.store",
        sig: sig(&[Ty::Ptr, Ty::I64, Ty::Vec4f], Ty::Void),
    },
];

pub fn builtin_sig(op: &str) -> Option<Sig> {
    BUILTIN_OPS
        .binary_search_by_key(&op, |builtin| builtin.name)
        .ok()
        .map(|index| BUILTIN_OPS[index].sig)
}

#[cfg(test)]
mod builtin_tests {
    use super::{BUILTIN_OPS, builtin_sig};

    #[test]
    fn builtin_table_is_sorted_unique_and_searchable() {
        assert_eq!(BUILTIN_OPS.len(), 176);
        for (index, builtin) in BUILTIN_OPS.iter().enumerate() {
            if let Some(previous) = index.checked_sub(1) {
                assert!(BUILTIN_OPS[previous].name < builtin.name);
            }
            assert_eq!(builtin_sig(builtin.name), Some(builtin.sig));
        }
        assert_eq!(builtin_sig("unknown.operation"), None);
    }
}

/// Набор инструкций, запрещённый для активной цели, если операция относится к
/// запрещённому классу (`avx2`/`fma`/`bmi`/`avx512`); `None` — не относится.
///
/// Обёртка над [`hint_unsupported`]: верификатор IR (этап 58) использует её,
/// чтобы отвергать запрещённые целью операции независимо от sema.
pub fn unsupported_feature(op: &str) -> Option<&'static str> {
    hint_unsupported(op).map(|(feature, _)| feature)
}

fn hint_unsupported(op: &str) -> Option<(&'static str, String)> {
    let target = crate::target::active();
    let name = target.microarch_display;
    let lower = op.to_ascii_lowercase();
    if lower.contains("avx2") || lower.contains("epi32_256") || lower.contains("epi64") {
        Some((
            "avx2",
            format!("AVX2 и 256-битные целочисленные операции на {name} недопустимы"),
        ))
    } else if lower.contains("fma") {
        Some(("fma", format!("FMA3/FMA4 на {name} не поддерживается")))
    } else if lower.starts_with("bmi")
        || lower.contains("tzcnt")
        || lower.contains("lzcnt")
        || lower.contains("pdep")
        || lower.contains("pext")
        || lower.contains("shlx")
        || lower.contains("shrx")
    {
        Some(("bmi", format!("BMI1/BMI2 на {name} не поддерживается")))
    } else if lower.contains("avx512") || lower.contains("zmm") {
        Some(("avx512", format!("AVX-512 на {name} не поддерживается")))
    } else if lower.contains("ymm") && lower.contains("epi") {
        Some((
            "avx2",
            "256-битные целочисленные операции (YMM + целые) требуют AVX2".to_string(),
        ))
    } else {
        None
    }
}

pub fn check(prog: &Program) -> Result<(), Vec<SemaError>> {
    let mut errs = Vec::new();

    let mut seen: BTreeMap<&str, Span> = BTreeMap::new();
    for f in &prog.fns {
        if let Some(first) = seen.get(f.name.as_str()).copied() {
            errs.push(
                sema_error(
                    DiagnosticCode::SemaDuplicateName,
                    format!("функция `{}` объявлена повторно", f.name),
                    f.span,
                )
                .with_detail("name", f.name.as_str())
                .with_detail("namespace", "function")
                .with_detail("first_line", first.line.to_string())
                .with_detail("first_column", first.col.to_string()),
            );
        } else {
            seen.insert(f.name.as_str(), f.span);
        }
    }
    if !seen.contains_key("_start") {
        errs.push(
            sema_error(
                DiagnosticCode::SemaUnknownName,
                "нет точки входа: требуется функция `(fn _start () void ...)`",
                Span::new(0, 0),
            )
            .with_detail("name", "_start")
            .with_detail("namespace", "function"),
        );
    }

    for f in &prog.fns {
        if f.inline && f.name == "_start" {
            errs.push(
                sema_error(
                    DiagnosticCode::SemaInvalidInline,
                    "`_start` нельзя объявить как `inline fn`: точка входа вызывается ядром, а не из кода",
                    f.span,
                )
                .with_detail("function", "_start")
                .with_detail("reason", "start_inline"),
            );
        }
        if f.name == "_start" {
            if !f.params.is_empty() {
                errs.push(
                    sema_error(
                        DiagnosticCode::SemaInvalidDeclaration,
                        "`_start` не может иметь параметров: ядро передаёт argc/argv в стеке \
                          и никаких регистров не заполняет",
                        f.span,
                    )
                    .with_detail("function", "_start")
                    .with_detail("reason", "start_params"),
                );
            }
            if f.ret != Ty::Void {
                errs.push(
                    sema_error(
                        DiagnosticCode::SemaTypeMismatch,
                        format!(
                            "`_start` обязан возвращать `void`, а не `{}`: код возврата задаётся \
                             только `(sys.exit ...)`, иначе ядро получает мусор в rax",
                            f.ret
                        ),
                        f.span,
                    )
                    .with_detail("function", "_start")
                    .with_detail("context", "return_type")
                    .with_detail("expected", "void")
                    .with_detail("actual", f.ret.name()),
                );
            }
        }
        if f.name.starts_with("__inl_") {
            errs.push(
                sema_error(
                    DiagnosticCode::SemaInvalidInline,
                    "имена, начинающиеся с `__inl_`, зарезервированы за встраиванием функций",
                    f.span,
                )
                .with_detail("function", f.name.as_str())
                .with_detail("reason", "reserved_function_name"),
            );
        }
    }

    let table: BTreeMap<&str, &FnDef> = prog.fns.iter().map(|f| (f.name.as_str(), f)).collect();

    check_inline_rules(&prog.fns, &table, &mut errs);

    for f in &prog.fns {
        check_fn(f, &table, &mut errs);
    }

    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

struct FnCtx<'a> {
    fname: &'a str,
    ret: Ty,
    fns: &'a BTreeMap<&'a str, &'a FnDef>,
    /// Стек областей видимости: параметры + каждый блок.
    ///
    /// Значение — тип и span объявления (span нужен для
    /// `first_line`/`first_column` в диагностике дубликата). Повторное имя
    /// допустимо только в непересекающихся областях (ветки одного `if` и
    /// другие соседние блоки): затенение видимой переменной и дубликат в
    /// одном блоке — `E_SEMA_DUPLICATE_NAME` (E54-03).
    scopes: Vec<BTreeMap<String, (Ty, Span)>>,
    errs: Vec<SemaError>,
}

impl<'a> FnCtx<'a> {
    fn error_with_details(
        &mut self,
        code: DiagnosticCode,
        msg: impl Into<String>,
        span: Span,
        details: &[(&'static str, String)],
    ) {
        let mut diagnostic = sema_error(code, msg, span);
        for (key, value) in details {
            diagnostic = diagnostic.with_detail(*key, value.clone());
        }
        self.errs.push(diagnostic);
    }

    fn lookup(&mut self, name: &str, span: Span) -> Option<Ty> {
        for scope in self.scopes.iter().rev() {
            if let Some((t, _)) = scope.get(name) {
                return Some(*t);
            }
        }
        let mut details = vec![
            ("name", name.to_string()),
            ("namespace", "variable".to_string()),
        ];
        let visible: Vec<String> = self
            .scopes
            .iter()
            .flat_map(|scope| scope.keys().cloned())
            .collect();
        let refs: Vec<&str> = visible.iter().map(String::as_str).collect();
        if let Some(candidate) = nearest(&refs, name) {
            details.push(("did_you_mean", candidate.to_string()));
        }
        self.error_with_details(
            DiagnosticCode::SemaUnknownName,
            format!("переменная `{name}` не объявлена"),
            span,
            &details,
        );
        None
    }

    fn declare(&mut self, name: &str, ty: Ty, span: Span) {
        if name.starts_with("__inl_") || name.starts_with("__vec_") {
            self.error_with_details(
                DiagnosticCode::SemaInvalidDeclaration,
                format!(
                    "имя `{name}` зарезервировано: префиксы `__inl_` и `__vec_` используются компилятором"
                ),
                span,
                &[
                    ("reason", "reserved_variable_name".to_string()),
                    ("name", name.to_string()),
                ],
            );
            // Не даём имени порождать вторичные диагностики при использовании.
            if let Some(scope) = self.scopes.last_mut() {
                scope.insert(name.to_string(), (Ty::Never, span));
            }
            return;
        }
        // Дубликат проверяется только по видимым областям: привязка из уже
        // закрытой ветки (соседнего блока) не видна и конфликтом не является.
        let first = self
            .scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).map(|(_, sp)| *sp));
        if let Some(first) = first {
            self.error_with_details(
                DiagnosticCode::SemaDuplicateName,
                format!("переменная `{name}` уже объявлена в этой области видимости"),
                span,
                &[
                    ("name", name.to_string()),
                    ("namespace", "variable".to_string()),
                    ("first_line", first.line.to_string()),
                    ("first_column", first.col.to_string()),
                ],
            );
            // Первая привязка остаётся в таблице: последующие использования
            // типизируются по ней, каскада `E_SEMA_UNKNOWN_NAME` нет.
            return;
        }
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string(), (ty, span));
        }
    }

    fn expr_ty(&mut self, e: &Expr) -> Ty {
        self.expr_ty_hint(e, None)
    }

    /// Тип выражения с ожидаемым типом контекста `hint`.
    ///
    /// Подсказка нужна только переносимым операциям `vec.*` (E59-02): в языке
    /// нет вывода типов, поэтому `vec.load`/`vec.splat` берут результат из
    /// контекста (`let`/`set`/`ret`/аргумент вызова/аргумент операции), а
    /// `vec.add`/`vec.mul` — ещё и из векторного операнда. Для остальных
    /// операций подсказка не меняет ни типы, ни диагностику.
    fn expr_ty_hint(&mut self, e: &Expr, hint: Option<Ty>) -> Ty {
        match e {
            Expr::Int { .. } => Ty::I64,
            Expr::Float { .. } => Ty::F64,
            Expr::Float32 { .. } => Ty::F32,
            Expr::Str { .. } => Ty::Ptr,
            Expr::Ident { name, span } => self.lookup(name, *span).unwrap_or(Ty::Never),
            Expr::Call { op, args, span } => self.call_ty_hint(op, args, *span, hint),
        }
    }

    fn call_ty_hint(&mut self, op: &str, args: &[Expr], span: Span, hint: Option<Ty>) -> Ty {
        if op == "call" {
            return self.user_call_ty(args, span);
        }
        if op == "thread.spawn" {
            return self.spawn_ty(args, span);
        }
        if let Some(kind) = crate::vec::vec_op(op) {
            return self.vec_call_ty(op, kind, args, span, hint);
        }

        let Some(sig) = builtin_sig(op) else {
            let unsupported = hint_unsupported(op);
            let msg = match &unsupported {
                Some((_, hint)) => format!("операция `{op}` запрещена: {hint}"),
                None => format!("неизвестная операция `{op}`"),
            };
            let (code, details) = match unsupported {
                Some((feature, _)) => (
                    DiagnosticCode::SemaUnsupportedInstruction,
                    vec![
                        ("operation", op.to_string()),
                        ("feature", feature.to_string()),
                    ],
                ),
                None => {
                    let mut details = vec![("operation", op.to_string())];
                    if let Some(candidate) = nearest_operation(op) {
                        details.push(("did_you_mean", candidate));
                    }
                    (DiagnosticCode::SemaUnknownOperation, details)
                }
            };
            self.error_with_details(code, msg, span, &details);
            return Ty::Never;
        };

        if args.len() != sig.params.len() {
            self.error_with_details(
                DiagnosticCode::SemaArityMismatch,
                format!(
                    "операция `{op}` ожидает {} арг., получено {}",
                    sig.params.len(),
                    args.len()
                ),
                span,
                &[
                    ("operation", op.to_string()),
                    ("expected", sig.params.len().to_string()),
                    ("actual", args.len().to_string()),
                ],
            );
            return sig.ret;
        }

        for (i, (arg, want)) in args.iter().zip(sig.params.iter()).enumerate() {
            let got = self.expr_ty_hint(arg, Some(*want));
            if got == Ty::Never {
                continue; // ошибка уже зафиксирована
            }
            let ok = got == *want
                || (*want == Ty::U64 || *want == Ty::Ptr)
                    && matches!(arg, Expr::Int { value, .. } if *value >= 0);
            if !ok {
                self.errs.push(
                    sema_error(
                        DiagnosticCode::SemaTypeMismatch,
                        format!(
                            "аргумент {} операции `{op}`: ожидался тип `{want}`, получен `{got}`",
                            i + 1
                        ),
                        arg.span(),
                    )
                    .with_detail("operation", op)
                    .with_detail("argument", (i + 1).to_string())
                    .with_detail("expected", want.name())
                    .with_detail("actual", got.name()),
                );
            }
        }

        if op == "alloc_aligned" {
            self.check_alloc(args, span);
        }

        // Строковые операции принимают только литерал: длина известна на
        // этапе компиляции, а не из значения-указателя.
        if matches!(op, "str.ptr" | "str.len" | "print.str")
            && !matches!(args.first(), Some(Expr::Str { .. }))
        {
            self.error_with_details(
                DiagnosticCode::SemaInvalidArgument,
                format!("операция `{op}` требует строковый литерал в аргументе"),
                span,
                &[
                    ("operation", op.to_string()),
                    ("argument", "1".to_string()),
                    ("expected", "string_literal".to_string()),
                ],
            );
        }

        sig.ret
    }

    /// Проверка переносимой операции `vec.*` (E59-02).
    ///
    /// `T` (тип вектора) определяется по типу векторного операнда и/или по
    /// ожидаемому типу контекста; для `vec.load`/`vec.splat` с `f32` контекст
    /// обязателен (в языке нет вывода типов). Диагностика не каскадит:
    /// операнды с уже зафиксированной ошибкой (`!`) не порождают вторичных.
    fn vec_call_ty(
        &mut self,
        op: &str,
        kind: crate::vec::VecOp,
        args: &[Expr],
        span: Span,
        hint: Option<Ty>,
    ) -> Ty {
        use crate::vec::{self, VecOp};
        let want = vec::arity(kind);
        if args.len() != want {
            self.error_with_details(
                DiagnosticCode::SemaArityMismatch,
                format!(
                    "операция `{op}` ожидает {want} арг., получено {}",
                    args.len()
                ),
                span,
                &[
                    ("operation", op.to_string()),
                    ("expected", want.to_string()),
                    ("actual", args.len().to_string()),
                ],
            );
            return match kind {
                VecOp::Store => Ty::Void,
                _ => hint.filter(|t| vec::is_vec_ty(*t)).unwrap_or(Ty::Never),
            };
        }
        let hint_vec = hint.filter(|t| vec::is_vec_ty(*t));
        match kind {
            VecOp::Add | VecOp::Mul => {
                let t0 = self.expr_ty_hint(&args[0], hint_vec);
                let hint1 = hint_vec.or_else(|| vec::is_vec_ty(t0).then_some(t0));
                let t1 = self.expr_ty_hint(&args[1], hint1);
                let chosen = if vec::is_vec_ty(t0) {
                    Some(t0)
                } else if vec::is_vec_ty(t1) {
                    Some(t1)
                } else {
                    hint_vec
                };
                let Some(ty) = chosen else {
                    let actual = if t0 == Ty::Never { t1 } else { t0 };
                    if actual != Ty::Never {
                        self.error_with_details(
                            DiagnosticCode::SemaTypeMismatch,
                            format!(
                                "операция `{op}` применима только к векторным типам (vec4i, vec4f, vec8f, vec4d), получен `{actual}`"
                            ),
                            span,
                            &[
                                ("operation", op.to_string()),
                                ("expected", "vec4i|vec4f|vec8f|vec4d".to_string()),
                                ("actual", actual.name().to_string()),
                            ],
                        );
                    }
                    return Ty::Never;
                };
                self.vec_check_arg(op, 1, &args[0], t0, ty);
                self.vec_check_arg(op, 2, &args[1], t1, ty);
                ty
            }
            VecOp::Splat => {
                let ty = match hint_vec {
                    Some(ty) => ty,
                    None => {
                        let t = self.expr_ty(&args[0]);
                        if t == Ty::Never {
                            return Ty::Never;
                        }
                        if let Some(ty) = vec::vec_ty_for_scalar(t) {
                            ty
                        } else if t == Ty::F32 {
                            self.error_with_details(
                                DiagnosticCode::SemaTypeMismatch,
                                "операция `vec.splat` для `f32` требует контекста типа \
                                 (`vec4f` или `vec8f`): объявите через `let`/`set`/`ret`/аргумент"
                                    .to_string(),
                                span,
                                &[
                                    ("operation", "vec.splat".to_string()),
                                    ("argument", "1".to_string()),
                                    ("expected", "vec4f|vec8f".to_string()),
                                    ("actual", "f32".to_string()),
                                ],
                            );
                            return Ty::Never;
                        } else {
                            self.error_with_details(
                                DiagnosticCode::SemaTypeMismatch,
                                format!(
                                    "аргумент 1 операции `vec.splat`: ожидался скалярный элемент `i64`/`f32`/`f64`, получен `{t}`"
                                ),
                                args[0].span(),
                                &[
                                    ("operation", "vec.splat".to_string()),
                                    ("argument", "1".to_string()),
                                    ("expected", "i64|f32|f64".to_string()),
                                    ("actual", t.name().to_string()),
                                ],
                            );
                            return Ty::Never;
                        }
                    }
                };
                let elem = vec::elem_ty(ty).expect("векторный тип имеет элемент");
                let got = self.expr_ty_hint(&args[0], Some(elem));
                self.vec_check_arg(op, 1, &args[0], got, elem);
                ty
            }
            VecOp::Load => {
                let t0 = self.expr_ty_hint(&args[0], Some(Ty::Ptr));
                let t1 = self.expr_ty_hint(&args[1], Some(Ty::I64));
                self.vec_check_ptr_arg(op, 1, &args[0], t0);
                self.vec_check_arg(op, 2, &args[1], t1, Ty::I64);
                match hint_vec {
                    Some(ty) => ty,
                    None => {
                        self.error_with_details(
                            DiagnosticCode::SemaTypeMismatch,
                            "тип результата `vec.load` не определить без контекста \
                             (`vec4i`/`vec4f`/`vec8f`/`vec4d`): объявите через `let`/`set`/`ret`/аргумент"
                                .to_string(),
                            span,
                            &[
                                ("operation", "vec.load".to_string()),
                                ("expected", "vec4i|vec4f|vec8f|vec4d".to_string()),
                                ("actual", "unknown".to_string()),
                            ],
                        );
                        Ty::Never
                    }
                }
            }
            VecOp::Store => {
                let t0 = self.expr_ty_hint(&args[0], Some(Ty::Ptr));
                let t1 = self.expr_ty_hint(&args[1], Some(Ty::I64));
                let t2 = self.expr_ty_hint(&args[2], hint_vec);
                self.vec_check_ptr_arg(op, 1, &args[0], t0);
                self.vec_check_arg(op, 2, &args[1], t1, Ty::I64);
                if t2 != Ty::Never && !vec::is_vec_ty(t2) {
                    self.error_with_details(
                        DiagnosticCode::SemaTypeMismatch,
                        format!(
                            "аргумент 3 операции `{op}`: ожидался векторный тип \
                             (`vec4i`/`vec4f`/`vec8f`/`vec4d`), получен `{t2}`"
                        ),
                        args[2].span(),
                        &[
                            ("operation", op.to_string()),
                            ("argument", "3".to_string()),
                            ("expected", "vec4i|vec4f|vec8f|vec4d".to_string()),
                            ("actual", t2.name().to_string()),
                        ],
                    );
                }
                Ty::Void
            }
        }
    }

    fn vec_check_arg(&mut self, op: &str, index: usize, arg: &Expr, got: Ty, want: Ty) {
        if got == Ty::Never || got == want {
            return;
        }
        self.errs.push(
            sema_error(
                DiagnosticCode::SemaTypeMismatch,
                format!("аргумент {index} операции `{op}`: ожидался тип `{want}`, получен `{got}`"),
                arg.span(),
            )
            .with_detail("operation", op)
            .with_detail("argument", index.to_string())
            .with_detail("expected", want.name())
            .with_detail("actual", got.name()),
        );
    }

    /// `ptr`-аргумент `vec.load`/`vec.store`: как у `load.*`/`ptr.add`,
    /// неотрицательный целый литерал допустим в позиции `ptr`.
    fn vec_check_ptr_arg(&mut self, op: &str, index: usize, arg: &Expr, got: Ty) {
        if got == Ty::Never || got == Ty::Ptr {
            return;
        }
        if matches!(arg, Expr::Int { value, .. } if *value >= 0) {
            return;
        }
        self.errs.push(
            sema_error(
                DiagnosticCode::SemaTypeMismatch,
                format!("аргумент {index} операции `{op}`: ожидался тип `ptr`, получен `{got}`"),
                arg.span(),
            )
            .with_detail("operation", op)
            .with_detail("argument", index.to_string())
            .with_detail("expected", "ptr")
            .with_detail("actual", got.name()),
        );
    }

    fn check_alloc(&mut self, args: &[Expr], span: Span) {
        for (i, arg) in args.iter().enumerate() {
            match arg {
                Expr::Int { value, .. } if *value > 0 => {}
                Expr::Int { value, span } => {
                    self.error_with_details(
                        DiagnosticCode::SemaInvalidArgument,
                        format!(
                            "аргумент {} `alloc_aligned` должен быть > 0, получено {value}",
                            i + 1
                        ),
                        *span,
                        &[
                            ("operation", "alloc_aligned".to_string()),
                            ("argument", (i + 1).to_string()),
                            ("value", value.to_string()),
                            ("expected", "> 0".to_string()),
                        ],
                    );
                }
                other => self.error_with_details(
                    DiagnosticCode::SemaInvalidArgument,
                    "`alloc_aligned` принимает только целые константы",
                    other.span(),
                    &[
                        ("operation", "alloc_aligned".to_string()),
                        ("argument", (i + 1).to_string()),
                        ("expected", "integer_literal".to_string()),
                    ],
                ),
            }
        }
        if let (Expr::Int { value: size, .. }, Expr::Int { value: align, .. }) =
            (&args[0], &args[1])
        {
            if align & (align - 1) != 0 {
                self.error_with_details(
                    DiagnosticCode::SemaInvalidArgument,
                    format!("выравнивание {align} должно быть степенью двойки"),
                    span,
                    &[
                        ("operation", "alloc_aligned".to_string()),
                        ("argument", "2".to_string()),
                        ("value", align.to_string()),
                        ("expected", "power_of_two".to_string()),
                    ],
                );
            }
            if size < align {
                self.error_with_details(
                    DiagnosticCode::SemaInvalidArgument,
                    format!("размер буфера {size} меньше выравнивания {align}"),
                    span,
                    &[
                        ("operation", "alloc_aligned".to_string()),
                        ("argument", "1".to_string()),
                        ("value", size.to_string()),
                        ("expected", ">= alignment".to_string()),
                    ],
                );
            }
        }
    }

    fn user_call_ty(&mut self, args: &[Expr], span: Span) -> Ty {
        let Some(first) = args.first() else {
            self.error_with_details(
                DiagnosticCode::SemaInvalidDeclaration,
                "`call` требует имя функции первым аргументом",
                span,
                &[("reason", "call_without_name".to_string())],
            );
            return Ty::Never;
        };
        let Expr::Ident { name, span: nspan } = first else {
            self.error_with_details(
                DiagnosticCode::SemaInvalidDeclaration,
                "первый аргумент `call` должен быть именем функции",
                first.span(),
                &[("reason", "call_without_name".to_string())],
            );
            return Ty::Never;
        };
        let Some(callee) = self.fns.get(name.as_str()) else {
            let mut details = vec![
                ("name", name.to_string()),
                ("namespace", "function".to_string()),
            ];
            let names: Vec<&str> = self.fns.keys().copied().collect();
            if let Some(candidate) = nearest(&names, name) {
                details.push(("did_you_mean", candidate.to_string()));
            }
            self.error_with_details(
                DiagnosticCode::SemaUnknownName,
                format!("функция `{name}` не найдена"),
                *nspan,
                &details,
            );
            return Ty::Never;
        };
        let params: Vec<(String, Ty)> = callee
            .params
            .iter()
            .map(|p| (p.name.clone(), p.ty))
            .collect();
        let ret = callee.ret;
        let cname = callee.name.clone();

        let given = &args[1..];
        if given.len() != params.len() {
            self.error_with_details(
                DiagnosticCode::SemaArityMismatch,
                format!(
                    "функция `{cname}` ожидает {} арг., передано {}",
                    params.len(),
                    given.len()
                ),
                span,
                &[
                    ("function", cname.clone()),
                    ("expected", params.len().to_string()),
                    ("actual", given.len().to_string()),
                ],
            );
            return ret;
        }
        for (i, (arg, (pname, want))) in given.iter().zip(params.iter()).enumerate() {
            let got = self.expr_ty_hint(arg, Some(*want));
            if got == Ty::Never {
                continue;
            }
            let ok = got == *want
                || (*want == Ty::U64 || *want == Ty::Ptr)
                    && matches!(arg, Expr::Int { value, .. } if *value >= 0);
            if !ok {
                self.error_with_details(
                    DiagnosticCode::SemaTypeMismatch,
                    format!("аргумент {} функции `{cname}` (параметр `{pname}`): ожидался `{want}`, получен `{got}`", i + 1),
                    arg.span(),
                    &[
                        ("function", cname.clone()),
                        ("parameter", pname.clone()),
                        ("argument", (i + 1).to_string()),
                        ("expected", want.name().to_string()),
                        ("actual", got.name().to_string()),
                    ],
                );
            }
        }
        ret
    }

    /// `(thread.spawn fn stack_top arg)`: воркер обязан иметь вид
    /// `(fn имя ((arg ptr)) void ...)`.
    fn spawn_ty(&mut self, args: &[Expr], span: Span) -> Ty {
        let Some(first) = args.first() else {
            self.error_with_details(
                DiagnosticCode::SemaInvalidDeclaration,
                "`thread.spawn` требует имя функции-воркера",
                span,
                &[("reason", "spawn_without_name".to_string())],
            );
            return Ty::Never;
        };
        let Expr::Ident { name, span: nspan } = first else {
            self.error_with_details(
                DiagnosticCode::SemaInvalidDeclaration,
                "первый аргумент `thread.spawn` должен быть именем функции",
                first.span(),
                &[("reason", "spawn_without_name".to_string())],
            );
            return Ty::Never;
        };
        let Some(callee) = self.fns.get(name.as_str()) else {
            let mut details = vec![
                ("name", name.to_string()),
                ("namespace", "function".to_string()),
            ];
            let names: Vec<&str> = self.fns.keys().copied().collect();
            if let Some(candidate) = nearest(&names, name) {
                details.push(("did_you_mean", candidate.to_string()));
            }
            self.error_with_details(
                DiagnosticCode::SemaUnknownName,
                format!("функция `{name}` не найдена"),
                *nspan,
                &details,
            );
            return Ty::Never;
        };
        if callee.params.len() != 1 || callee.params[0].ty != Ty::Ptr || callee.ret != Ty::Void {
            self.error_with_details(
                DiagnosticCode::SemaInvalidDeclaration,
                format!("воркер `{name}` должен иметь вид `(fn {name} ((arg ptr)) void ...)`"),
                *nspan,
                &[
                    ("reason", "spawn_bad_worker".to_string()),
                    ("function", name.to_string()),
                ],
            );
        }
        if callee.inline {
            // Тело inline-функции встраивается в места вызова, а сама функция
            // удаляется из программы (inline::run), поэтому символа `name` в
            // объектном файле нет. `thread.spawn` берёт адрес воркера
            // (`lea rax, [rel name]`), и nasm падал бы с «symbol not defined» —
            // диагностика должна быть на этапе анализа, а не ассемблера.
            self.error_with_details(
                DiagnosticCode::SemaInvalidInline,
                format!(
                    "воркер `{name}` не может быть `inline fn`: тело такой функции \
                     встраивается в место вызова, и адреса `{name}` в бинарнике нет"
                ),
                *nspan,
                &[
                    ("function", name.to_string()),
                    ("reason", "worker_inline".to_string()),
                ],
            );
        }
        if args.len() != 3 {
            self.error_with_details(
                DiagnosticCode::SemaArityMismatch,
                format!(
                    "`thread.spawn` ожидает 3 аргумента (fn stack_top arg), получено {}",
                    args.len().saturating_sub(1)
                ),
                span,
                &[
                    ("operation", "thread.spawn".to_string()),
                    ("expected", "3".to_string()),
                    ("actual", args.len().saturating_sub(1).to_string()),
                ],
            );
            return Ty::I64;
        }
        for i in [1usize, 2usize] {
            let got = self.expr_ty_hint(&args[i], Some(Ty::Ptr));
            if got != Ty::Never && got != Ty::Ptr {
                let literal_ok = matches!(&args[i], Expr::Int { value, .. } if *value >= 0);
                if !literal_ok {
                    self.error_with_details(
                        DiagnosticCode::SemaTypeMismatch,
                        format!(
                            "аргумент {} `thread.spawn`: ожидался `ptr`, получен `{got}`",
                            i + 1
                        ),
                        args[i].span(),
                        &[
                            ("operation", "thread.spawn".to_string()),
                            ("argument", (i + 1).to_string()),
                            ("expected", "ptr".to_string()),
                            ("actual", got.name().to_string()),
                        ],
                    );
                }
            }
        }
        Ty::I64
    }

    /// Проверяет блок операторов в новой области видимости.
    /// Возвращает true, если выполнение после блока не продолжается.
    fn check_block(&mut self, body: &[Stmt]) -> bool {
        self.scopes.push(BTreeMap::new());
        let mut diverged_at: Option<Span> = None;

        for s in body {
            if let Some(prev) = diverged_at {
                self.error_with_details(
                    DiagnosticCode::SemaInvalidControlFlow,
                    format!("недостижимый код: после позиции {prev} выполнение уже завершено"),
                    s.span(),
                    &[
                        ("reason", "unreachable_code".to_string()),
                        ("after_line", prev.line.to_string()),
                        ("after_column", prev.col.to_string()),
                    ],
                );
            } else if self.check_stmt(s) {
                diverged_at = Some(s.span());
            }
        }

        self.scopes.pop();
        diverged_at.is_some()
    }

    /// Возвращает true, если после этого оператора управление не продолжается.
    fn check_stmt(&mut self, s: &Stmt) -> bool {
        match s {
            Stmt::Let {
                name,
                ty,
                value,
                span,
            } => {
                if matches!(ty, Ty::Void | Ty::Never) {
                    self.error_with_details(
                        DiagnosticCode::SemaInvalidDeclaration,
                        format!("нельзя объявить переменную типа `{ty}`"),
                        *span,
                        &[
                            ("reason", "void_variable".to_string()),
                            ("name", name.clone()),
                        ],
                    );
                    // Проверяем инициализатор на независимые ошибки, но не
                    // сравниваем типы и объявляем имя с типом `!`, чтобы
                    // не порождать вторичные диагностики при использовании.
                    let _ = self.expr_ty(value);
                    self.declare(name, Ty::Never, *span);
                    return false;
                }
                let vty = self.expr_ty_hint(value, Some(*ty));
                if vty != Ty::Never && vty != *ty {
                    let literal_ok = (*ty == Ty::U64 || *ty == Ty::Ptr)
                        && matches!(value, Expr::Int { value, .. } if *value >= 0);
                    if !literal_ok {
                        self.error_with_details(
                            DiagnosticCode::SemaTypeMismatch,
                            format!("`let {name}: {ty}`: инициализатор имеет тип `{vty}`"),
                            value.span(),
                            &[
                                ("context", "let".to_string()),
                                ("name", name.clone()),
                                ("expected", ty.name().to_string()),
                                ("actual", vty.name().to_string()),
                            ],
                        );
                    }
                }
                self.declare(name, *ty, *span);
                false
            }
            Stmt::Set { name, value, span } => {
                let target = self.lookup(name, *span);
                let vty = self.expr_ty_hint(value, target);
                if let Some(t) = target {
                    if vty != Ty::Never && vty != t {
                        let literal_ok = (t == Ty::U64 || t == Ty::Ptr)
                            && matches!(value, Expr::Int { value, .. } if *value >= 0);
                        if !literal_ok {
                            self.error_with_details(
                                DiagnosticCode::SemaTypeMismatch,
                                format!("`set {name}`: ожидался тип `{t}`, получен `{vty}`"),
                                value.span(),
                                &[
                                    ("context", "set".to_string()),
                                    ("name", name.clone()),
                                    ("expected", t.name().to_string()),
                                    ("actual", vty.name().to_string()),
                                ],
                            );
                        }
                    }
                }
                false
            }
            Stmt::Ret { value, span } => {
                match (self.ret, value) {
                    (Ty::Void, None) => {}
                    (Ty::Void, Some(v)) => {
                        let vt = self.expr_ty(v);
                        if vt != Ty::Never {
                            self.error_with_details(
                                DiagnosticCode::SemaTypeMismatch,
                                format!(
                                    "функция `{}` объявлена как void, но возвращает `{vt}`",
                                    self.fname
                                ),
                                *span,
                                &[
                                    ("context", "ret".to_string()),
                                    ("function", self.fname.to_string()),
                                    ("expected", "void".to_string()),
                                    ("actual", vt.name().to_string()),
                                ],
                            );
                        }
                    }
                    (ret, None) => {
                        self.error_with_details(
                            DiagnosticCode::SemaTypeMismatch,
                            format!(
                                "функция `{}` должна вернуть значение типа `{ret}`",
                                self.fname
                            ),
                            *span,
                            &[
                                ("context", "ret".to_string()),
                                ("function", self.fname.to_string()),
                                ("expected", ret.name().to_string()),
                                ("actual", "void".to_string()),
                            ],
                        );
                    }
                    (ret, Some(v)) => {
                        let vt = self.expr_ty_hint(v, Some(ret));
                        if vt != Ty::Never && vt != ret {
                            let literal_ok = (ret == Ty::U64 || ret == Ty::Ptr)
                                && matches!(v, Expr::Int { value, .. } if *value >= 0);
                            if !literal_ok {
                                self.error_with_details(
                                    DiagnosticCode::SemaTypeMismatch,
                                    format!("`ret`: ожидался тип `{ret}`, получен `{vt}`"),
                                    v.span(),
                                    &[
                                        ("context", "ret".to_string()),
                                        ("function", self.fname.to_string()),
                                        ("expected", ret.name().to_string()),
                                        ("actual", vt.name().to_string()),
                                    ],
                                );
                            }
                        }
                    }
                }
                true
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                span,
            } => {
                self.check_cond(cond, "if");
                let then_div = self.check_block(then_body);
                let else_div = match else_body {
                    Some(b) => self.check_block(b),
                    None => false,
                };
                if then_body.is_empty() && else_body.is_none() {
                    self.error_with_details(
                        DiagnosticCode::SemaInvalidDeclaration,
                        "пустая форма `if`: нет ни одной ветви",
                        *span,
                        &[("reason", "empty_if".to_string())],
                    );
                }
                then_div && else_div && else_body.is_some()
            }
            Stmt::While { cond, body, span } => {
                self.check_cond(cond, "while");
                if expr_has_inline_call(cond, self.fns) {
                    let callee = first_inline_callee(cond, self.fns)
                        .unwrap_or_else(|| self.fname.to_string());
                    self.error_with_details(
                        DiagnosticCode::SemaInvalidInline,
                        "вызов `inline fn` в условии `while` не поддерживается: вынесите его в тело цикла",
                        cond.span(),
                        &[
                            ("function", callee),
                            ("reason", "while_condition".to_string()),
                        ],
                    );
                }
                if body.is_empty() {
                    self.error_with_details(
                        DiagnosticCode::SemaInvalidDeclaration,
                        "пустое тело `while`",
                        *span,
                        &[("reason", "empty_while".to_string())],
                    );
                }
                self.check_block(body);
                // `while` с заведомо ненулевым условием не завершается штатно.
                matches!(cond, Expr::Int { value, .. } if *value != 0)
            }
            Stmt::Expr(e) => {
                let ty = self.expr_ty(e);
                // `Ty::Never` — признак настоящего завершения потока только
                // для расходящихся форм; ошибки типизации (неизвестная
                // операция/имя) тоже возвращают `Never`, но не должны
                // порождать ложную «недостижимый код» (этап 49).
                ty == Ty::Never && expr_diverges(e)
            }
        }
    }

    fn check_cond(&mut self, cond: &Expr, form: &str) {
        let t = self.expr_ty_hint(cond, Some(Ty::I64));
        if t != Ty::Never && t != Ty::I64 {
            self.error_with_details(
                DiagnosticCode::SemaTypeMismatch,
                format!("условие `{form}` должно иметь тип `i64`, получен `{t}`"),
                cond.span(),
                &[
                    (
                        "context",
                        if form == "if" {
                            "if_condition".to_string()
                        } else {
                            "while_condition".to_string()
                        },
                    ),
                    ("expected", "i64".to_string()),
                    ("actual", t.name().to_string()),
                ],
            );
        }
    }
}

/// Класс параметра по System V AMD64: целочисленный (регистры общего
/// назначения) или векторный/плавающий (xmm/ymm). Пулы независимы.
fn abi_is_int(ty: Ty) -> bool {
    matches!(ty, Ty::I64 | Ty::U64 | Ty::Ptr)
}

fn check_fn(f: &FnDef, table: &BTreeMap<&str, &FnDef>, all_errs: &mut Vec<SemaError>) {
    let mut ctx = FnCtx {
        fname: &f.name,
        ret: f.ret,
        fns: table,
        scopes: vec![BTreeMap::new()],
        errs: Vec::new(),
    };

    for p in &f.params {
        if matches!(p.ty, Ty::Void | Ty::Never) {
            ctx.error_with_details(
                DiagnosticCode::SemaInvalidDeclaration,
                format!("параметр `{}` не может иметь тип `{}`", p.name, p.ty),
                p.span,
                &[
                    ("reason", "param_void_type".to_string()),
                    ("name", p.name.clone()),
                ],
            );
            ctx.declare(&p.name, Ty::Never, p.span);
        } else {
            ctx.declare(&p.name, p.ty, p.span);
        }
    }

    // System V AMD64: 6 целочисленных регистров и 8 XMM. Кодоген раздаёт
    // аргументы именно по этим пулам, а пролог молча пропускает параметры
    // сверх лимита (слот остаётся неинициализированным), поэтому проверка
    // обязана стоять здесь — на объявлении функции, а не только на вызове.
    let ints = f.params.iter().filter(|p| abi_is_int(p.ty)).count();
    let vecs = f.params.len() - ints;
    if ints > MAX_INT_PARAMS {
        ctx.error_with_details(
            DiagnosticCode::SemaInvalidDeclaration,
            format!(
                "у функции `{}` {ints} целочисленных параметров, а System V AMD64 передаёт \
                 только 6 (rdi, rsi, rdx, rcx, r8, r9): передавай базовый указатель и считай \
                 остальные адреса через `ptr.add`",
                f.name
            ),
            f.span,
            &[
                ("reason", "too_many_params".to_string()),
                ("function", f.name.clone()),
                ("limit", MAX_INT_PARAMS.to_string()),
                ("actual", ints.to_string()),
            ],
        );
    }
    if vecs > MAX_VEC_PARAMS {
        ctx.error_with_details(
            DiagnosticCode::SemaInvalidDeclaration,
            format!(
                "у функции `{}` {vecs} векторных/плавающих параметров, а System V AMD64 \
                 передаёт только 8 (xmm0–xmm7)",
                f.name
            ),
            f.span,
            &[
                ("reason", "too_many_params".to_string()),
                ("function", f.name.clone()),
                ("limit", MAX_VEC_PARAMS.to_string()),
                ("actual", vecs.to_string()),
            ],
        );
    }

    if f.body.is_empty() {
        ctx.error_with_details(
            DiagnosticCode::SemaInvalidDeclaration,
            format!("функция `{}` имеет пустое тело", f.name),
            f.span,
            &[
                ("reason", "empty_function_body".to_string()),
                ("function", f.name.clone()),
            ],
        );
    }

    let diverts = ctx.check_block(&f.body);

    // Функция с не-void типом обязана закончиться `ret` или расходящимся
    // вызовом (sys.exit / бесконечный цикл).
    if f.ret != Ty::Void && !diverts {
        ctx.error_with_details(
            DiagnosticCode::SemaInvalidDeclaration,
            format!(
                "функция `{}` возвращает `{}`, но не заканчивается на `ret`",
                f.name, f.ret
            ),
            f.span,
            &[
                ("reason", "missing_return".to_string()),
                ("function", f.name.clone()),
                ("expected", f.ret.name().to_string()),
            ],
        );
    }

    all_errs.extend(ctx.errs);
}

// ---------- проверки `inline fn` ----------

/// Расходящаяся форма (завершает поток): только `sys.exit` (`Ty::Never`).
/// Ошибки типизации тоже возвращают `Ty::Never`, но поток не завершают.
fn expr_diverges(e: &Expr) -> bool {
    matches!(e, Expr::Call { op, .. } if op == "sys.exit")
}

/// Имя первой inline-функции, вызываемой в выражении (для диагностик).
fn first_inline_callee(e: &Expr, table: &BTreeMap<&str, &FnDef>) -> Option<String> {
    match e {
        Expr::Call { op, args, .. } => {
            if op == "call" {
                if let Some(Expr::Ident { name, .. }) = args.first() {
                    if table.get(name.as_str()).is_some_and(|f| f.inline) {
                        return Some(name.clone());
                    }
                }
            }
            args.iter().find_map(|a| first_inline_callee(a, table))
        }
        _ => None,
    }
}

/// Есть ли в выражении вызов inline-функции (на любой глубине).
fn expr_has_inline_call(e: &Expr, table: &BTreeMap<&str, &FnDef>) -> bool {
    match e {
        Expr::Call { op, args, .. } => {
            if op == "call" {
                if let Some(Expr::Ident { name, .. }) = args.first() {
                    if table.get(name.as_str()).is_some_and(|f| f.inline) {
                        return true;
                    }
                }
            }
            args.iter().any(|a| expr_has_inline_call(a, table))
        }
        _ => false,
    }
}

fn collect_callees_expr(e: &Expr, out: &mut Vec<String>) {
    if let Expr::Call { op, args, .. } = e {
        if op == "call" {
            if let Some(Expr::Ident { name, .. }) = args.first() {
                out.push(name.clone());
            }
        }
        for a in args {
            collect_callees_expr(a, out);
        }
    }
}

fn collect_callees_stmts(body: &[Stmt], out: &mut Vec<String>) {
    for s in body {
        match s {
            Stmt::Let { value, .. } | Stmt::Set { value, .. } => collect_callees_expr(value, out),
            Stmt::Ret { value, .. } => {
                if let Some(v) = value {
                    collect_callees_expr(v, out);
                }
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => {
                collect_callees_expr(cond, out);
                collect_callees_stmts(then_body, out);
                if let Some(e) = else_body {
                    collect_callees_stmts(e, out);
                }
            }
            Stmt::While { cond, body, .. } => {
                collect_callees_expr(cond, out);
                collect_callees_stmts(body, out);
            }
            Stmt::Expr(e) => collect_callees_expr(e, out),
        }
    }
}

fn collect_rets(body: &[Stmt], out: &mut Vec<Span>) {
    for s in body {
        match s {
            Stmt::Ret { span, .. } => out.push(*span),
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_rets(then_body, out);
                if let Some(e) = else_body {
                    collect_rets(e, out);
                }
            }
            Stmt::While { body, .. } => collect_rets(body, out),
            _ => {}
        }
    }
}

/// Достижима ли `start` из `node` по графу вызовов (DFS).
fn reaches(
    start: &str,
    node: &str,
    table: &BTreeMap<&str, &FnDef>,
    seen: &mut BTreeSet<String>,
) -> bool {
    let Some(f) = table.get(node) else {
        return false;
    };
    let mut callees = Vec::new();
    collect_callees_stmts(&f.body, &mut callees);
    for c in callees {
        if c == start {
            return true;
        }
        if table.contains_key(c.as_str())
            && seen.insert(c.clone())
            && reaches(start, &c, table, seen)
        {
            return true;
        }
    }
    false
}

/// Есть ли в теле вызов `alloc_aligned`.
fn fn_uses_alloc(body: &[Stmt]) -> bool {
    fn expr(e: &Expr) -> bool {
        match e {
            Expr::Call { op, args, .. } => op == "alloc_aligned" || args.iter().any(expr),
            _ => false,
        }
    }
    body.iter().any(|s| match s {
        Stmt::Let { value, .. } | Stmt::Set { value, .. } => expr(value),
        Stmt::Ret { value, .. } => value.as_ref().is_some_and(expr),
        Stmt::If {
            cond,
            then_body,
            else_body,
            ..
        } => {
            expr(cond)
                || fn_uses_alloc(then_body)
                || else_body.as_deref().is_some_and(fn_uses_alloc)
        }
        Stmt::While { cond, body, .. } => expr(cond) || fn_uses_alloc(body),
        Stmt::Expr(e) => expr(e),
    })
}

fn check_inline_rules(fns: &[FnDef], table: &BTreeMap<&str, &FnDef>, errs: &mut Vec<SemaError>) {
    for f in fns.iter().filter(|f| f.inline) {
        let mut rets = Vec::new();
        collect_rets(&f.body, &mut rets);
        let last_is_ret = matches!(f.body.last(), Some(Stmt::Ret { .. }));
        if rets.len() > 1 || (!rets.is_empty() && !last_is_ret) {
            errs.push(
                sema_error(
                    DiagnosticCode::SemaInvalidInline,
                    format!(
                        "`inline fn {}`: поддерживается только один `ret` — последним оператором тела (ранние возвраты из `if`/`while` пока не инлайнятся)",
                        f.name
                    ),
                    rets[0],
                )
                .with_detail("function", f.name.as_str())
                .with_detail("reason", "multiple_returns"),
            );
        }
    }

    // `inline fn` не может содержать `alloc_aligned`: статический буфер
    // привязан к месту вызова, а встраивание размножает места вызова —
    // два вызова начали бы пользоваться разными буферами.
    for f in fns.iter().filter(|f| f.inline) {
        if fn_uses_alloc(&f.body) {
            errs.push(
                sema_error(
                    DiagnosticCode::SemaInvalidInline,
                    format!(
                        "`inline fn {}` содержит `alloc_aligned`: статический буфер должен быть один на функцию, встраивание размножило бы его; объявите функцию обычной `fn`",
                        f.name
                    ),
                    f.span,
                )
                .with_detail("function", f.name.as_str())
                .with_detail("reason", "uses_alloc_aligned"),
            );
        }
    }

    // Рекурсия через inline-функцию (в том числе косвенная, через обычные
    // функции) делает встраивание бесконечным.
    for f in fns.iter().filter(|f| f.inline) {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        seen.insert(f.name.clone());
        if reaches(&f.name, &f.name, table, &mut seen) {
            errs.push(
                sema_error(
                    DiagnosticCode::SemaInvalidInline,
                    format!(
                        "`inline fn {}` рекурсивна: встраивание такой функции невозможно",
                        f.name
                    ),
                    f.span,
                )
                .with_detail("function", f.name.as_str())
                .with_detail("reason", "recursive"),
            );
        }
    }
}
