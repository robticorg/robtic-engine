//! The rules model. Serialises exactly like the dashboard's (`{ "t": "num", "v": 5 }` …), so values stored by the
//! dashboard (installer inputs) deserialise straight into it.

use crate::catalog::{ActionKind, InputType, Op, When};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "lowercase")]
pub enum Value {
    Num(f64),
    Pct(f64),
    /// Seconds.
    Dur(f64),
    Str(String),
    Bool(bool),
    List(String),
    Input(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Condition {
    pub not: bool,
    pub field: String,
    pub args: Vec<Value>,
    pub op: Op,
    pub value: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Action {
    pub kind: ActionKind,
    pub args: Vec<Option<Value>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Join {
    And,
    Or,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Escalate {
    pub condition: Condition,
    pub then: Vec<Action>,
    #[serde(rename = "else")]
    pub otherwise: Vec<Action>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub name: String,
    pub when: When,
    pub join: Join,
    pub conditions: Vec<Condition>,
    pub actions: Vec<Action>,
    pub escalate: Option<Escalate>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleInput {
    pub key: String,
    #[serde(rename = "type")]
    pub ty: InputType,
    pub label: String,
    pub default: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleList {
    pub name: String,
    pub items: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RuleSet {
    pub inputs: Vec<RuleInput>,
    pub lists: Vec<RuleList>,
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuleError {
    pub line: usize,
    pub col: usize,
    pub message: String,
}

impl std::fmt::Display for RuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}:{}: {}", self.line, self.col, self.message)
    }
}

impl std::error::Error for RuleError {}
