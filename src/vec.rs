//! Переносимые векторные операции `vec.*` (этап 59б, E59-02, ADR-001).
//!
//! Слой 1 языка: операции над типами-векторами с семантикой ПО ТИПУ, а не по
//! регистру/набору инструкций. `vec.add`/`vec.mul` покоординатны для любого
//! из `vec4i`/`vec4f`/`vec8f`/`vec4d`, `vec.load`/`vec.store` читают/пишут
//! `size_bytes(T)` байт без требования выравнивания, `vec.splat` заполняет
//! все ланки скаляром элемента того же типа. Конкретная инструкция выбирается
//! backend'ом (на Sandy Bridge — `sse.*`/`avx.*`, слой 2); на 128-битной цели
//! `vec8f`/`vec4d` легализуются расщеплением на два 128-битных регистра
//! (см. `docs/architecture/adr-001-vec-types-and-128bit-target.md`).
//!
//! Этот модуль — единственное место, где перечислены имена `vec.*`, их
//! арность и связь «тип вектора ↔ тип элемента»; `sema`, IR-билдер, IR-
//! верификатор, `simd`, `interp`, кодоген и `spec` читают правила отсюда.

use crate::ast::Ty;

/// Допустимые подстановки параметра типа `T` для `vec.*` (порядок — как в
/// `--dump-spec`). `vec8f`/`vec4d` — полноценные типы языка на любой цели:
/// на 128-битной цели они легализуются расщеплением, а не запрещаются.
pub const ELEM_TYPES: [Ty; 4] = [Ty::Vec4i, Ty::Vec4f, Ty::Vec8f, Ty::Vec4d];

/// Имена операций слоя 1 (по алфавиту).
pub const NAMES: [&str; 5] = ["vec.add", "vec.load", "vec.mul", "vec.splat", "vec.store"];

/// Вид переносимой векторной операции.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VecOp {
    Add,
    Mul,
    Load,
    Store,
    Splat,
}

/// Вид операции по её имени; `None` — не `vec.*` слоя 1.
pub fn vec_op(name: &str) -> Option<VecOp> {
    Some(match name {
        "vec.add" => VecOp::Add,
        "vec.mul" => VecOp::Mul,
        "vec.load" => VecOp::Load,
        "vec.store" => VecOp::Store,
        "vec.splat" => VecOp::Splat,
        _ => return None,
    })
}

/// Векторный тип языка (`vec4i`/`vec4f`/`vec8f`/`vec4d`).
pub fn is_vec_ty(ty: Ty) -> bool {
    matches!(ty, Ty::Vec4i | Ty::Vec4f | Ty::Vec8f | Ty::Vec4d)
}

/// Тип скалярного элемента вектора: `vec4i → i64`, `vec4f/vec8f → f32`,
/// `vec4d → f64`.
pub fn elem_ty(ty: Ty) -> Option<Ty> {
    Some(match ty {
        Ty::Vec4i => Ty::I64,
        Ty::Vec4f | Ty::Vec8f => Ty::F32,
        Ty::Vec4d => Ty::F64,
        _ => return None,
    })
}

/// Тип вектора, в который `vec.splat` без контекста раскладывает скаляр.
/// Для `f32` результат неоднозначен (`vec4f` или `vec8f`) — нужен контекст
/// типа (`let`/`set`/`ret`/аргумент вызова).
pub fn vec_ty_for_scalar(scalar: Ty) -> Option<Ty> {
    match scalar {
        Ty::I64 => Some(Ty::Vec4i),
        Ty::F64 => Some(Ty::Vec4d),
        _ => None,
    }
}

/// Число аргументов операции.
pub fn arity(op: VecOp) -> usize {
    match op {
        VecOp::Add | VecOp::Mul | VecOp::Load => 2,
        VecOp::Store => 3,
        VecOp::Splat => 1,
    }
}

/// Конкретная сигнатура `(params, ret)` после подстановки `T = ty`.
/// Возвращает `None`, если `ty` — не векторный тип.
pub fn concrete_sig(op: VecOp, ty: Ty) -> Option<([Ty; 3], usize, Ty)> {
    if !is_vec_ty(ty) {
        return None;
    }
    Some(match op {
        VecOp::Add | VecOp::Mul => ([ty, ty, Ty::Void], 2, ty),
        VecOp::Load => ([Ty::Ptr, Ty::I64, Ty::Void], 2, ty),
        VecOp::Store => ([Ty::Ptr, Ty::I64, ty], 3, Ty::Void),
        VecOp::Splat => ([elem_ty(ty)?, Ty::Void, Ty::Void], 1, ty),
    })
}

/// Список типов параметров для `--dump-spec` (параметрический вид: `T` —
/// тип вектора, `elem(T)` — его скалярный элемент).
pub fn params_schema(op: VecOp) -> &'static [&'static str] {
    match op {
        VecOp::Add | VecOp::Mul => &["T", "T"],
        VecOp::Load => &["ptr", "i64"],
        VecOp::Store => &["ptr", "i64", "T"],
        VecOp::Splat => &["elem(T)"],
    }
}

/// Результат операции для `--dump-spec`.
pub fn result_schema(op: VecOp) -> &'static str {
    match op {
        VecOp::Store => "void",
        _ => "T",
    }
}

/// Размер вектора в байтах (объём `vec.load`/`vec.store`).
pub fn width_bytes(ty: Ty) -> usize {
    ty.size_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_sorted_and_unique() {
        for pair in NAMES.windows(2) {
            assert!(pair[0] < pair[1]);
        }
        let mut seen = std::collections::BTreeSet::new();
        for name in NAMES {
            assert!(seen.insert(name));
            let op = vec_op(name).unwrap();
            assert!(is_vec_ty(ELEM_TYPES[0]));
            for ty in ELEM_TYPES {
                let (params, n, ret) = concrete_sig(op, ty).expect("векторный тип");
                assert_eq!(n, arity(op));
                assert_eq!(params[0].size_bytes() > 0, true);
                if op == VecOp::Store {
                    assert_eq!(ret, Ty::Void);
                } else {
                    assert_eq!(ret, ty);
                }
                if op == VecOp::Splat {
                    assert_eq!(params[0], elem_ty(ty).unwrap());
                }
            }
        }
    }

    #[test]
    fn non_vector_types_are_rejected() {
        assert!(concrete_sig(VecOp::Add, Ty::I64).is_none());
        assert!(elem_ty(Ty::F32).is_none());
        assert_eq!(vec_ty_for_scalar(Ty::F32), None);
        assert_eq!(vec_ty_for_scalar(Ty::I64), Some(Ty::Vec4i));
        assert_eq!(vec_ty_for_scalar(Ty::F64), Some(Ty::Vec4d));
        assert_eq!(width_bytes(Ty::Vec4f), 16);
        assert_eq!(width_bytes(Ty::Vec4d), 32);
    }
}
