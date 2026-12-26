//! Backend x86-64 (`x86_64`): реализация [`Backend`](super::Backend) поверх
//! понижения типизированного IR в NASM под Sandy Bridge.
//!
//! E58-07: прежний AST-кодоген, текстовый пепхол (`peephole.rs`), AST-инлайн
//! и AST-векторизация удалены; эмиттеры операций и рантайма остались в
//! `codegen.rs`/`runtime.rs`, а понижение IR — в `lower.rs`.

pub mod abi;
pub mod codegen;
pub mod regalloc;
pub mod registers;
pub mod runtime;

use crate::diagnostic::Diagnostic;
use crate::target::{self, TargetDescription};

use super::{Artifact, Backend, EmitOptions};

pub type CodegenError = Diagnostic;

/// Backend целевой платформы x86-64 (профиль — `target::active()`).
pub struct X86_64Backend;

/// Единственный экземпляр backend'а x86-64.
pub static X86_64: X86_64Backend = X86_64Backend;

impl Backend for X86_64Backend {
    fn name(&self) -> &'static str {
        "x86_64"
    }

    fn target(&self) -> &'static TargetDescription {
        target::active()
    }

    fn emit_ir(
        &self,
        module: &crate::ir::Module,
        opts: &EmitOptions,
    ) -> Result<Artifact, Vec<CodegenError>> {
        let cfg = codegen::CodegenConfig {
            bounds_check: opts.bounds_check,
            source_path: opts.source_path.clone(),
        };
        codegen::lower::generate_ir(module, cfg).map(|asm| Artifact { asm })
    }
}
