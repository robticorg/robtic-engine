//! Running rules. The engine supplies the facts through [`Facts`]; the evaluator decides which rules fire and which
//! actions follow (including the escalation branch). Strikes are counted by the engine — a rule's `strike` action is
//! returned like any other action.

use crate::ast::*;
use crate::catalog::{ActionKind, Op, When};
use std::collections::HashMap;

/// Everything a rule can ask about the event. Time windows are in seconds.
pub trait Facts {
    fn message_content(&self) -> &str;
    fn attachments(&self) -> u32 { 0 }
    fn has_image(&self) -> bool { false }
    fn is_reply(&self) -> bool { false }
    fn account_age_secs(&self) -> f64;
    fn joined_secs(&self) -> f64 { 0.0 }
    fn level(&self) -> f64 { 0.0 }
    fn warnings(&self) -> f64 { 0.0 }
    fn is_booster(&self) -> bool { false }
    /// By role ID or role name (case-insensitive).
    fn has_role(&self, role: &str) -> bool;
    fn member_name(&self) -> &str { "" }
    fn member_messages(&self, window_secs: f64) -> f64;
    fn same_message(&self, window_secs: f64) -> f64;
    fn strikes(&self, name: &str, window_secs: f64) -> f64;
    /// By channel ID or name.
    fn in_channel(&self, channel: &str) -> bool;
    fn channel_messages(&self, window_secs: f64) -> f64;
    fn server_joins(&self, window_secs: f64) -> f64;
    /// Normalised word-list match (Arabic folding, leetspeak, spacing) — supplied by the automod crate.
    fn any_word(&self, words: &[String]) -> bool;
    /// RE2-style regex test; invalid patterns never match.
    fn matches(&self, pattern: &str) -> bool;
}

/// An action with its values resolved (inputs filled in).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ResolvedAction {
    pub kind: ActionKind,
    pub args: Vec<Option<Value>>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Outcome {
    pub rule: String,
    pub actions: Vec<ResolvedAction>,
}

pub struct Evaluator<'a> {
    set: &'a RuleSet,
    inputs: &'a HashMap<String, Value>,
}

static URL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)https?://\S+").unwrap());
static INVITE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)(discord\.gg|discord(app)?\.com/invite)/\S+").unwrap());
static MENTION: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"<@[!&]?\d+>").unwrap());
static CUSTOM_EMOJI: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"<a?:\w+:\d+>").unwrap());

/// Pictographic emoji (approximate: the main emoji blocks) plus custom emojis.
pub fn emoji_count(text: &str) -> usize {
    let custom = CUSTOM_EMOJI.find_iter(text).count();
    let plain = text.chars().filter(|c| {
        let u = *c as u32;
        (0x1F300..=0x1FAFF).contains(&u) || (0x2600..=0x27BF).contains(&u) || (0x1F000..=0x1F2FF).contains(&u)
    }).count();
    custom + plain
}

/// Share of letters in capitals, 0–100.
pub fn caps_ratio(text: &str) -> f64 {
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    if letters == 0 {
        return 0.0;
    }
    let upper = text.chars().filter(|c| c.is_uppercase()).count();
    (upper as f64 / letters as f64 * 100.0).round()
}

pub fn link_count(text: &str) -> usize { URL.find_iter(text).count() }
pub fn invite_count(text: &str) -> usize { INVITE.find_iter(text).count() }
pub fn mention_count(text: &str) -> usize { MENTION.find_iter(text).count() + text.matches("@everyone").count() + text.matches("@here").count() }

enum Fact {
    Num(f64),
    Text(String),
    Bool(bool),
}

impl<'a> Evaluator<'a> {
    pub fn new(set: &'a RuleSet, inputs: &'a HashMap<String, Value>) -> Self {
        Self { set, inputs }
    }

    fn resolve(&self, v: &Value) -> Value {
        match v {
            Value::Input(k) => self.inputs.get(k).cloned()
                .or_else(|| self.set.inputs.iter().find(|i| &i.key == k).map(|i| i.default.clone()))
                .unwrap_or(Value::Str(String::new())),
            other => other.clone(),
        }
    }

    fn as_num(&self, v: Option<&Value>) -> f64 {
        match v.map(|v| self.resolve(v)) {
            Some(Value::Num(n) | Value::Pct(n) | Value::Dur(n)) => n,
            Some(Value::Str(s)) => s.parse().unwrap_or(0.0),
            Some(Value::Bool(b)) => b as u8 as f64,
            _ => 0.0,
        }
    }

    fn as_text(&self, v: Option<&Value>) -> String {
        match v.map(|v| self.resolve(v)) {
            Some(Value::Str(s) | Value::List(s)) => s,
            Some(Value::Num(n) | Value::Pct(n) | Value::Dur(n)) => n.to_string(),
            Some(Value::Bool(b)) => b.to_string(),
            _ => String::new(),
        }
    }

