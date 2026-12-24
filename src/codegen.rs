//! Совместимый реэкспорт кодогенератора x86-64 (этап 56).
//!
//! Реализация перенесена в [`crate::backend::x86_64::codegen`]; модуль оставлен,
//! чтобы существующие импорты (`sandyc::codegen::MMAP_CAP` в `spec.rs` и
//! тестах, `CodegenConfig`/`generate_with` в CLI) продолжали работать без
//! правок. Новый код должен обращаться к [`crate::backend`] (`active().emit`).

pub use crate::backend::x86_64::codegen::{
    Codegen, CodegenConfig, CodegenError, MMAP_CAP, generate, generate_with,
};
