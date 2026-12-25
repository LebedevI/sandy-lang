//! Совместимый реэкспорт кодогенератора x86-64 (этап 56).
//!
//! Реализация — в [`crate::backend::x86_64::codegen`]; модуль оставлен, чтобы
//! существующие импорты (`sandyc::codegen::MMAP_CAP` в `spec.rs` и тестах)
//! продолжали работать. Новый код должен обращаться к [`crate::backend`].

pub use crate::backend::x86_64::codegen::{CodegenConfig, CodegenError, MMAP_CAP};