    fn list_items(&self, v: Option<&Value>) -> Vec<String> {
        match v.map(|v| self.resolve(v)) {
            Some(Value::List(name)) => self.set.lists.iter().find(|l| l.name == name).map(|l| l.items.clone()).unwrap_or_default(),
            // A `words` input stored by the dashboard as text: comma or newline separated.
            Some(Value::Str(s)) => s.split([',', '\n']).map(|w| w.trim().to_string()).filter(|w| !w.is_empty()).collect(),
            _ => Vec::new(),
        }
    }

    fn fact(&self, c: &Condition, f: &dyn Facts) -> Fact {
        let a0 = c.args.first();
        let a1 = c.args.get(1);
        let text = f.message_content();
        match c.field.as_str() {
            "message.content" => Fact::Text(text.to_string()),
            "message.length" => Fact::Num(text.chars().count() as f64),
            "message.words" => Fact::Num(text.split_whitespace().count() as f64),
            "message.lines" => Fact::Num(text.split('\n').count() as f64),
            "message.caps_ratio" => Fact::Num(caps_ratio(text)),
            "message.emoji_count" => Fact::Num(emoji_count(text) as f64),
            "message.mention_count" => Fact::Num(mention_count(text) as f64),
            "message.link_count" => Fact::Num(link_count(text) as f64),
            "message.invites" => Fact::Num(invite_count(text) as f64),
            "message.attachments" => Fact::Num(f.attachments() as f64),
            "message.has_image" => Fact::Bool(f.has_image()),
            "message.is_reply" => Fact::Bool(f.is_reply()),
            "message.matches" => Fact::Bool(f.matches(&self.as_text(a0))),
            "message.any_word" => Fact::Bool(f.any_word(&self.list_items(a0))),
            "member.account_age" => Fact::Num(f.account_age_secs()),
            "member.joined" => Fact::Num(f.joined_secs()),
            "member.level" => Fact::Num(f.level()),
            "member.warnings" => Fact::Num(f.warnings()),
            "member.is_booster" => Fact::Bool(f.is_booster()),
            "member.has_role" => Fact::Bool(f.has_role(&self.as_text(a0))),
            "member.name" => Fact::Text(f.member_name().to_string()),
            "member.messages" => Fact::Num(f.member_messages(self.as_num(a0))),
            "member.same_message" => Fact::Num(f.same_message(self.as_num(a0))),
            "member.strikes" => Fact::Num(f.strikes(&self.as_text(a0), self.as_num(a1))),
            "channel.in" => Fact::Bool(f.in_channel(&self.as_text(a0))),
            "channel.messages" => Fact::Num(f.channel_messages(self.as_num(a0))),
            "server.joins" => Fact::Num(f.server_joins(self.as_num(a0))),
            _ => Fact::Bool(false),
        }
    }

    pub fn condition(&self, c: &Condition, f: &dyn Facts) -> bool {
        let ok = match (self.fact(c, f), c.op) {
            (Fact::Bool(b), Op::Is) => b,
            (Fact::Num(a), op) => {
                let w = self.as_num(c.value.as_ref());
                match op {
                    Op::Gt => a > w,
                    Op::Ge => a >= w,
                    Op::Lt => a < w,
                    Op::Le => a <= w,
                    Op::Eq => (a - w).abs() < f64::EPSILON,
                    Op::Ne => (a - w).abs() >= f64::EPSILON,
                    _ => false,
                }
            }
            (Fact::Text(a), op) => {
                let a = a.to_lowercase();
                let w = self.as_text(c.value.as_ref()).to_lowercase();
                match op {
                    Op::Contains => a.contains(&w),
                    Op::StartsWith => a.starts_with(&w),
                    Op::EndsWith => a.ends_with(&w),
                    Op::Eq => a == w,
                    Op::Ne => a != w,
                    _ => false,
                }
            }
            _ => false,
        };
        ok != c.not
    }

    fn resolve_actions(&self, list: &[Action]) -> Vec<ResolvedAction> {
        list.iter().map(|a| ResolvedAction { kind: a.kind, args: a.args.iter().map(|v| v.as_ref().map(|v| self.resolve(v))).collect() }).collect()
    }

    /// The rules for this event that fire, with their actions (escalation branch already chosen).
    pub fn run(&self, when: When, f: &dyn Facts) -> Vec<Outcome> {
        let mut out = Vec::new();
        for r in self.set.rules.iter().filter(|r| r.when == when) {
            let fired = r.conditions.is_empty() || match r.join {
                Join::And => r.conditions.iter().all(|c| self.condition(c, f)),
                Join::Or => r.conditions.iter().any(|c| self.condition(c, f)),
            };
            if !fired {
                continue;
            }
            let mut actions = self.resolve_actions(&r.actions);
            if let Some(e) = &r.escalate {
                let branch = if self.condition(&e.condition, f) { &e.then } else { &e.otherwise };
                actions.extend(self.resolve_actions(branch));
            }
            out.push(Outcome { rule: r.name.clone(), actions });
        }
        out
    }
}
