//! The tree a plugin parses into. Every node keeps its line and column so errors point at the exact spot, and the
//! whole tree serialises to JSON (`rrl ast`) for storage and for the Blocks editor.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Plugin {
    pub name: String,
    pub bot: String,
    pub version: u32,
    pub icon: Option<String>,
    pub description: Option<Expr>,
    pub inputs: Vec<Input>,
    pub lists: Vec<ListDecl>,
    pub stores: Vec<Store>,
    pub checks: Vec<Check>,
    pub commands: Vec<Command>,
    pub forms: Vec<Form>,
    pub rules: Vec<Rule>,
    pub tests: Vec<Test>,
    pub migrations: Vec<Migration>,
    pub uses: Vec<Use>,
    pub span: Span,
    /// Where each header line was, for "missing" / "twice" errors.
    pub header_spans: Vec<(String, Span)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Input {
    pub name: String,
    pub ty: String,
    pub default: Option<Expr>,
    pub label: Expr,
    pub required: bool,
    pub doc: Option<String>,
    pub columns: Vec<Column>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    pub ty: String,
    pub label: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListDecl {
    pub name: String,
    pub items: Vec<String>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Member,
    Server,
    /// One value per row of a table input (`store row.post: text`), read and set in row events and in the button
    /// rules of buttons those events posted.
    Row,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Store {
    pub scope: Scope,
    pub name: String,
    pub ty: String,
    pub default: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    pub expr: Expr,
    pub span: Span,
}

/// A command option or a form field.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    pub ty: String,
    pub label: Expr,
    pub required: bool,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Command {
    pub name: String,
    pub description: Expr,
    pub options: Vec<Param>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Form {
    pub id: String,
    pub title: Expr,
    pub fields: Vec<Param>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    pub name: String,
    pub when: Event,
    pub conditions: Option<Expr>,
    pub then: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    /// `message`, `command`, `timer`, `schedule`…
    pub kind: String,
    /// The name after the event: `command "streak"`, `timer "lost"`.
    pub arg: Option<String>,
    /// `when message in input.channels`
    pub filter: Option<Expr>,
    /// `schedule every 1d` (seconds) `at "00:00"`
    pub every: Option<f64>,
    pub at: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "stmt", rename_all = "lowercase")]
pub enum Stmt {
    Let { name: String, value: Expr, span: Span },
    Set { target: Expr, value: Expr, span: Span },
    Clear { target: Expr, span: Span },
    If {
        cond: Expr,
        then: Vec<Stmt>,
        otherwise: Vec<Stmt>,
        /// `else` was written (an empty `otherwise` alone can't tell).
        has_else: bool,
        /// `otherwise` is a single `else if`.
        else_if: bool,
        span: Span,
    },
    Action(Action),
}

impl Stmt {
    pub fn span(&self) -> Span {
        match self {
            Stmt::Let { span, .. } | Stmt::Set { span, .. } | Stmt::Clear { span, .. } | Stmt::If { span, .. } => *span,
            Stmt::Action(a) => a.span,
        }
    }
}

/// One action. `kind` picks which slots are used (see `robtic_rules.md` §13):
///
/// | kind | slots |
/// |---|---|
/// | reply | message, private, duration (`for`), buttons |
/// | send | message, target (channel), buttons, value (`as row.post`: edit the message kept there, or post and keep it) |
/// | dm | target (member), message, buttons |
/// | update | message, buttons: replaces the message whose button or menu was used |
/// | react | value (emoji) |
/// | give_role / take_role | value (role), duration (`for`), target (`to` / `from`) |
/// | tier_roles | value (table), extra (`at`), target (`to`) |
/// | give_points | value (amount), extra (reason), target (`to`) |
/// | start_timer / stop_timer | name, duration (`after`), target (`for`) |
/// | show_form | name |
/// | delete | value (a kept message: `delete row.post`), else the event's message |
/// | warn / jail / alert / log | value (text) |
/// | mute / timeout | duration, value (reason) |
/// | strike | name |
/// | slowmode | duration (delay), extra (`for`) |
/// | lock | duration (`for`) |
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Action {
    pub kind: String,
    pub message: Option<Message>,
    pub value: Option<Expr>,
    pub extra: Option<Expr>,
    pub target: Option<Expr>,
    pub duration: Option<Expr>,
    pub name: Option<String>,
    pub private: bool,
    pub buttons: Vec<Button>,
    pub span: Span,
}

impl Action {
    pub fn new(kind: &str, span: Span) -> Self {
        Self { kind: kind.into(), message: None, value: None, extra: None, target: None, duration: None, name: None, private: false, buttons: vec![], span }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Message {
    Text { text: Expr },
    Embed { fields: Vec<EmbedField> },
    /// `components { … }`: the same fields, sent as a Discord Components message (a container).
    Components { fields: Vec<EmbedField> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbedField {
    pub name: String,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Button {
    pub id: String,
    pub label: Expr,
    pub style: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Test {
    pub name: String,
    pub steps: Vec<TestStep>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "lowercase")]
pub enum TestStep {
    Given { target: Expr, value: Expr, span: Span },
    Let { name: String, value: Expr, span: Span },
    When {
        event: String,
        arg: Option<String>,
        channel: Option<Expr>,
        by: Option<Expr>,
        with: Vec<(String, Expr)>,
        span: Span,
    },
    Wait { duration: Expr, span: Span },
    Expect { cond: Expr, span: Span },
    /// `expect reply contains "x"`, `expect nothing`
    ExpectAction { action: String, contains: Option<String>, span: Span },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Migration {
    pub from: u32,
    pub body: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Use {
    pub module: String,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum ExprKind {
    Number { v: f64 },
    Percent { v: f64 },
    /// Seconds.
    Duration { v: f64 },
    Bool { v: bool },
    Color { v: String },
    Emoji { v: String },
    Text { parts: Vec<TextPart> },
    Bilingual { en: Box<Expr>, ar: Box<Expr> },
    Now,
    Today,
    Yesterday,
    Here,
    Name { name: String },
    Field { base: Box<Expr>, name: String },
    Call { func: Box<Expr>, args: Vec<Expr> },
    List { items: Vec<Expr> },
    Neg { expr: Box<Expr> },
    Not { expr: Box<Expr> },
    Binary { op: BinOp, left: Box<Expr>, right: Box<Expr> },
    /// `( … )`, kept so "mixed and/or" can tell what was bracketed.
    Group { expr: Box<Expr> },
    IfElse { cond: Box<Expr>, then: Box<Expr>, otherwise: Box<Expr> },
    Top { field: Box<Expr>, count: Box<Expr>, line: Vec<TextPart> },
    /// `member "Sara"`, `channel "general"`, `role "Staff"`: tests only.
    Entity { kind: String, name: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "p", rename_all = "lowercase")]
pub enum TextPart {
    Lit { v: String },
    Expr { e: Expr },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BinOp {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Contains,
    StartsWith,
    EndsWith,
    Matches,
    In,
    NotIn,
    AnyIn,
    Add,
    Sub,
    Mul,
    Div,
}

impl BinOp {
    pub fn word(self) -> &'static str {
        match self {
            BinOp::Or => "or",
            BinOp::And => "and",
            BinOp::Eq => "=",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::Contains => "contains",
            BinOp::StartsWith => "starts_with",
            BinOp::EndsWith => "ends_with",
            BinOp::Matches => "matches",
            BinOp::In => "in",
            BinOp::NotIn => "not in",
            BinOp::AnyIn => "any in",
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
        }
    }
}
