//! Robtic Rules 2 (RRL): the plugin language. The reference is `Documents/robtic_rules.md`.
//!
//! ```text
//! source ──► lexer ──► parser ──► AST ──► checker ──► Report (errors, warnings, permissions)
//! ```
//!
//! The evaluator (`eval`) runs the tree the checker approved, one event at a time; the test runner (`testing`)
//! runs a plugin's tests with it against a pretend server.

pub mod ast;
pub mod check;
pub mod eval;
pub mod lexer;
pub mod parser;
pub mod testing;

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

/// One problem, at a line and column, worded for the person writing the plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub severity: Severity,
    pub line: usize,
    pub col: usize,
    pub message: String,
}

impl Diagnostic {
    pub fn error(line: usize, col: usize, message: impl Into<String>) -> Self {
        Self { severity: Severity::Error, line, col, message: message.into() }
    }
    pub fn warning(line: usize, col: usize, message: impl Into<String>) -> Self {
        Self { severity: Severity::Warning, line, col, message: message.into() }
    }
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        write!(f, "{}:{}  {:<7}  {}", self.line, self.col, s, self.message)
    }
}

/// Everything the checker found.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    pub diagnostics: Vec<Diagnostic>,
    /// What the plugin asks to do, shown before install (worked out from the code).
    pub permissions: Vec<String>,
}

impl Report {
    pub fn errors(&self) -> impl Iterator<Item = &Diagnostic> {
        self.diagnostics.iter().filter(|d| d.severity == Severity::Error)
    }
    pub fn warnings(&self) -> impl Iterator<Item = &Diagnostic> {
        self.diagnostics.iter().filter(|d| d.severity == Severity::Warning)
    }
    pub fn ok(&self) -> bool {
        self.errors().next().is_none()
    }
}

/// Reads and checks a plugin. Returns the tree only when it parsed; the report holds every problem.
pub fn check_source(src: &str) -> (Option<ast::Plugin>, Report) {
    let tokens = match lexer::lex(src) {
        Ok(t) => t,
        Err(d) => return (None, Report { diagnostics: vec![d], permissions: vec![] }),
    };
    // Every broken item is reported; the checker runs once the whole file reads.
    let (plugin, errors) = parser::parse_all(tokens);
    if !errors.is_empty() {
        return (None, Report { diagnostics: errors, permissions: vec![] });
    }
    let report = check::check(&plugin);
    (Some(plugin), report)
}

/// Checks a plugin and, when it has no errors, runs its tests. `None`: it didn't check, so nothing ran.
pub fn test_source(src: &str) -> (Report, Option<Vec<testing::TestResult>>) {
    let (plugin, report) = check_source(src);
    match plugin {
        Some(p) if report.ok() => {
            let results = testing::run_tests(&p);
            (report, Some(results))
        }
        _ => (report, None),
    }
}

/// What a settings page needs to draw a plugin: its name, bot, and each input (type, label in both languages, help
/// text, default, required, table columns), as JSON. Defaults are plain values: durations in seconds, text with its
/// `{values}` written back as the server would type them.
pub fn describe(p: &ast::Plugin) -> serde_json::Value {
    use ast::{Expr, ExprKind, TextPart};
    use serde_json::json;
    fn text(e: &Expr, ar: bool) -> String {
        match &e.kind {
            ExprKind::Text { parts } => parts
                .iter()
                .map(|p| match p {
                    TextPart::Lit { v } => v.replace('{', "{{").replace('}', "}}"),
                    TextPart::Expr { e } => format!("{{{}}}", testing::expr_text(e)),
                })
                .collect(),
            ExprKind::Bilingual { en, ar: a } => text(if ar { a } else { en }, ar),
            _ => String::new(),
        }
    }
    let both = |e: &Expr| json!({ "en": text(e, false), "ar": text(e, true) });
    let value = |e: &Expr| -> serde_json::Value {
        match &e.kind {
            ExprKind::Number { v } | ExprKind::Percent { v } | ExprKind::Duration { v } => json!(v),
            ExprKind::Bool { v } => json!(v),
            ExprKind::Color { v } => json!(v),
            ExprKind::Emoji { v } => json!(v),
            ExprKind::Text { .. } | ExprKind::Bilingual { .. } => json!(text(e, false)),
            _ => serde_json::Value::Null,
        }
    };
    let inputs: Vec<serde_json::Value> = p
        .inputs
        .iter()
        .map(|i| {
            json!({
                "name": i.name,
                "type": i.ty,
                "label": both(&i.label),
                "doc": i.doc,
                "default": i.default.as_ref().map(value),
                "required": i.required,
                "columns": i.columns.iter().map(|c| json!({ "name": c.name, "type": c.ty, "label": both(&c.label) })).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "name": p.name,
        "bot": p.bot,
        "version": p.version,
        "description": p.description.as_ref().map(both),
        "inputs": inputs,
        "commands": p.commands.iter().map(|c| c.name.clone()).collect::<Vec<_>>(),
    })
}

/// `describe` for source text, after checking it. `None` when it doesn't check clean.
pub fn describe_source(src: &str) -> Option<serde_json::Value> {
    match check_source(src) {
        (Some(p), r) if r.ok() => Some(describe(&p)),
        _ => None,
    }
}
