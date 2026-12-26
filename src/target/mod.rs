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

pub use sandybridge::{
    GPR_ALL, GPR_CALLEE_SAVED, GPR_CALLER_SAVED, GPR_SCRATCH, INT_POOL, INT_POOL8, INT_POOL16,
    INT_POOL32, SANDYBRIDGE, VEC_CALLER_SAVED, VEC_POOL, VEC_SCRATCH,
};

/// Физический целочисленный регистр цели с формами имени 64/32/16/8 бит
/// (этап 61, E61-02): одна запись на регистр, ширины не рассинхронизируются.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PhysReg {
    /// Полное 64-битное имя (`rax`, `r12`).
    pub name64: &'static str,
    /// 32-битная форма (`eax`, `r12d`).
    pub name32: &'static str,
    /// 16-битная форма (`ax`, `r12w`).
    pub name16: &'static str,
    /// 8-битная форма (`al`, `r12b`).
    pub name8: &'static str,
}

impl PhysReg {
    /// Имя по умолчанию — 64-битное.
    pub fn name(self) -> &'static str {
        self.name64
    }

    /// Все четыре формы имени в порядке 64/32/16/8.
    pub fn names(self) -> [&'static str; 4] {
        [self.name64, self.name32, self.name16, self.name8]
    }
}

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

/// Регистровые пулы и ABI-классы цели (этап 61, E61-02).
///
/// Списки — явные метаданные для будущего глобального аллокатора (E61-03):
/// `gpr_pool = 14` (все GPR, кроме `rsp`/`rbp`), из них 9 caller-saved и
/// 5 callee-saved; 2 caller-saved (`rcx`, `r11`) зарезервированы под скретч
/// → 12 аллоцируемых GPR. Векторный пул — 16 `xmm`/`ymm` (все caller-saved),
/// 2 скретча (`xmm14`, `xmm15`) → 14 аллоцируемых; скалярные float и векторы
/// делят один пул. Текущий кодоген до E61-03 продолжает использовать прежний
/// пул из 9 caller-saved GPR (`INT_POOL`), поэтому `.asm` не меняется.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Registers {
    /// Весь целочисленный пул: все GPR, кроме `rsp` и `rbp` (14).
    pub gpr_pool: usize,
    /// Векторные регистры `xmm`/`ymm` (общий пул для float и векторов, 16).
    pub vec_pool: usize,
    /// Caller-saved GPR по System V AMD64 (9): `rax`, `rcx`, `rdx`, `rsi`,
    /// `rdi`, `r8`–`r11`.
    pub caller_saved: &'static [PhysReg],
    /// Callee-saved GPR по System V AMD64 (5): `rbx`, `r12`–`r15`.
    pub callee_saved: &'static [PhysReg],
    /// Скретч-резерв GPR (2 caller-saved, не выдаётся аллокатору): `rcx`
    /// (переменные сдвиги `cl`, клоббер syscall) и `r11` (клоббер syscall,
    /// временный регистр параллельных пересылок).
    pub scratch: &'static [PhysReg],
    /// Скретч-резерв XMM/YMM (2, не выдаётся аллокатору): `xmm14`, `xmm15`.
    pub vec_scratch: &'static [&'static str],
}

impl Registers {
    /// Сколько GPR доступно аллокатору (`gpr_pool - scratch.len()` = 12).
    pub fn allocatable_gpr(&self) -> usize {
        self.gpr_pool - self.scratch.len()
    }

    /// Сколько XMM/YMM доступно аллокатору (`vec_pool - vec_scratch.len()` =
    /// 14).
    pub fn allocatable_vec(&self) -> usize {
        self.vec_pool - self.vec_scratch.len()
    }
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
        use std::collections::BTreeSet;

