//! Robtic Rules — the English-like rules language of AutoMod's Advanced mode.
//!
//! ```text
//! input caps_limit: percent = 70% "Caps limit"
//!
//! rule "No shouting"
//! when message
//! if message.length >= 10
//! and message.caps_ratio > input.caps_limit
//! and not member.has_role("Staff")
//! then
//!   delete
//!   strike "caps"
//!   if member.strikes("caps", 1h) >= 3 then mute 30m "Stop shouting" else warn "Please don't shout"
//! ```
//!
//! The dashboard (robtic-discord `libs/shared/src/robtic-rules.ts`) has the same parser for Blocks ⇄ Code and its
//! test bench; this crate is the one that runs. Both must accept exactly the same language.

pub mod ast;
pub mod catalog;
pub mod eval;
pub mod parser;

pub use ast::*;
pub use catalog::{ActionKind, InputType, Op, ValueType, When};
pub use eval::{Evaluator, Facts, Outcome, ResolvedAction};
pub use parser::{parse, problems};

#[cfg(test)]
mod tests;
