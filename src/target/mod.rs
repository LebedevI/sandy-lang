//! Описание цели сборки (`TargetDescription`, этап 55): единственный источник
//! истины о платформе.
//!
//! Здесь собраны факты о цели: ОС, архитектура, микроархитектура, разрешённые и
//! запрещённые наборы инструкций, ширина векторного регистра, кэш-линия, ABI,
//! синтаксис ассемблера и регистровые пулы. Кодоген, `spec` (`--dump-spec`),
//! `context`, `sema`, диагностика и справка читают данные отсюда, а не из
//! собственных констант.
//!
//! Инвариант (проверяется `tests/e2e_stage55.rs`): вне `src/target/` в
//! некомментарном коде нет литералов имени микроархитектуры и состава наборов
//! ISA — только ссылки на поля [`TargetDescription`].

pub mod sandybridge;

pub use sandybridge::{INT_POOL, INT_POOL8, INT_POOL16, INT_POOL32, SANDYBRIDGE, VEC_POOL};

/// Физический класс регистров цели.
///
/// Понятие цели (этап 61, E61-01): анализ интервалов жизни на IR
/// архитектурно-нейтрален и различает только два физических класса —
/// целочисленный (`Gpr`: `i64`/`u64`/`ptr`) и векторный/вещественный (`Xmm`:
/// `f32`/`f64` и все `vec*`, скаляры и векторы делят один пул xmm/ymm).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RegClass {
    /// Регистр общего назначения (целое, указатель).
    Gpr,
    /// Векторный/вещественный регистр (скалярные float и векторы — общий пул).
    Xmm,
}

impl RegClass {
    /// Класс физического регистра для типа значения (`None` для `void`/`!`).
    pub fn for_type(ty: crate::ast::Ty) -> Option<RegClass> {
        use crate::ast::Ty;
        match ty {
            Ty::Void | Ty::Never => None,
            Ty::I64 | Ty::U64 | Ty::Ptr => Some(RegClass::Gpr),
            Ty::F32 | Ty::F64 | Ty::Vec4i | Ty::Vec4f | Ty::Vec8f | Ty::Vec4d => {
                Some(RegClass::Xmm)
            }
        }
    }

    /// Стабильное имя класса для дампа.
    pub fn name(self) -> &'static str {
        match self {
            RegClass::Gpr => "gpr",
            RegClass::Xmm => "vector",
        }
    }
}

/// Регистровые пулы, доступные аллокатору.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Registers {
    /// Целочисленные регистры общего назначения (кроме `rsp` и `rbp`).
    pub gpr_pool: usize,
    /// Векторные регистры `xmm`/`ymm` (общий пул).
    pub vec_pool: usize,
}

/// Описание цели сборки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetDescription {
    /// ОС платформы (`linux`).
    pub os: &'static str,
    /// Архитектура (`x86_64`) — как в `--dump-spec`.
    pub arch: &'static str,
    /// Архитектура в человекочитаемом виде (`x86-64`) — для справки и текстов.
    pub arch_display: &'static str,
    /// Идентификатор микроархитектуры (`sandybridge`) — как в `--dump-spec`.
    pub microarch: &'static str,
    /// Отображаемое имя микроархитектуры (`Sandy Bridge`) — для справки и
    /// сообщений.
    pub microarch_display: &'static str,
    /// Разрешённые наборы и расширения ISA в порядке `--dump-spec`.
    pub features: &'static [&'static str],
    /// Запрещённые наборы ISA в порядке `--dump-spec`.
    pub forbidden: &'static [&'static str],
    /// Ширина векторного регистра в битах.
    pub vector_width_bits: u32,
    /// Размер кэш-линии в байтах.
    pub cache_line_bytes: u32,
    /// Соглашение о вызовах (`System V AMD64 ABI`).
    pub abi: &'static str,
    /// Синтаксис ассемблера (`NASM`).
    pub asm_syntax: &'static str,
    /// Регистровые пулы аллокатора.
    pub registers: Registers,
    /// Строка-заголовок `.asm` с описанием цели (без завершающего `\n`).
    pub asm_target_comment: &'static str,
}

/// Активная цель сборки — единственная точка выбора профиля.
pub fn active() -> &'static TargetDescription {
    &SANDYBRIDGE
}

impl TargetDescription {
    /// «x86-64 / Sandy Bridge» — для справки и сообщений.
    pub fn display(&self) -> String {
        format!("{} / {}", self.arch_display, self.microarch_display)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pools_match_registers_field() {
        let registers = SANDYBRIDGE.registers;
        assert_eq!(registers.gpr_pool, INT_POOL.len());
        assert_eq!(registers.gpr_pool, INT_POOL32.len());
        assert_eq!(registers.gpr_pool, INT_POOL16.len());
        assert_eq!(registers.gpr_pool, INT_POOL8.len());
        assert_eq!(registers.vec_pool, VEC_POOL);
    }

    #[test]
    fn display_uses_profile_names() {
        assert_eq!(SANDYBRIDGE.display(), "x86-64 / Sandy Bridge");
        assert_eq!(active().arch, "x86_64");
        assert_eq!(active().microarch, "sandybridge");
        assert_eq!(active().os, "linux");
    }

    #[test]
    fn features_and_forbidden_are_disjoint() {
        let target = active();
        assert!(!target.features.is_empty());
        assert!(!target.forbidden.is_empty());
        for feature in target.forbidden {
            assert!(
                !target.features.contains(feature),
                "набор `{feature}` не может быть одновременно разрешён и запрещён"
            );
        }
    }
}
