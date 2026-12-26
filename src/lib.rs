//! Библиотека компилятора SandyLang.
//!
//! Общий front-end (`lexer`, `parser`, `ast`, `sema`), типизированное IR
//! (`ir`: AST→IR, верификатор, IR-инлайн, IR-векторизация, IR-проходы),
//! backend (`backend::x86_64` — понижение IR в NASM), диагностика
//! (`diagnostic`), машинный манифест (`spec`), контекстная помощь (`context`,
//! этап 48), объяснение оптимизаций (`explain`, этап 51) и эталонная модель
//! семантики (`interp`, этап 39).
//!
//! `sandyc` (`src/main.rs`) — тонкий CLI поверх этой библиотеки. Эталонная
//! модель не обращается к кодогенератору и IR-проходам и используется
//! differential-стендом (`tests/model_l1.rs` и последующие этапы 39).

pub mod ast;
pub mod backend;
pub mod codegen;
pub mod consts;
pub mod context;
pub mod diagnostic;
pub mod explain;
pub mod frontend;
pub mod interp;
pub mod ir;
pub mod lexer;
pub mod limits;
pub mod memory;
pub mod optnote;
pub mod optreport;
pub mod parser;
pub mod platform;
pub mod scope;
pub mod sema;
pub mod simd;
pub mod slgen;
pub mod spec;
pub mod suggestions;
pub mod target;
pub mod vec;
pub mod verify;