        let registers = SANDYBRIDGE.registers;
        // Пул цели: 9 caller-saved + 5 callee-saved = 14, минус 2 скретча = 12.
        assert_eq!(registers.gpr_pool, 14);
        assert_eq!(registers.gpr_pool, GPR_ALL.len());
        assert_eq!(registers.caller_saved.len(), 9);
        assert_eq!(registers.callee_saved.len(), 5);
        assert_eq!(
            registers.caller_saved.len() + registers.callee_saved.len(),
            registers.gpr_pool
        );
        assert_eq!(registers.scratch.len(), 2);
        assert_eq!(registers.allocatable_gpr(), 12);
        assert!(
            registers
                .scratch
                .iter()
                .all(|scratch| registers.caller_saved.contains(scratch))
        );
        // Векторный пул: 16 xmm/ymm, 2 скретча → 14 аллоцируемых.
        assert_eq!(registers.vec_pool, 16);
        assert_eq!(registers.vec_pool, VEC_POOL);
        assert_eq!(registers.vec_pool, VEC_CALLER_SAVED.len());
        assert_eq!(registers.vec_scratch.len(), 2);
        assert_eq!(registers.allocatable_vec(), 14);
        assert!(
            registers
                .vec_scratch
                .iter()
                .all(|scratch| VEC_CALLER_SAVED.contains(scratch))
        );

        // Фактический пул текущего кодогена — ровно 9 caller-saved GPR;
        // все четыре таблицы ширин совпадают с PhysReg по элементам.
        assert_eq!(INT_POOL.len(), 9);
        assert_eq!(INT_POOL32.len(), 9);
        assert_eq!(INT_POOL16.len(), 9);
        assert_eq!(INT_POOL8.len(), 9);
        for (index, reg) in registers.caller_saved.iter().enumerate() {
            assert_eq!(INT_POOL[index], reg.name64);
            assert_eq!(INT_POOL32[index], reg.name32);
            assert_eq!(INT_POOL16[index], reg.name16);
            assert_eq!(INT_POOL8[index], reg.name8);
        }

        // Ни одна форма имени не пуста и не повторяется внутри регистра;
        // имена 64-битных форм уникальны по всему пулу.
        let mut forms = BTreeSet::new();
        for reg in registers.caller_saved.iter().chain(registers.callee_saved) {
            let names = reg.names();
            assert!(names.iter().all(|name| !name.is_empty()), "{reg:?}");
            for name in names {
                assert!(forms.insert(name), "дубликат формы имени `{name}`");
            }
        }
    }

    #[test]
    fn register_name_forms_cover_new_registers() {
        let registers = SANDYBRIDGE.registers;
        let find = |name64: &str| {
            registers
                .caller_saved
                .iter()
                .chain(registers.callee_saved)
                .copied()
                .find(|reg| reg.name64 == name64)
                .unwrap_or_else(|| panic!("нет регистра {name64}"))
        };
        assert_eq!(find("rbx").names(), ["rbx", "ebx", "bx", "bl"]);
        assert_eq!(find("r12").names(), ["r12", "r12d", "r12w", "r12b"]);
        assert_eq!(find("r13").names(), ["r13", "r13d", "r13w", "r13b"]);
        assert_eq!(find("r14").names(), ["r14", "r14d", "r14w", "r14b"]);
        assert_eq!(find("r15").names(), ["r15", "r15d", "r15w", "r15b"]);
        assert_eq!(find("rcx").names(), ["rcx", "ecx", "cx", "cl"]);
        assert_eq!(find("r11").names(), ["r11", "r11d", "r11w", "r11b"]);
        // Скретч по умолчанию — ровно rcx и r11; callee-saved не в скретче.
        let scratch: Vec<&str> = registers.scratch.iter().map(|reg| reg.name()).collect();
        assert_eq!(scratch, ["rcx", "r11"]);
        assert_eq!(registers.vec_scratch, ["xmm14", "xmm15"]);
        for reg in registers.callee_saved {
            assert!(!registers.scratch.contains(reg));
        }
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
