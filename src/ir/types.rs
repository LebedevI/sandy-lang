//! Типы данных IR: те же типы, что в языке (`ast::Ty`), и предикаты классов.
//!
//! IR не вводит новых типов значений: типизированные операции IR оперируют
//! `Ty` языка, чтобы переход `AST → IR → backend` не менял семантику типов
//! и неявных приведений (их в языке нет). Здесь только классификация типов и
//! проверка поддержки типа целью сборки.

pub use crate::ast::Ty;
use crate::target::TargetDescription;

/// Целочисленный класс ABI (регистры общего назначения): `i64`/`u64`/`ptr`.
pub fn is_gpr(ty: Ty) -> bool {
    matches!(ty, Ty::I64 | Ty::U64 | Ty::Ptr)
}

/// Плавающий скаляр.
pub fn is_float(ty: Ty) -> bool {
    matches!(ty, Ty::F32 | Ty::F64)
}

/// Векторный тип (`vec4i`/`vec4f`/`vec8f`/`vec4d`).
pub fn is_vector(ty: Ty) -> bool {
    matches!(ty, Ty::Vec4i | Ty::Vec4f | Ty::Vec8f | Ty::Vec4d)
}

/// 256-битный вектор (`vec8f`/`vec4d`) — требует целевого регистра ≥ 256 бит.
pub fn is_256bit(ty: Ty) -> bool {
    ty.is_256bit()
}

/// Тип можно хранить в слоте, параметре и результате: не `void` и не `!`.
pub fn is_storable(ty: Ty) -> bool {
    !matches!(ty, Ty::Void | Ty::Never)
}

/// Поддерживает ли цель тип значения (ширина векторного регистра профиля).
///
/// Скалярные типы и 128-битные векторы переносимы; 256-битные (`vec8f`/
/// `vec4d`) — тоже типы языка на ЛЮБОЙ цели (ADR-001, E59-02): на цели с
/// 128-битными векторными регистрами (например, ARM64/NEON) они
/// легализуются расщеплением на два 128-битных регистра при lowering, а не
/// запрещаются в sema/IR. См. [`requires_split`].
pub fn type_supported_on_target(ty: Ty, target: &TargetDescription) -> bool {
    if is_256bit(ty) {
        return target.vector_width_bits >= 128;
    }
    true
}

/// Нужна ли легализация 256-битного вектора расщеплением на два 128-битных
/// регистра на данной цели (ADR-001, E59-02).
pub fn requires_split(ty: Ty, target: &TargetDescription) -> bool {
    is_256bit(ty) && target.vector_width_bits < 256
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_vectors_are_legalized_not_forbidden_on_narrow_targets() {
        let wide = crate::target::active();
        assert_eq!(wide.vector_width_bits, 256);
        for ty in [Ty::Vec8f, Ty::Vec4d] {
            assert!(type_supported_on_target(ty, wide));
            assert!(!requires_split(ty, wide));
        }
        let mut narrow = *wide;
        narrow.vector_width_bits = 128;
        for ty in [Ty::Vec4i, Ty::Vec4f, Ty::Vec8f, Ty::Vec4d] {
            assert!(
                type_supported_on_target(ty, &narrow),
                "{ty} — тип языка на 128-битной цели"
            );
        }
        assert!(requires_split(Ty::Vec8f, &narrow));
        assert!(requires_split(Ty::Vec4d, &narrow));
        assert!(!requires_split(Ty::Vec4f, &narrow));
        assert!(!requires_split(Ty::Vec4i, &narrow));
        assert!(!requires_split(Ty::F64, &narrow));
    }
}
