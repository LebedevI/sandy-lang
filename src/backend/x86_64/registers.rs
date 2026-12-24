//! Классификация векторных операций x86-64 (этап 56).
//!
//! Регистровые пулы (`INT_POOL`, `INT_POOL32`, `INT_POOL16`, `INT_POOL8`,
//! `VEC_POOL`) живут в профиле цели `src/target/sandybridge.rs` и
//! реэкспортируются `crate::target`.

use crate::ast::Ty;

/// Мнемоника элемент-в-элемент векторной операции (VEX: dst = src1 op src2).
/// `Ty::Vec4i` — целочисленные (paddd/pand), иначе ps/pd.
pub(super) fn vec_mnemonic(op: &str, ty: Ty) -> Option<&'static str> {
    let name = op.split('.').nth(1).unwrap_or("");
    if ty == Ty::Vec4i {
        Some(match name {
            "add_epi32" => "vpaddd",
            "sub_epi32" => "vpsubd",
            "mul_epi32" => "vpmulld",
            "xor_si128" => "vpxor",
            _ => return None,
        })
    } else {
        Some(match name {
            "add_ps" => "vaddps",
            "sub_ps" => "vsubps",
            "mul_ps" => "vmulps",
            "div_ps" => "vdivps",
            "max_ps" => "vmaxps",
            "min_ps" => "vminps",
            "and_ps" => "vandps",
            "or_ps" => "vorps",
            "xor_ps" => "vxorps",
            "cmp_lt_ps" | "cmp_gt_ps" | "cmp_le_ps" | "cmp_ge_ps" | "cmp_eq_ps" | "cmp_ne_ps" => {
                "vcmpps"
            }
            "hadd_ps" => "vhaddps",
            "add_pd" => "vaddpd",
            "sub_pd" => "vsubpd",
            "mul_pd" => "vmulpd",
            "div_pd" => "vdivpd",
            "max_pd" => "vmaxpd",
            "min_pd" => "vminpd",
            "and_pd" => "vandpd",
            "or_pd" => "vorpd",
            "xor_pd" => "vxorpd",
            "cmp_lt_pd" | "cmp_gt_pd" | "cmp_le_pd" | "cmp_ge_pd" | "cmp_eq_pd" | "cmp_ne_pd" => {
                "vcmppd"
            }
            "hadd_pd" => "vhaddpd",
            _ => return None,
        })
    }
}

/// Операции, которые `vec_bin` умеет считать на месте (dst = первый операнд).
pub(super) fn is_vec_bin_op(op: &str) -> bool {
    vec_mnemonic(op, Ty::Vec4i).is_some() || vec_mnemonic(op, Ty::Vec8f).is_some()
}

/// Коммутативные операции: `(set v (op w v))` эквивалентно `(op v w)`,
/// поэтому переменную можно оставить приёмником. `hadd` сюда НЕ входит:
/// `vhaddps` складывает соседние пары внутри каждого операнда, порядок важен.
pub(super) fn vec_commutative(op: &str) -> bool {
    matches!(
        op.split('.').nth(1).unwrap_or(""),
        "add_ps"
            | "mul_ps"
            | "min_ps"
            | "max_ps"
            | "and_ps"
            | "or_ps"
            | "xor_ps"
            | "add_pd"
            | "mul_pd"
            | "max_pd"
            | "min_pd"
            | "and_pd"
            | "or_pd"
            | "xor_pd"
            | "add_epi32"
            | "mul_epi32"
            | "xor_si128"
    )
}
