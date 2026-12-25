//! Code-anchored agent memory helpers.
//!
//! This crate is pure logic over files on disk. It never persists anything:
//!
//! - [`list_symbols`] extracts definitions from source via tree-sitter.
//! - [`ast_hash`], [`anchor_for`] and [`check_freshness`] detect when the code a
//!   memory describes has changed, ignoring formatting and comments.
//! - [`build_repo_map`] renders a token-budgeted, ranked map of a repository.
//! - [`load_rule_files`] reads project rule files such as `AGENTS.md`.
//! - [`detect_anchor`] finds the first file path mentioned in free text.
//! - [`recall`] selects the memories to show for a query.

mod anchor;
mod error;
mod hash;
mod language;
mod recall;
mod repo_map;
mod rules;
mod symbols;

pub use anchor::{anchor_for, check_freshness, detect_anchor};
pub use error::{Error, Result};
pub use hash::ast_hash;
pub use language::Language;
pub use recall::recall;
pub use repo_map::{RepoMap, RepoMapOptions, build_repo_map};
pub use rules::{RuleFile, load_rule_files};
pub use symbols::{Symbol, SymbolKind, list_symbols};
