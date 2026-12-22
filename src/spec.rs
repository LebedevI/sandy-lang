use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::ast::Ty;
use crate::diagnostic::{DiagnosticCode, escape_json, recommendation_for};
use crate::sema::BUILTIN_OPS;
use crate::vectorize::{OptimizationCategory, OptimizationReason};

const TYPES: &[Ty] = &[
    Ty::Void,
    Ty::I64,
    Ty::U64,
    Ty::F32,
    Ty::F64,
    Ty::Ptr,
    Ty::Vec4i,
    Ty::Vec4f,
    Ty::Vec8f,
    Ty::Vec4d,
    Ty::Never,
];

fn type_class(ty: Ty) -> &'static str {
    match ty {
        Ty::Void => "void",
        Ty::Never => "never",
        Ty::I64 | Ty::U64 | Ty::F32 | Ty::F64 => "scalar",
        Ty::Ptr => "pointer",
        Ty::Vec4i | Ty::Vec4f | Ty::Vec8f | Ty::Vec4d => "vector",
    }
}

pub fn dump() -> String {
    let mut out = String::new();
    out.push_str("{\"spec_version\":2,\"report_schema_version\":2,\"language\":\"SandyLang\",\"compiler_version\":\"");
    out.push_str(env!("CARGO_PKG_VERSION"));
    out.push_str("\",\"target\":{\"os\":\"linux\",\"arch\":\"x86_64\",\"microarchitecture\":\"sandybridge\",\"features\":[\"x86-64-v2\",\"AVX\",\"SSE4.2\",\"AES-NI\",\"PCLMULQDQ\",\"POPCNT\"],\"forbidden\":[\"AVX2\",\"FMA\",\"BMI1\",\"BMI2\",\"AVX-512\",\"VAES\"]},\"types\":[");
    for (index, ty) in TYPES.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        write!(
            out,
            "{{\"name\":\"{}\",\"class\":\"{}\",\"size\":{},\"internal\":{}}}",
            ty.name(),
            type_class(*ty),
            ty.size_bytes(),
            matches!(ty, Ty::Void | Ty::Never)
        )
        .expect("запись в String");
    }
    out.push_str("],\"operations\":[");
    for (index, builtin) in BUILTIN_OPS.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        write!(out, "{{\"name\":\"{}\",\"params\":[", builtin.name).expect("запись в String");
        for (param_index, param) in builtin.sig.params.iter().enumerate() {
            if param_index != 0 {
                out.push(',');
            }
            write!(out, "\"{}\"", param.name()).expect("запись в String");
        }
        write!(out, "],\"result\":\"{}\"}}", builtin.sig.ret.name()).expect("запись в String");
    }
    out.push_str("],\"diagnostic_codes\":[");
    for (index, code) in DiagnosticCode::ALL.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        write!(out, "\"{}\"", code.as_str()).expect("запись в String");
    }
    out.push_str("],\"diagnostic_catalog\":[");
    let empty = BTreeMap::new();
    for (index, code) in DiagnosticCode::ALL.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        write!(
            out,
            "{{\"code\":\"{}\",\"kind\":\"{}\",\"severity\":\"{}\",\"stage\":\"{}\",\"recommendation\":\"{}\"}}",
            code.as_str(),
            code.kind().as_str(),
            code.severity().as_str(),
            code.stage().as_str(),
            escape_json(&recommendation_for(*code, &empty))
        )
        .expect("запись в String");
    }
    out.push_str("],\"optimization_categories\":[");
    for (index, category) in OptimizationCategory::ALL.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        write!(out, "\"{}\"", category.as_str()).expect("запись в String");
    }
    out.push_str("],\"optimization_reasons\":[");
    for (index, reason) in OptimizationReason::ALL.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        write!(out, "\"{}\"", escape_json(reason.as_str())).expect("запись в String");
    }
    out.push_str("],\"optimization_catalog\":[");
    for (index, reason) in OptimizationReason::ALL.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        write!(
            out,
            "{{\"reason\":\"{}\",\"category\":\"{}\"}}",
            escape_json(reason.as_str()),
            reason.category().as_str()
        )
        .expect("запись в String");
    }
    out.push_str("]}");
    out
}
