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
/// Скалярные типы считаются переносимыми; 256-битные векторы допустимы
/// только на цели, у которой `vector_width_bits >= 256`.
pub fn type_supported_on_target(ty: Ty, target: &TargetDescription) -> bool {
    if is_256bit(ty) {
        return target.vector_width_bits >= 256;
    }
    true
}
