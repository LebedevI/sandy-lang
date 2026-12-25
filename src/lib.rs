//! Библиотека компилятора SandyLang.
//!
//! Общий front-end (`lexer`, `parser`, `ast`, `sema`), оптимизации (`inline`,
//! `vectorize`), кодогенератор (`codegen`), диагностика (`diagnostic`),
//! машинный манифест (`spec`), контекстная помощь (`context`, этап 48) и
//! эталонная модель семантики (`interp`, этап 39).
//!
//! `sandyc` (`src/main.rs`) — тонкий CLI поверх этой библиотеки. Эталонная
//! модель не обращается к `codegen`/`vectorize`/`inline` и используется
//! differential-стендом (`tests/model_l1.rs` и последующие этапы 39).

pub mod ast;
pub mod backend;
pub mod codegen;
pub mod context;
pub mod diagnostic;
pub mod inline;
pub mod interp;
pub mod ir;
pub mod lexer;
pub mod limits;
pub mod memory;
pub mod optreport;
pub mod parser;
pub mod platform;
pub mod sema;
pub mod simd;
pub mod slgen;
pub mod spec;
pub mod suggestions;
pub mod target;
pub mod vectorize;
pub mod verify;
