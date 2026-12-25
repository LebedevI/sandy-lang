//! Backend x86-64 (`x86_64`): реализация [`Backend`](super::Backend) поверх
//! кодогенератора NASM под Sandy Bridge. Перенесён из `src/codegen.rs`
//! на этапе 56 без изменения логики.
//!
//! E58-06: `peephole` — явно помеченный временный текстовый этап только
//! AST-кодогена (путь по умолчанию); `--ir`-lowering его не использует,
//! удалить/заменить при E58-07.

pub mod abi;
pub mod codegen;
pub mod peephole;
pub mod registers;
pub mod runtime;

use crate::ast::Program;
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

    fn emit(&self, prog: &Program, opts: &EmitOptions) -> Result<Artifact, Vec<CodegenError>> {
        let cfg = codegen::CodegenConfig {
            bounds_check: opts.bounds_check,
            source_path: opts.source_path.clone(),
        };
        codegen::generate_with(prog, cfg).map(|asm| Artifact { asm })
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
