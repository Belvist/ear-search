//! EAR Search — независимый поисковый движок на CPU.
//!
//! Блок 1 (Foundation): каноническая модель документа, сжатие, языковой
//! процессор по спецификации, инвертированный/позиционный индекс, эталонный
//! полный перебор и собственный формат хранения.

pub mod analytics;
pub mod api;
pub mod compiler;
pub mod compression;
pub mod document;
pub mod execution;
pub mod index;
pub mod knowledge;
pub mod language;
pub mod optimizer;
pub mod ranking;
pub mod recommend;
pub mod storage;
pub mod suggest;
