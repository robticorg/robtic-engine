//! The evaluator: runs a checked plugin for one event (`robtic_rules.md` §21).
//!
//! It is pure. The engine (or the test bench) hands it a [`World`]: the clock, the server, the members it may read,
//! their stored values. The evaluator runs every matching rule in file order and returns an [`Outcome`]: the
//! actions to perform ([`Effect`]) and the storage to write. Nothing is done while it runs, so a rule that fails
//! half-way (its work budget, a division by zero) leaves nothing behind: its writes and actions are dropped and the
//! run log says why. Later rules see what earlier rules changed.

use crate::ast::*;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::collections::{BTreeMap, HashMap};

pub type Id = String;

/// A value while a plugin runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "lowercase")]
pub enum Value {
    /// Not filled in / never stored / not given.
    Empty,
    Number(f64),
    /// 0–100.
    Percent(f64),
    /// Seconds.
    Duration(f64),
    /// Unix seconds.
    Time(f64),
    /// Whole UTC days since 1970-01-01.
    Date(i64),
    Text(String),
    Bool(bool),
    Color(String),
    /// A Unicode emoji, or a custom emoji's name.
    Emoji(String),
    /// An uploaded picture's URL.
    Image(String),
    Role(Id),
    Channel(Id),
    Member(Id),
    List(Vec<Value>),
    Table(Vec<BTreeMap<String, Value>>),
    /// `message`, `server`, `input`, `list`, `option`, `answer`: only ever followed by a field.
    #[serde(skip)]
    Ref(Ref),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ref {
    Message,
    Server,
    Inputs,
    Lists,
    Options,
    Answers,
    Row,
}

impl Value {
    pub fn is_empty(&self) -> bool {
        match self {
            Value::Empty => true,
            Value::Text(s) | Value::Image(s) | Value::Role(s) | Value::Channel(s) | Value::Member(s) => s.is_empty(),
            Value::List(l) => l.is_empty(),
            _ => false,
        }
    }
    fn num(&self) -> Option<f64> {
        match self {
            Value::Number(n) | Value::Percent(n) | Value::Duration(n) | Value::Time(n) => Some(*n),
            Value::Date(d) => Some(*d as f64),
            _ => None,
        }
    }
    fn truthy(&self) -> bool {
        matches!(self, Value::Bool(true))
    }

    /// Plain JSON, for storage (read back with [`Value::from_json`] and the declared type).
    pub fn to_json(&self) -> Json {
        match self {
            Value::Empty | Value::Ref(_) => Json::Null,
            Value::Number(n) | Value::Percent(n) | Value::Duration(n) | Value::Time(n) => serde_json::json!(n),
            Value::Date(d) => serde_json::json!(d),
            Value::Bool(b) => Json::Bool(*b),
            Value::Text(s) | Value::Color(s) | Value::Emoji(s) | Value::Image(s) | Value::Role(s) | Value::Channel(s) | Value::Member(s) => Json::String(s.clone()),
            Value::List(l) => Json::Array(l.iter().map(Value::to_json).collect()),
            Value::Table(rows) => Json::Array(rows.iter().map(|r| Json::Object(r.iter().map(|(k, v)| (k.clone(), v.to_json())).collect())).collect()),
        }
    }

    /// JSON as the declared type (`number`, `text`, `duration`, `role`, `channels`…). Anything that doesn't fit is empty.
    pub fn from_json(j: &Json, ty: &str) -> Value {
        if j.is_null() {
            return Value::Empty;
        }
        let s = || j.as_str().map(str::to_string);
        let n = || j.as_f64();
        let list = |t: &str| match j.as_array() {
            Some(a) => Value::List(a.iter().map(|x| Value::from_json(x, t)).filter(|v| !v.is_empty()).collect()),
            None => Value::Empty,
        };
        let v = match ty {
            "number" => n().map(Value::Number),
            "percent" => n().map(Value::Percent),
            "duration" => n().map(Value::Duration),
            "time" => n().map(Value::Time),
            "date" => n().map(|d| Value::Date(d as i64)),
            "bool" => j.as_bool().map(Value::Bool),
            "text" | "long_text" => s().map(Value::Text),
            "color" => s().map(Value::Color),
            "emoji" => s().map(Value::Emoji),
            "image" => s().map(Value::Image),
            "role" => s().map(Value::Role),
            "channel" => s().map(Value::Channel),
            "member" => s().map(Value::Member),
            "roles" => return list("role"),
            "channels" => return list("channel"),
            "words" => return list("text"),
            _ => None,
        };
        v.unwrap_or(Value::Empty)
    }
}

// ── what the evaluator reads ──────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MemberInfo {
    pub id: Id,
    pub name: String,
    /// Their picture's link.
    pub avatar: String,
    pub is_bot: bool,
    pub is_admin: bool,
    pub is_booster: bool,
    pub timed_out: bool,
    pub was_timed_out: bool,
    /// The server ID of the tag they wear ("" for none).
    pub tag: String,
    pub tag_before: String,
    /// Unix seconds.
    pub created_at: f64,
    pub joined_at: f64,
    pub roles: Vec<Id>,
    pub level: f64,
    pub warnings: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelInfo {
    pub id: Id,
    pub name: String,
    pub is_nsfw: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerInfo {
    pub id: Id,
    pub name: String,
    pub member_count: f64,
    pub boosts: f64,
    pub boost_level: f64,
    pub raid_mode: bool,
    /// `en` or `ar`: which side of bilingual text is used.
    pub language: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MessageInfo {
    pub id: Id,
    pub content: String,
    pub has_image: bool,
    pub is_reply: bool,
    pub is_forwarded: bool,
    pub attachments: u32,
    /// Members mentioned (Discord counts them; the text alone can't tell a mention of a left member).
    pub mentions: u32,
    pub role_mentions: u32,
}

/// The event that started the run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EventData {
    /// `message`, `command`, `timer`…
    pub kind: String,
    /// The command, button, select, form or timer name.
    pub name: Option<String>,
    pub member: Option<Id>,
    pub channel: Option<Id>,
    pub message: Option<MessageInfo>,
    pub options: BTreeMap<String, Value>,
    pub answers: BTreeMap<String, Value>,
    /// The table row of a `row_added` / `row_edited` / `row_removed` event (the row as it was, for a removal).
    pub row: BTreeMap<String, Value>,
    pub value: Option<String>,
    pub emoji: Option<String>,
    pub minutes: Option<f64>,
}

/// A count in a recent window, kept by the engine.
#[derive(Debug, Clone, PartialEq)]
pub enum Counter<'a> {
    MemberMessages { member: &'a str, secs: f64 },
    ChannelMessages { channel: &'a str, secs: f64 },
    ServerJoins { secs: f64 },
    Strikes { member: &'a str, name: &'a str, secs: f64 },
}

/// Everything a run may read. The engine answers from what it fetched for the event (and its caches); the test
/// bench from a pretend server.
pub trait World {
    /// Unix seconds.
    fn now(&self) -> f64;
    fn server(&self) -> ServerInfo;
    fn member(&self, id: &str) -> Option<MemberInfo>;
    fn channel(&self, id: &str) -> Option<ChannelInfo>;
    /// This plugin's stored values for a member, as saved (JSON per key).
    fn member_store(&self, id: &str) -> BTreeMap<String, Json>;
    fn server_store(&self) -> BTreeMap<String, Json>;
    /// This plugin's stored values for one table row (`store row.…`), by the row's id.
    fn row_store(&self, _row: &str) -> BTreeMap<String, Json> {
        BTreeMap::new()
    }
    /// The highest `n` members by a stored number, best first.
    fn top(&self, key: &str, n: usize) -> Vec<(Id, f64)>;
    fn count(&self, c: Counter<'_>) -> f64;
    /// Seeds `random` / `choose`.
    fn seed(&self) -> u64 {
        self.now() as u64
    }
}

/// The server's settings for the plugin's inputs, by input name.
pub type Settings = BTreeMap<String, Value>;

/// Settings saved by the dashboard (JSON per input) as values, by each input's type.
pub fn settings_from_json(p: &Plugin, saved: &serde_json::Map<String, Json>) -> Settings {
    let mut out = Settings::new();
    for i in &p.inputs {
        let Some(j) = saved.get(&i.name) else { continue };
        let v = if i.ty == "table" {
            match j.as_array() {
                Some(rows) => Value::Table(
                    rows.iter()
                        .filter_map(|r| r.as_object())
                        .map(|r| {
                            let mut row: BTreeMap<String, Value> = i.columns.iter().map(|c| (c.name.clone(), r.get(&c.name).map(|x| Value::from_json(x, &c.ty)).unwrap_or(Value::Empty))).collect();
                            // The row's id (set by the dashboard): how added, edited and removed rows are told apart.
                            if let Some(id) = r.get(ROW_ID).and_then(Json::as_str) {
                                row.insert(ROW_ID.into(), Value::Text(id.to_string()));
                            }
                            row
                        })
                        .collect(),
                ),
                None => Value::Empty,
            }
        } else {
            Value::from_json(j, &i.ty)
        };
        out.insert(i.name.clone(), v);
    }
    out
}

/// The "member" of a server timer (`start timer "x" after 30m for server`).
pub const SERVER_TIMER: &str = "server";

/// The hidden key holding a table row's id in saved settings.
pub const ROW_ID: &str = "_id";

/// Required inputs the server hasn't filled: the plugin can't be switched on until this is empty.
pub fn missing_required(p: &Plugin, settings: &Settings) -> Vec<String> {
    p.inputs.iter().filter(|i| i.required && i.default.is_none() && settings.get(&i.name).is_none_or(Value::is_empty)).map(|i| i.name.clone()).collect()
}

// ── what the evaluator returns ────────────────────────────────────────────────────────────────────

/// A message to post, as the plugin built it. `style` is `text`, `embed` or `components`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OutMessage {
    pub style: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub footer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub buttons: Vec<OutButton>,
}

impl OutMessage {
    /// All the words in it, for `expect … contains`.
    pub fn all_text(&self) -> String {
        let mut s: Vec<&str> = [&self.content, &self.title, &self.text, &self.footer].into_iter().flatten().map(String::as_str).collect();
        s.extend(self.buttons.iter().map(|b| b.label.as_str()));
        s.join("\n")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutButton {
    pub id: String,
    pub label: String,
    pub style: String,
    /// The table row it was posted for (clicking it brings `row`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row: Option<String>,
}

/// Where `send … as <store>` keeps its message, and the message kept there now (to edit instead of posting again).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Keep {
    /// `member`, `server` or `row`.
    pub scope: String,
    /// The member's or row's id ("" for the server).
    pub owner: String,
    pub key: String,
    /// `"<channel id>/<message id>"`, when one is kept.
    pub existing: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutField {
    pub name: String,
    pub label: String,
    pub kind: String,
    pub required: bool,
}

/// One thing to do. The engine performs them in order once the run is over.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Effect {
    Reply { message: OutMessage, private: bool, delete_after: Option<f64> },
    Send {
        channel: Id,
        message: OutMessage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        keep: Option<Keep>,
    },
    /// Replaces the message whose button or menu was used.
    Update { message: OutMessage },
    /// A message the plugin posted and kept (`delete row.post`), `"<channel id>/<message id>"`.
    DeleteMessage { reference: String },
    Dm { member: Id, message: OutMessage },
    React { emoji: String },
    GiveRole { member: Id, role: Id, for_secs: Option<f64> },
    TakeRole { member: Id, role: Id },
    GivePoints { member: Id, amount: f64, reason: Option<String> },
    StartTimer { name: String, member: Id, after: f64 },
    StopTimer { name: String, member: Id },
    ShowForm { id: String, title: String, fields: Vec<OutField> },
    Delete,
    Warn { member: Id, reason: Option<String> },
    Mute { member: Id, secs: f64, reason: Option<String> },
    Timeout { member: Id, secs: f64, reason: Option<String> },
    Jail { member: Id, reason: Option<String> },
    Alert { reason: Option<String> },
    Strike { member: Id, name: String },
    Slowmode { channel: Id, delay: f64, for_secs: f64 },
    Lock { channel: Id, for_secs: f64 },
}

impl Effect {
    /// The word tests use: `expect reply`, `expect send`, `expect dm`, `expect reaction`, `expect role`.
    pub fn test_word(&self) -> &'static str {
        match self {
            Effect::Reply { .. } => "reply",
            Effect::Update { .. } => "update",
            Effect::Send { keep: Some(Keep { existing: Some(_), .. }), .. } => "edit",
            Effect::Send { .. } => "send",
            Effect::Dm { .. } => "dm",
            Effect::React { .. } => "reaction",
            Effect::GiveRole { .. } | Effect::TakeRole { .. } => "role",
            Effect::GivePoints { .. } => "points",
            Effect::StartTimer { .. } | Effect::StopTimer { .. } => "timer",
            Effect::ShowForm { .. } => "form",
            _ => "moderation",
        }
    }
    pub fn message(&self) -> Option<&OutMessage> {
        match self {
            Effect::Reply { message, .. } | Effect::Send { message, .. } | Effect::Dm { message, .. } | Effect::Update { message } => Some(message),
            _ => None,
        }
    }
}

/// What to change in one member's stored values. `clear` first forgets everything, then `set` applies.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MemberWrite {
    pub clear: bool,
    /// `null` = back to the default.
    pub set: BTreeMap<String, Json>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogLine {
    pub rule: String,
    /// `ran`, `failed` or `log` (a `log` action's text).
    pub status: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Outcome {
    pub effects: Vec<Effect>,
    pub member_writes: BTreeMap<Id, MemberWrite>,
    pub server_writes: BTreeMap<String, Json>,
    /// `store row.…` values, by row id.
    #[serde(default)]
    pub row_writes: BTreeMap<Id, MemberWrite>,
    pub log: Vec<LogLine>,
    /// Work done, for the run log.
    pub steps: usize,
}

/// Work one event may do across all its rules.
pub const BUDGET: usize = 20_000;

/// Runs every rule of `p` that `event` starts.
pub fn run(p: &Plugin, settings: &Settings, world: &dyn World, event: &EventData) -> Outcome {
    let mut r = Run::new(p, settings, world);
    for rule in &p.rules {
        if !r.matches(rule, event) {
            continue;
        }
        r.rule(rule, event);
    }
    r.finish()
}

/// Evaluates one expression as a rule for `event` would see it (tests use it for `expect` and `given`).
pub fn eval_expr(p: &Plugin, settings: &Settings, world: &dyn World, event: &EventData, lets: &HashMap<String, Value>, e: &Expr) -> Result<Value, String> {
    let mut r = Run::new(p, settings, world);
    let mut ctx = Ctx { event, lets: lets.clone(), top_row: None, checks: vec![] };
    r.expr(e, &mut ctx).map_err(|f| f.0)
}

// ── the run ───────────────────────────────────────────────────────────────────────────────────────

struct Fail(String);
type R<T> = Result<T, Fail>;

#[derive(Debug, Clone, Default)]
struct MemberOverlay {
    cleared: bool,
    vals: BTreeMap<String, Value>,
}

#[derive(Clone)]
struct State {
    members: BTreeMap<Id, MemberOverlay>,
    server: BTreeMap<String, Value>,
    rows: BTreeMap<Id, MemberOverlay>,
    effects: Vec<Effect>,
}

struct Ctx<'e> {
    event: &'e EventData,
    lets: HashMap<String, Value>,
    /// In a `top(…) as "…"` line: rank, name, mention, value.
    top_row: Option<(f64, String, String, f64)>,
    checks: Vec<String>,
}

struct Run<'a> {
    p: &'a Plugin,
    settings: &'a Settings,
    w: &'a dyn World,
    now: f64,
    ar: bool,
    st: State,
    log: Vec<LogLine>,
    steps: usize,
    rng: u64,
    regex: HashMap<String, regex::Regex>,
}

impl<'a> Run<'a> {
    fn new(p: &'a Plugin, settings: &'a Settings, w: &'a dyn World) -> Self {
        let ar = w.server().language == "ar";
        Run {
            p,
            settings,
            w,
            now: w.now(),
            ar,
            st: State { members: BTreeMap::new(), server: BTreeMap::new(), rows: BTreeMap::new(), effects: vec![] },
            log: vec![],
            steps: 0,
            rng: w.seed() | 1,
            regex: HashMap::new(),
        }
    }

    fn finish(self) -> Outcome {
        let mut member_writes = BTreeMap::new();
        for (id, o) in self.st.members {
            let set = o.vals.into_iter().map(|(k, v)| (k, v.to_json())).collect();
            member_writes.insert(id, MemberWrite { clear: o.cleared, set });
        }
        let server_writes = self.st.server.into_iter().map(|(k, v)| (k, v.to_json())).collect();
        let row_writes = self.st.rows.into_iter().map(|(id, o)| (id, MemberWrite { clear: false, set: o.vals.into_iter().map(|(k, v)| (k, v.to_json())).collect() })).collect();
        Outcome { effects: self.st.effects, member_writes, server_writes, row_writes, log: self.log, steps: self.steps }
    }

    fn matches(&mut self, rule: &Rule, ev: &EventData) -> bool {
        let w = &rule.when;
        if w.kind != ev.kind {
            return false;
        }
        if w.arg.is_some() && w.arg != ev.name {
            return false;
        }
        let Some(f) = &w.filter else { return true };
        let mut ctx = Ctx { event: ev, lets: HashMap::new(), top_row: None, checks: vec![] };
        let Some(here) = &ev.channel else { return false };
        match self.expr(f, &mut ctx) {
            Ok(Value::Channel(c)) => &c == here,
            Ok(Value::List(l)) => l.iter().any(|v| matches!(v, Value::Channel(c) if c == here)),
            // An empty channel filter: the rule waits until the server picks the channels.
            _ => false,
        }
    }

    fn rule(&mut self, rule: &Rule, ev: &EventData) {
        let saved = self.st.clone();
        let log_len = self.log.len();
        let mut ctx = Ctx { event: ev, lets: HashMap::new(), top_row: None, checks: vec![] };
        let res = (|| -> R<bool> {
            if let Some(c) = &rule.conditions {
                if !self.expr(c, &mut ctx)?.truthy() {
                    return Ok(false);
                }
            }
            self.stmts(&rule.then, &mut ctx)?;
            Ok(true)
        })();
        match res {
            Ok(true) => self.log.push(LogLine { rule: rule.name.clone(), status: "ran".into(), text: String::new() }),
            Ok(false) => {}
            Err(Fail(why)) => {
                self.st = saved;
                self.log.truncate(log_len);
                self.log.push(LogLine { rule: rule.name.clone(), status: "failed".into(), text: why });
            }
        }
    }

    fn step(&mut self) -> R<()> {
        self.steps += 1;
        if self.steps > BUDGET {
            return Err(Fail("This event did more work than a plugin may do at once.".into()));
        }
        Ok(())
    }

    // ── statements ────────────────────────────────────────────────────────────────────────────────

    fn stmts(&mut self, list: &[Stmt], ctx: &mut Ctx) -> R<()> {
        for s in list {
            self.stmt(s, ctx)?;
        }
        Ok(())
    }

    fn stmt(&mut self, s: &Stmt, ctx: &mut Ctx) -> R<()> {
        self.step()?;
        match s {
            Stmt::Let { name, value, .. } => {
                let v = self.expr(value, ctx)?;
                ctx.lets.insert(name.clone(), v);
            }
            Stmt::Set { target, value, .. } => {
                let v = self.expr(value, ctx)?;
                let (scope, who, key) = self.store_target(target, ctx)?;
                self.write(scope, who, key, v);
            }
            Stmt::Clear { target, .. } => {
                if let Ok((scope, who, key)) = self.store_target(target, ctx) {
                    self.write(scope, who, key, Value::Empty);
                } else if let Value::Member(id) = self.expr(target, ctx)? {
                    self.st.members.insert(id, MemberOverlay { cleared: true, vals: BTreeMap::new() });
                }
            }
            Stmt::If { cond, then, otherwise, .. } => {
                if self.expr(cond, ctx)?.truthy() {
                    self.stmts(then, ctx)?;
                } else {
                    self.stmts(otherwise, ctx)?;
                }
            }
            Stmt::Action(a) => self.action(a, ctx)?,
        }
        Ok(())
    }

    /// `member.x` / `option.user.x` / `server.x`, where x is stored.
    fn store_target(&mut self, e: &Expr, ctx: &mut Ctx) -> R<(Scope, Option<Id>, String)> {
        let ExprKind::Field { base, name } = &e.kind else { return Err(Fail("`set` changes a stored value.".into())) };
        let decl = |scope| self.p.stores.iter().any(|s| s.scope == scope && &s.name == name);
        match self.expr(base, ctx)? {
            Value::Member(id) if decl(Scope::Member) => Ok((Scope::Member, Some(id), name.clone())),
            Value::Ref(Ref::Server) if decl(Scope::Server) => Ok((Scope::Server, None, name.clone())),
            Value::Ref(Ref::Row) if decl(Scope::Row) => match ctx.event.row.get(ROW_ID) {
                Some(Value::Text(id)) if !id.is_empty() => Ok((Scope::Row, Some(id.clone()), name.clone())),
                _ => Err(Fail(format!("This row has no id, so `row.{name}` can't be kept."))),
            },
            Value::Empty => Err(Fail(format!("There's no member to store `{name}` for."))),
            _ => Err(Fail(format!("`{name}` isn't stored."))),
        }
    }

    fn write(&mut self, scope: Scope, who: Option<Id>, key: String, v: Value) {
        match scope {
            Scope::Member => {
                self.st.members.entry(who.unwrap_or_default()).or_default().vals.insert(key, v);
            }
            Scope::Server => {
                self.st.server.insert(key, v);
            }
            Scope::Row => {
                self.st.rows.entry(who.unwrap_or_default()).or_default().vals.insert(key, v);
            }
        }
    }

    fn store_decl(&self, scope: Scope, key: &str) -> Option<&'a Store> {
        self.p.stores.iter().find(|s| s.scope == scope && s.name == key)
    }

    fn read_store(&mut self, scope: Scope, who: Option<&str>, key: &str, ctx: &mut Ctx) -> R<Value> {
        let Some(decl) = self.store_decl(scope, key) else { return Ok(Value::Empty) };
        let current = match scope {
            Scope::Member => {
                let id = who.unwrap_or_default();
                match self.st.members.get(id) {
                    Some(o) if o.vals.contains_key(key) => Some(o.vals[key].clone()),
                    Some(o) if o.cleared => None,
                    _ => self.w.member_store(id).get(key).map(|j| Value::from_json(j, &decl.ty)),
                }
            }
            Scope::Server => match self.st.server.get(key) {
                Some(v) => Some(v.clone()),
                None => self.w.server_store().get(key).map(|j| Value::from_json(j, &decl.ty)),
            },
            Scope::Row => {
                let id = who.unwrap_or_default();
                match self.st.rows.get(id).and_then(|o| o.vals.get(key)) {
                    Some(v) => Some(v.clone()),
                    None => self.w.row_store(id).get(key).map(|j| Value::from_json(j, &decl.ty)),
                }
            }
        };
        match current {
            Some(v) if !matches!(v, Value::Empty) => Ok(v),
            _ => match &decl.default {
                Some(d) => self.expr(d, ctx),
                None => Ok(Value::Empty),
            },
        }
    }

    // ── actions ───────────────────────────────────────────────────────────────────────────────────

    fn event_member(&self, ctx: &Ctx) -> Option<Id> {
        ctx.event.member.clone()
    }

    /// The `to` / `from` / `for` member, or the event's. `None`: nobody to act on, so the action is skipped.
    fn target_member(&mut self, a: &Action, ctx: &mut Ctx) -> R<Option<Id>> {
        match &a.target {
            Some(t) => Ok(match self.expr(t, ctx)? {
                Value::Member(id) if !id.is_empty() => Some(id),
                _ => None,
            }),
            None => Ok(self.event_member(ctx)),
        }
    }

    /// Whose timer: a member's, or the server's (`for server`).
    fn timer_owner(&mut self, a: &Action, ctx: &mut Ctx) -> R<Option<Id>> {
        if let Some(t) = &a.target {
            if let Value::Ref(Ref::Server) = self.expr(t, ctx)? {
                return Ok(Some(SERVER_TIMER.to_string()));
            }
        }
        self.target_member(a, ctx)
    }

    fn opt_text(&mut self, e: &Option<Expr>, ctx: &mut Ctx) -> R<Option<String>> {
        match e {
            Some(e) => {
                let v = self.expr(e, ctx)?;
                Ok(if v.is_empty() { None } else { Some(self.show(&v)) })
            }
            None => Ok(None),
        }
    }

    fn opt_secs(&mut self, e: &Option<Expr>, ctx: &mut Ctx) -> R<Option<f64>> {
        match e {
            Some(e) => Ok(match self.expr(e, ctx)? {
                Value::Duration(s) => Some(s.clamp(0.0, 30.0 * 86400.0)),
                _ => None,
            }),
            None => Ok(None),
        }
    }

    fn here(&self, ctx: &Ctx) -> Option<Id> {
        ctx.event.channel.clone()
    }

    fn action(&mut self, a: &Action, ctx: &mut Ctx) -> R<()> {
        let push = |r: &mut Self, e: Effect| r.st.effects.push(e);
        match a.kind.as_str() {
            "update" => {
                let message = self.out_message(a, ctx)?;
                push(self, Effect::Update { message });
            }
            "reply" => {
                let message = self.out_message(a, ctx)?;
                let delete_after = self.opt_secs(&a.duration, ctx)?;
                push(self, Effect::Reply { message, private: a.private, delete_after });
            }
            "send" => {
                let channel = match &a.target {
                    Some(t) => match self.expr(t, ctx)? {
                        Value::Channel(c) if !c.is_empty() => Some(c),
                        _ => None,
                    },
                    None => self.here(ctx),
                };
                // Sending to a channel that isn't picked does nothing (§7).
                if let Some(channel) = channel {
                    let message = self.out_message(a, ctx)?;
                    // `as row.post`: where the message is kept, and the one kept there now (edited instead).
                    let keep = match &a.value {
                        Some(v) => {
                            let (scope, owner, key) = self.store_target(v, ctx)?;
                            let existing = match self.read_store(scope, owner.as_deref(), &key, ctx)? {
                                Value::Text(r) if r.contains('/') => Some(r),
                                _ => None,
                            };
                            let scope = match scope {
                                Scope::Member => "member",
                                Scope::Server => "server",
                                Scope::Row => "row",
                            };
                            Some(Keep { scope: scope.into(), owner: owner.unwrap_or_default(), key, existing })
                        }
                        None => None,
                    };
                    push(self, Effect::Send { channel, message, keep });
                }
            }
            "dm" => {
                if let Some(member) = self.target_member(a, ctx)? {
                    let message = self.out_message(a, ctx)?;
                    push(self, Effect::Dm { member, message });
                }
            }
            "react" => {
                let v = match &a.value {
                    Some(e) => self.expr(e, ctx)?,
                    None => Value::Empty,
                };
                if let Value::Emoji(e) | Value::Text(e) = v {
                    if !e.is_empty() {
                        push(self, Effect::React { emoji: emoji_char(&e) });
                    }
                }
            }
            "give_role" | "take_role" => {
                let role = match &a.value {
                    Some(e) => self.expr(e, ctx)?,
                    None => Value::Empty,
                };
                let Value::Role(role) = role else { return Ok(()) };
                let Some(member) = self.target_member(a, ctx)? else { return Ok(()) };
                if a.kind == "give_role" {
                    let for_secs = self.opt_secs(&a.duration, ctx)?;
                    push(self, Effect::GiveRole { member, role, for_secs });
                } else {
                    push(self, Effect::TakeRole { member, role });
                }
            }
            "tier_roles" => self.tier_roles(a, ctx)?,
            "give_points" => {
                let amount = match &a.value {
                    Some(e) => self.expr(e, ctx)?.num().unwrap_or(0.0),
                    None => 0.0,
                };
                let reason = self.opt_text(&a.extra, ctx)?;
                if let (Some(member), true) = (self.target_member(a, ctx)?, amount > 0.0) {
                    let amount = amount.round();
                    push(self, Effect::GivePoints { member, amount, reason });
                }
            }
            "start_timer" => {
                let after = self.opt_secs(&a.duration, ctx)?.unwrap_or(0.0);
                if let Some(member) = self.timer_owner(a, ctx)? {
                    push(self, Effect::StartTimer { name: a.name.clone().unwrap_or_default(), member, after });
                }
            }
            "stop_timer" => {
                if let Some(member) = self.timer_owner(a, ctx)? {
                    push(self, Effect::StopTimer { name: a.name.clone().unwrap_or_default(), member });
                }
            }
            "show_form" => {
                let id = a.name.clone().unwrap_or_default();
                let Some(f) = self.p.forms.iter().find(|f| f.id == id) else { return Ok(()) };
                let title = self.text_of(&f.title, ctx)?;
                let mut fields = vec![];
                for fl in &f.fields {
                    let label = self.text_of(&fl.label, ctx)?;
                    fields.push(OutField { name: fl.name.clone(), label, kind: fl.ty.clone(), required: fl.required });
                }
                push(self, Effect::ShowForm { id, title, fields });
            }
            "delete" => match &a.value {
                Some(v) => {
                    if let Value::Text(r) = self.expr(v, ctx)? {
                        if r.contains('/') {
                            push(self, Effect::DeleteMessage { reference: r });
                        }
                    }
                }
                None => push(self, Effect::Delete),
            },
            "warn" | "jail" => {
                let reason = self.opt_text(&a.value, ctx)?;
                if let Some(member) = self.event_member(ctx) {
                    push(self, if a.kind == "warn" { Effect::Warn { member, reason } } else { Effect::Jail { member, reason } });
                }
            }
            "mute" | "timeout" => {
                let secs = self.opt_secs(&a.duration, ctx)?.unwrap_or(0.0);
                let reason = self.opt_text(&a.value, ctx)?;
                if let (Some(member), true) = (self.event_member(ctx), secs > 0.0) {
                    push(self, if a.kind == "mute" { Effect::Mute { member, secs, reason } } else { Effect::Timeout { member, secs, reason } });
                }
            }
            "alert" => {
                let reason = self.opt_text(&a.value, ctx)?;
                push(self, Effect::Alert { reason });
            }
            "strike" => {
                if let Some(member) = self.event_member(ctx) {
                    push(self, Effect::Strike { member, name: a.name.clone().unwrap_or_default() });
                }
            }
            "slowmode" => {
                let delay = self.opt_secs(&a.duration, ctx)?.unwrap_or(0.0);
                let for_secs = self.opt_secs(&a.extra, ctx)?.unwrap_or(0.0);
                if let Some(channel) = self.here(ctx) {
                    push(self, Effect::Slowmode { channel, delay: delay.min(21600.0), for_secs });
                }
            }
            "lock" => {
                let for_secs = self.opt_secs(&a.duration, ctx)?.unwrap_or(0.0);
                if let Some(channel) = self.here(ctx) {
                    push(self, Effect::Lock { channel, for_secs });
                }
            }
            "log" => {
                let text = self.opt_text(&a.value, ctx)?.unwrap_or_default();
                self.log.push(LogLine { rule: String::new(), status: "log".into(), text });
            }
            other => return Err(Fail(format!("`{other}` isn't an action."))),
        }
        Ok(())
    }

    /// Gives the role of the highest row reached and takes the other rows' roles.
    fn tier_roles(&mut self, a: &Action, ctx: &mut Ctx) -> R<()> {
        let Some(Value::Table(rows)) = (match &a.value {
            Some(e) => Some(self.expr(e, ctx)?),
            None => None,
        }) else {
            return Ok(());
        };
        let Some(input) = self.p.inputs.iter().find(|i| i.ty == "table" && matches!(&a.value, Some(e) if field_name(e) == Some(i.name.as_str()))) else { return Ok(()) };
        let (Some(ncol), Some(rcol)) = (input.columns.iter().find(|c| c.ty == "number"), input.columns.iter().find(|c| c.ty == "role")) else { return Ok(()) };
        let at = match &a.extra {
            Some(e) => self.expr(e, ctx)?.num().unwrap_or(0.0),
            None => 0.0,
        };
        let Some(member) = self.target_member(a, ctx)? else { return Ok(()) };
        let has: Vec<Id> = self.w.member(&member).map(|m| m.roles).unwrap_or_default();
        let tiers: Vec<(f64, Id)> = rows
            .iter()
            .filter_map(|r| match (r.get(&ncol.name).and_then(Value::num), r.get(&rcol.name)) {
                (Some(n), Some(Value::Role(id))) if !id.is_empty() => Some((n, id.clone())),
                _ => None,
            })
            .collect();
        let best = tiers.iter().filter(|(n, _)| *n <= at).max_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, r)| r.clone());
        for (_, role) in &tiers {
            if Some(role) != best.as_ref() && has.contains(role) {
                self.st.effects.push(Effect::TakeRole { member: member.clone(), role: role.clone() });
            }
        }
        if let Some(role) = best {
            if !has.contains(&role) {
                self.st.effects.push(Effect::GiveRole { member, role, for_secs: None });
            }
        }
        Ok(())
    }

    fn out_message(&mut self, a: &Action, ctx: &mut Ctx) -> R<OutMessage> {
        let mut m = OutMessage::default();
        match &a.message {
            None => m.style = "text".into(),
            Some(Message::Text { text }) => {
                m.style = "text".into();
                m.content = Some(self.text_of(text, ctx)?);
            }
            Some(Message::Embed { fields }) | Some(Message::Components { fields }) => {
                m.style = if matches!(a.message, Some(Message::Embed { .. })) { "embed" } else { "components" }.into();
                for f in fields {
                    let v = self.expr(&f.value, ctx)?;
                    if v.is_empty() {
                        continue;
                    }
                    let s = self.show(&v);
                    match f.name.as_str() {
                        "title" => m.title = Some(s),
                        "text" => m.text = Some(s),
                        "footer" => m.footer = Some(s),
                        "color" => m.color = Some(s),
                        "image" => m.image = Some(s),
                        "thumbnail" => m.thumbnail = Some(s),
                        _ => {}
                    }
                }
            }
        }
        for b in &a.buttons {
            let label = self.text_of(&b.label, ctx)?;
            // Posted for a table row: clicking it brings that row.
            let row = match ctx.event.row.get(ROW_ID) {
                Some(Value::Text(id)) if !id.is_empty() => Some(id.clone()),
                _ => None,
            };
            m.buttons.push(OutButton { id: b.id.clone(), label, style: b.style.clone().unwrap_or_else(|| "secondary".into()), row });
        }
        Ok(m)
    }

    fn text_of(&mut self, e: &Expr, ctx: &mut Ctx) -> R<String> {
        let v = self.expr(e, ctx)?;
        Ok(self.show(&v))
    }

    // ── expressions ───────────────────────────────────────────────────────────────────────────────

    fn expr(&mut self, e: &Expr, ctx: &mut Ctx) -> R<Value> {
        self.step()?;
        Ok(match &e.kind {
            ExprKind::Number { v } => Value::Number(*v),
            ExprKind::Percent { v } => Value::Percent(*v),
            ExprKind::Duration { v } => Value::Duration(*v),
            ExprKind::Bool { v } => Value::Bool(*v),
            ExprKind::Color { v } => Value::Color(v.clone()),
            ExprKind::Emoji { v } => Value::Emoji(emoji_char(v)),
            ExprKind::Now => Value::Time(self.now),
            ExprKind::Today => Value::Date(day(self.now)),
            ExprKind::Yesterday => Value::Date(day(self.now) - 1),
            ExprKind::Here => ctx.event.channel.clone().map(Value::Channel).unwrap_or(Value::Empty),
            ExprKind::Text { parts } => Value::Text(self.parts(parts, ctx)?),
            ExprKind::Bilingual { en, ar } => self.expr(if self.ar { ar } else { en }, ctx)?,
            ExprKind::Entity { kind, name } => {
                let id = entity_id(kind, name);
                match kind.as_str() {
                    "member" => Value::Member(id),
                    "channel" => Value::Channel(id),
                    _ => Value::Role(id),
                }
            }
            ExprKind::Name { name } => self.name(name, ctx)?,
            ExprKind::Field { base, name } => {
                let b = self.expr(base, ctx)?;
                self.field(&b, name, ctx)?
            }
            ExprKind::Call { func, args } => self.call(func, args, ctx)?,
            ExprKind::List { items } => {
                let mut out = vec![];
                for i in items {
                    out.push(self.expr(i, ctx)?);
                }
                Value::List(out)
            }
            ExprKind::Neg { expr } => match self.expr(expr, ctx)? {
                Value::Number(n) => Value::Number(-n),
                Value::Percent(n) => Value::Percent(-n),
                Value::Duration(n) => Value::Duration(-n),
                _ => Value::Empty,
            },
            ExprKind::Not { expr } => Value::Bool(!self.expr(expr, ctx)?.truthy()),
            ExprKind::Group { expr } => self.expr(expr, ctx)?,
            ExprKind::IfElse { cond, then, otherwise } => {
                if self.expr(cond, ctx)?.truthy() {
                    self.expr(then, ctx)?
                } else {
                    self.expr(otherwise, ctx)?
                }
            }
            ExprKind::Top { field, count, line } => self.top(field, count, line, ctx)?,
            ExprKind::Binary { op, left, right } => self.binary(*op, left, right, ctx)?,
        })
    }

    fn parts(&mut self, parts: &[TextPart], ctx: &mut Ctx) -> R<String> {
        let mut s = String::new();
        for p in parts {
            match p {
                TextPart::Lit { v } => s.push_str(v),
                TextPart::Expr { e } => {
                    let v = self.expr(e, ctx)?;
                    s.push_str(&self.show(&v));
                }
            }
        }
        Ok(s)
    }

    fn name(&mut self, name: &str, ctx: &mut Ctx) -> R<Value> {
        if let Some(v) = ctx.lets.get(name) {
            return Ok(v.clone());
        }
        if let Some((rank, n, mention, value)) = &ctx.top_row {
            match name {
                "rank" => return Ok(Value::Number(*rank)),
                "value" => return Ok(Value::Number(*value)),
                "name" => return Ok(Value::Text(n.clone())),
                "mention" => return Ok(Value::Text(mention.clone())),
                _ => {}
            }
        }
        let ev = ctx.event;
        Ok(match name {
            "member" => ev.member.clone().map(Value::Member).unwrap_or(Value::Empty),
            "channel" => ev.channel.clone().map(Value::Channel).unwrap_or(Value::Empty),
            "message" => Value::Ref(Ref::Message),
            "server" => Value::Ref(Ref::Server),
            "input" => Value::Ref(Ref::Inputs),
            "list" => Value::Ref(Ref::Lists),
            "option" => Value::Ref(Ref::Options),
            "answer" => Value::Ref(Ref::Answers),
            "row" => Value::Ref(Ref::Row),
            "value" => ev.value.clone().map(Value::Text).unwrap_or(Value::Empty),
            "emoji" => ev.emoji.clone().map(Value::Emoji).unwrap_or(Value::Empty),
            "minutes" => ev.minutes.map(Value::Number).unwrap_or(Value::Empty),
            _ => match self.p.checks.iter().find(|c| c.name == name) {
                Some(c) => {
                    if ctx.checks.iter().any(|x| x == name) {
                        return Err(Fail(format!("The check `{name}` uses itself.")));
                    }
                    ctx.checks.push(name.to_string());
                    let v = self.expr(&c.expr, ctx);
                    ctx.checks.pop();
                    Value::Bool(v?.truthy())
                }
                None => Value::Empty,
            },
        })
    }

    fn member_info(&self, id: &str) -> MemberInfo {
        self.w.member(id).unwrap_or_else(|| MemberInfo { id: id.to_string(), name: id.to_string(), ..Default::default() })
    }

    fn field(&mut self, base: &Value, name: &str, ctx: &mut Ctx) -> R<Value> {
        Ok(match base {
            Value::Member(id) => {
                let m = self.member_info(id);
                match name {
                    "id" => Value::Text(m.id),
                    "name" => Value::Text(m.name),
                    "mention" => Value::Text(format!("<@{}>", m.id)),
                    "avatar" => if m.avatar.is_empty() { Value::Empty } else { Value::Image(m.avatar) },
                    "tag" => Value::Text(m.tag),
                    "tag_before" => Value::Text(m.tag_before),
                    "was_timed_out" => Value::Bool(m.was_timed_out),
                    "is_bot" => Value::Bool(m.is_bot),
                    "is_admin" => Value::Bool(m.is_admin),
                    "is_booster" => Value::Bool(m.is_booster),
                    "timed_out" => Value::Bool(m.timed_out),
                    "account_age" => Value::Duration((self.now - m.created_at).max(0.0)),
                    "joined" => Value::Duration((self.now - m.joined_at).max(0.0)),
                    "roles" => Value::List(m.roles.into_iter().map(Value::Role).collect()),
                    "level" => Value::Number(m.level),
                    "warnings" => Value::Number(m.warnings),
                    _ => {
                        let id = id.clone();
                        self.read_store(Scope::Member, Some(&id), name, ctx)?
                    }
                }
            }
            Value::Channel(id) => {
                let c = self.w.channel(id).unwrap_or_else(|| ChannelInfo { id: id.clone(), name: id.clone(), is_nsfw: false });
                match name {
                    "id" => Value::Text(c.id),
                    "name" => Value::Text(c.name),
                    "mention" => Value::Text(format!("<#{}>", c.id)),
                    "is_nsfw" => Value::Bool(c.is_nsfw),
                    _ => Value::Empty,
                }
            }
            Value::Ref(Ref::Server) => {
                let s = self.w.server();
                match name {
                    "id" => Value::Text(s.id),
                    "name" => Value::Text(s.name),
                    "member_count" => Value::Number(s.member_count),
                    "boosts" => Value::Number(s.boosts),
                    "boost_level" => Value::Number(s.boost_level),
                    "raid_mode" => Value::Bool(s.raid_mode),
                    _ => self.read_store(Scope::Server, None, name, ctx)?,
                }
            }
            Value::Ref(Ref::Message) => self.message_field(name, ctx),
            Value::Ref(Ref::Inputs) => self.input(name, ctx)?,
            Value::Ref(Ref::Lists) => match self.p.lists.iter().find(|l| l.name == name) {
                Some(l) => Value::List(l.items.iter().cloned().map(Value::Text).collect()),
                None => Value::Empty,
            },
            Value::Ref(Ref::Options) => ctx.event.options.get(name).cloned().unwrap_or(Value::Empty),
            Value::Ref(Ref::Answers) => ctx.event.answers.get(name).cloned().unwrap_or(Value::Empty),
            Value::Ref(Ref::Row) => match ctx.event.row.get(name) {
                Some(v) => v.clone(),
                None => match ctx.event.row.get(ROW_ID) {
                    Some(Value::Text(id)) if self.store_decl(Scope::Row, name).is_some() => {
                        let id = id.clone();
                        self.read_store(Scope::Row, Some(&id), name, ctx)?
                    }
                    _ => Value::Empty,
                },
            },
            Value::Table(rows) => Value::List(rows.iter().map(|r| r.get(name).cloned().unwrap_or(Value::Empty)).collect()),
            _ => Value::Empty,
        })
    }

    /// An input: the server's setting, else its default. Text the server wrote may hold `{member.mention}` and
    /// the like; it's filled here, exactly like text written in the plugin.
    fn input(&mut self, name: &str, ctx: &mut Ctx) -> R<Value> {
        let Some(i) = self.p.inputs.iter().find(|i| i.name == name) else { return Ok(Value::Empty) };
        match self.settings.get(name) {
            Some(Value::Text(t)) if i.ty == "text" && t.contains('{') => match crate::parser::text_parts(t, i.span, false) {
                Ok(parts) => Ok(Value::Text(self.parts(&parts, ctx)?)),
                Err(_) => Ok(Value::Text(t.clone())),
            },
            Some(v) if !v.is_empty() => Ok(v.clone()),
            _ => match &i.default {
                Some(d) => self.expr(d, ctx),
                None => Ok(if i.ty == "table" { Value::Table(vec![]) } else if matches!(i.ty.as_str(), "roles" | "channels" | "words") { Value::List(vec![]) } else { Value::Empty }),
            },
        }
    }

    fn message_field(&self, name: &str, ctx: &Ctx) -> Value {
        let Some(m) = &ctx.event.message else { return Value::Empty };
        let c = &m.content;
        let links = links_in(c);
        match name {
            "content" => Value::Text(c.clone()),
            "language" => Value::Text(language(c).into()),
            "length" => Value::Number(c.chars().count() as f64),
            "words" => Value::Number(c.split_whitespace().count() as f64),
            "lines" => Value::Number(if c.is_empty() { 0.0 } else { c.lines().count() as f64 }),
            "emoji_count" => Value::Number(emoji_count(c) as f64),
            "mention_count" => Value::Number(m.mentions.max(c.matches("<@").count() as u32 - c.matches("<@&").count() as u32) as f64),
            "role_mentions" => Value::Number(m.role_mentions.max(c.matches("<@&").count() as u32) as f64),
            "link_count" => Value::Number(links.len() as f64),
            "invites" => Value::Number(invites_in(c) as f64),
            "attachments" => Value::Number(m.attachments as f64),
            "caps_ratio" => {
                let letters: Vec<char> = c.chars().filter(|ch| ch.is_alphabetic() && (ch.is_uppercase() || ch.is_lowercase())).collect();
                let caps = letters.iter().filter(|ch| ch.is_uppercase()).count();
                Value::Percent(if letters.is_empty() { 0.0 } else { caps as f64 * 100.0 / letters.len() as f64 })
            }
            "links" => Value::List(links.into_iter().map(Value::Text).collect()),
            "has_image" => Value::Bool(m.has_image),
            "is_reply" => Value::Bool(m.is_reply),
            "is_forwarded" => Value::Bool(m.is_forwarded),
            _ => Value::Empty,
        }
    }

    fn top(&mut self, field: &Expr, count: &Expr, line: &[TextPart], ctx: &mut Ctx) -> R<Value> {
        let ExprKind::Field { name, .. } = &field.kind else { return Ok(Value::Empty) };
        let n = self.expr(count, ctx)?.num().unwrap_or(5.0).clamp(1.0, 25.0) as usize;
        let rows = self.w.top(name, n);
        if rows.is_empty() {
            return Ok(Value::Text(if self.ar { "لا أحد بعد.".into() } else { "Nobody yet.".into() }));
        }
        let mut lines = vec![];
        for (i, (id, value)) in rows.into_iter().enumerate() {
            let m = self.member_info(&id);
            let saved = ctx.top_row.replace(((i + 1) as f64, m.name, format!("<@{}>", m.id), value));
            let l = self.parts(line, ctx);
            ctx.top_row = saved;
            lines.push(l?);
        }
        Ok(Value::Text(lines.join("\n")))
    }

    fn call(&mut self, func: &Expr, args: &[Expr], ctx: &mut Ctx) -> R<Value> {
        let mut vals = vec![];
        if let ExprKind::Field { base, name } = &func.kind {
            let b = self.expr(base, ctx)?;
            for a in args {
                vals.push(self.expr(a, ctx)?);
            }
            let secs = vals.last().and_then(Value::num).unwrap_or(0.0);
            return Ok(match (&b, name.as_str()) {
                (Value::Member(id), "has_role") => {
                    let roles = self.member_info(id).roles;
                    Value::Bool(match vals.first() {
                        Some(Value::Role(r)) => roles.contains(r),
                        Some(Value::List(l)) => l.iter().any(|v| matches!(v, Value::Role(r) if roles.contains(r))),
                        _ => false,
                    })
                }
                (Value::Member(id), "messages") => Value::Number(self.w.count(Counter::MemberMessages { member: id, secs })),
                (Value::Member(id), "strikes") => {
                    let n = match vals.first() {
                        Some(Value::Text(t)) => t.clone(),
                        _ => String::new(),
                    };
                    Value::Number(self.w.count(Counter::Strikes { member: id, name: &n, secs }))
                }
                (Value::Channel(id), "messages") => Value::Number(self.w.count(Counter::ChannelMessages { channel: id, secs })),
                (Value::Ref(Ref::Server), "joins") => Value::Number(self.w.count(Counter::ServerJoins { secs })),
                (Value::Ref(Ref::Message), "matches") => {
                    let content = ctx.event.message.as_ref().map(|m| m.content.clone()).unwrap_or_default();
                    match vals.first() {
                        Some(Value::Text(p)) => Value::Bool(self.regex(p)?.is_match(&content)),
                        _ => Value::Bool(false),
                    }
                }
                _ => Value::Empty,
            });
        }
        let ExprKind::Name { name } = &func.kind else { return Ok(Value::Empty) };
        for a in args {
            vals.push(self.expr(a, ctx)?);
        }
        let get = |i: usize| vals.get(i).cloned().unwrap_or(Value::Empty);
        Ok(match name.as_str() {
            "max" | "min" => {
                let (a, b) = (get(0), get(1));
                match (a.num(), b.num()) {
                    (Some(x), Some(y)) => {
                        let pick = if name == "max" { x >= y } else { x <= y };
                        if pick {
                            a
                        } else {
                            b
                        }
                    }
                    (Some(_), None) => a,
                    (None, Some(_)) => b,
                    _ => Value::Empty,
                }
            }
            "round" => match get(0) {
                Value::Number(n) => Value::Number(n.round()),
                Value::Percent(n) => Value::Percent(n.round()),
                Value::Duration(n) => Value::Duration(n.round()),
                v => v,
            },
            "random" => {
                let (a, b) = (get(0).num().unwrap_or(0.0).round() as i64, get(1).num().unwrap_or(0.0).round() as i64);
                let (lo, hi) = (a.min(b), a.max(b));
                Value::Number((lo + (self.next_rand() % ((hi - lo + 1) as u64)) as i64) as f64)
            }
            "choose" => {
                if vals.is_empty() {
                    Value::Empty
                } else {
                    let i = (self.next_rand() % vals.len() as u64) as usize;
                    vals[i].clone()
                }
            }
            "lower" => Value::Text(self.show(&get(0)).to_lowercase()),
            "upper" => Value::Text(self.show(&get(0)).to_uppercase()),
            "normalize" => Value::Text(normalize(&self.show(&get(0)))),
            "length" => Value::Number(match get(0) {
                Value::List(l) => l.len() as f64,
                Value::Empty => 0.0,
                v => self.show(&v).chars().count() as f64,
            }),
            "any_word" => {
                let t = normalize(&self.show(&get(0)));
                let words = match get(1) {
                    Value::List(l) => l,
                    _ => vec![],
                };
                Value::Bool(words.iter().map(|w| normalize(&self.show(w))).any(|w| !w.is_empty() && t.contains(&w)))
            }
            // The value at the place where `keys` holds `key` (the first one), or empty.
            "lookup" => match (get(0), get(1)) {
                (Value::List(values), Value::List(keys)) => {
                    let key = get(2);
                    keys.iter().position(|k| self.same(k, &key)).and_then(|i| values.get(i).cloned()).unwrap_or(Value::Empty)
                }
                _ => Value::Empty,
            },
            "plural" => {
                let n = get(0).num().unwrap_or(0.0);
                if n == 1.0 {
                    get(1)
                } else {
                    get(2)
                }
            }
            _ => Value::Empty,
        })
    }

    fn next_rand(&mut self) -> u64 {
        // xorshift64*: enough for `random` / `choose`; never used for anything secret.
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn regex(&mut self, pattern: &str) -> R<regex::Regex> {
        if let Some(r) = self.regex.get(pattern) {
            return Ok(r.clone());
        }
        if self.regex.len() >= 50 || pattern.chars().count() > 260 {
            return Err(Fail("Too many or too long patterns in one run.".into()));
        }
        let r = regex::RegexBuilder::new(pattern).size_limit(1 << 20).build().map_err(|_| Fail(format!("The pattern \"{pattern}\" isn't valid.")))?;
        self.regex.insert(pattern.to_string(), r.clone());
        Ok(r)
    }

    fn binary(&mut self, op: BinOp, l: &Expr, r: &Expr, ctx: &mut Ctx) -> R<Value> {
        use BinOp::*;
        use Value as V;
        let a = self.expr(l, ctx)?;
        // Short-circuits: `and`, `or`, and "or else".
        match op {
            And => return Ok(V::Bool(a.truthy() && self.expr(r, ctx)?.truthy())),
            Or => {
                if let V::Bool(x) = a {
                    return Ok(V::Bool(x || self.expr(r, ctx)?.truthy()));
                }
                // "or else": the left side when it's there, otherwise the right.
                return if a.is_empty() { self.expr(r, ctx) } else { Ok(a) };
            }
            _ => {}
        }
        let b = self.expr(r, ctx)?;
        Ok(match op {
            Eq => V::Bool(self.same(&a, &b)),
            Ne => V::Bool(!self.same(&a, &b)),
            Lt | Le | Gt | Ge => match (a.num(), b.num()) {
                (Some(x), Some(y)) => V::Bool(match op {
                    Lt => x < y,
                    Le => x <= y,
                    Gt => x > y,
                    _ => x >= y,
                }),
                // Comparing with something empty is never true.
                _ => V::Bool(false),
            },
            Contains => match &a {
                V::List(l) => V::Bool(l.iter().any(|x| self.same(x, &b))),
                _ => V::Bool(self.show(&a).contains(&self.show(&b))),
            },
            StartsWith => V::Bool(self.show(&a).starts_with(&self.show(&b))),
            EndsWith => V::Bool(self.show(&a).ends_with(&self.show(&b))),
            Matches => {
                let p = self.show(&b);
                let t = self.show(&a);
                V::Bool(self.regex(&p)?.is_match(&t))
            }
            In | NotIn => {
                let found = match &b {
                    V::List(l) => l.iter().any(|x| self.same(&a, x)),
                    _ => false,
                };
                V::Bool(found == (op == In))
            }
            AnyIn => match (&a, &b) {
                (V::List(x), V::List(y)) => V::Bool(x.iter().any(|i| y.iter().any(|j| self.same(i, j)))),
                _ => V::Bool(false),
            },
            Add | Sub | Mul | Div => self.arith(op, a, b)?,
            And | Or => unreachable!("handled above"),
        })
    }

    fn arith(&mut self, op: BinOp, a: Value, b: Value) -> R<Value> {
        use BinOp::*;
        use Value as V;
        if let (Add, V::Text(_), _) | (Add, _, V::Text(_)) = (op, &a, &b) {
            return Ok(V::Text(self.show(&a) + &self.show(&b)));
        }
        if matches!(a, V::Empty) || matches!(b, V::Empty) {
            return Ok(V::Empty);
        }
        let div = |x: f64, y: f64| if y == 0.0 { Err(Fail("A number was divided by zero.".into())) } else { Ok(x / y) };
        Ok(match (op, a, b) {
            (Add, V::Number(x), V::Number(y)) => V::Number(x + y),
            (Sub, V::Number(x), V::Number(y)) => V::Number(x - y),
            (Mul, V::Number(x), V::Number(y)) => V::Number(x * y),
            (Div, V::Number(x), V::Number(y)) => V::Number(div(x, y)?),
            (Add, V::Percent(x), V::Percent(y)) => V::Percent(x + y),
            (Sub, V::Percent(x), V::Percent(y)) => V::Percent(x - y),
            (Add, V::Duration(x), V::Duration(y)) => V::Duration(x + y),
            (Sub, V::Duration(x), V::Duration(y)) => V::Duration(x - y),
            (Mul, V::Duration(x), V::Number(y)) | (Mul, V::Number(y), V::Duration(x)) => V::Duration(x * y),
            (Div, V::Duration(x), V::Number(y)) => V::Duration(div(x, y)?),
            (Div, V::Duration(x), V::Duration(y)) => V::Number(div(x, y)?),
            (Add, V::Time(t), V::Duration(d)) | (Add, V::Duration(d), V::Time(t)) => V::Time(t + d),
            (Sub, V::Time(t), V::Duration(d)) => V::Time(t - d),
            (Sub, V::Time(x), V::Time(y)) => V::Duration(x - y),
            (Add, V::Date(t), V::Duration(d)) | (Add, V::Duration(d), V::Date(t)) => V::Date(t + (d / 86400.0).floor() as i64),
            (Sub, V::Date(t), V::Duration(d)) => V::Date(t - (d / 86400.0).ceil() as i64),
            (Sub, V::Date(x), V::Date(y)) => V::Duration((x - y) as f64 * 86400.0),
            _ => V::Empty,
        })
    }

    /// `=`: the same value. Empty text and nothing at all are the same.
    fn same(&self, a: &Value, b: &Value) -> bool {
        use Value as V;
        match (a, b) {
            (V::Empty, x) | (x, V::Empty) => x.is_empty(),
            (V::Text(x), V::Text(y)) => x == y,
            _ => match (a.num(), b.num()) {
                (Some(x), Some(y)) => std::mem::discriminant(a) == std::mem::discriminant(b) && (x - y).abs() < 1e-9,
                _ => a == b,
            },
        }
    }

    /// How a value reads inside text (§14).
    fn show(&self, v: &Value) -> String {
        match v {
            Value::Empty | Value::Ref(_) => String::new(),
            Value::Number(n) => number(*n),
            Value::Percent(n) => format!("{}%", number(*n)),
            Value::Duration(s) => duration_words(*s, self.ar),
            Value::Time(t) => format!("<t:{}:f>", *t as i64),
            Value::Date(d) => date_words(*d, self.ar),
            Value::Text(s) | Value::Color(s) | Value::Emoji(s) | Value::Image(s) => s.clone(),
            Value::Bool(b) => match (b, self.ar) {
                (true, false) => "yes".into(),
                (false, false) => "no".into(),
                (true, true) => "نعم".into(),
                (false, true) => "لا".into(),
            },
            Value::Role(id) => format!("<@&{id}>"),
            Value::Channel(id) => format!("<#{id}>"),
            Value::Member(id) => self.member_info(id).name,
            Value::List(l) => l.iter().map(|x| self.show(x)).collect::<Vec<_>>().join(", "),
            Value::Table(rows) => format!("{} rows", rows.len()),
        }
    }
}

// ── helpers ───────────────────────────────────────────────────────────────────────────────────────

/// `member "Sara"` in a test: a pretend id the test bench knows.
pub fn entity_id(kind: &str, name: &str) -> Id {
    format!("{kind}:{name}")
}

fn field_name(e: &Expr) -> Option<&str> {
    match &e.kind {
        ExprKind::Field { name, .. } => Some(name),
        ExprKind::Group { expr } => field_name(expr),
        _ => None,
    }
}

pub fn day(unix: f64) -> i64 {
    (unix / 86400.0).floor() as i64
}

fn number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        let s = format!("{n:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// "2 days", "1 hour 30 minutes", "45 seconds".
pub fn duration_words(secs: f64, ar: bool) -> String {
    let s = secs.abs().round() as i64;
    let units: [(i64, &str, &str, &str); 5] = [
        (604800, "week", "weeks", "أسبوع"),
        (86400, "day", "days", "يوم"),
        (3600, "hour", "hours", "ساعة"),
        (60, "minute", "minutes", "دقيقة"),
        (1, "second", "seconds", "ثانية"),
    ];
    let mut rest = s;
    let mut out = vec![];
    for (size, one, many, arabic) in units {
        // Weeks only when it's whole weeks; otherwise days read better ("10 days", not "1 week 3 days").
        if size == 604800 && rest % size != 0 {
            continue;
        }
        let n = rest / size;
        if n > 0 {
            out.push(if ar { format!("{n} {arabic}") } else { format!("{n} {}", if n == 1 { one } else { many }) });
            rest -= n * size;
        }
        if out.len() == 2 {
            break;
        }
    }
    if out.is_empty() {
        return if ar { "0 ثانية".into() } else { "0 seconds".into() };
    }
    out.join(if ar { " و" } else { " " })
}

/// "21 Nov".
pub fn date_words(d: i64, ar: bool) -> String {
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = d + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let dd = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as usize;
    const EN: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    const AR: [&str; 12] = ["يناير", "فبراير", "مارس", "أبريل", "مايو", "يونيو", "يوليو", "أغسطس", "سبتمبر", "أكتوبر", "نوفمبر", "ديسمبر"];
    format!("{dd} {}", if ar { AR[m - 1] } else { EN[m - 1] })
}

/// `:fire:` as the emoji itself, for the common names; anything else stays a name (a custom emoji the bot looks up).
pub fn emoji_char(name: &str) -> String {
    let n = name.trim_matches(':');
    let e = match n {
        "fire" => "🔥",
        "star" => "⭐",
        "star2" | "glowing_star" => "🌟",
        "sparkles" => "✨",
        "tada" => "🎉",
        "confetti_ball" => "🎊",
        "heart" => "❤️",
        "purple_heart" => "💜",
        "blue_heart" => "💙",
        "rocket" => "🚀",
        "white_check_mark" | "check" => "✅",
        "x" => "❌",
        "warning" => "⚠️",
        "100" => "💯",
        "thumbsup" | "+1" => "👍",
        "thumbsdown" | "-1" => "👎",
        "eyes" => "👀",
        "crown" => "👑",
        "trophy" => "🏆",
        "medal" => "🏅",
        "gem" => "💎",
        "zap" => "⚡",
        "wave" => "👋",
        "clap" => "👏",
        "partying_face" => "🥳",
        "ok_hand" => "👌",
        "hourglass" => "⏳",
        "bell" => "🔔",
        "gift" => "🎁",
        "muscle" => "💪",
        "pray" => "🙏",
        "smile" => "😄",
        "joy" => "😂",
        "handshake" => "🤝",
        "boom" => "💥",
        "dart" => "🎯",
        _ => return if name.starts_with(':') || name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') { n.to_string() } else { name.to_string() },
    };
    e.into()
}

/// Domains of the links in a message.
fn links_in(s: &str) -> Vec<String> {
    let mut out = vec![];
    for w in s.split_whitespace() {
        let w = w.trim_matches(|c: char| matches!(c, '<' | '>' | '(' | ')' | '"' | '\''));
        let rest = w.strip_prefix("https://").or_else(|| w.strip_prefix("http://"));
        if let Some(rest) = rest {
            let host = rest.split(['/', '?', '#', ':']).next().unwrap_or("").to_lowercase();
            let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
            if !host.is_empty() {
                out.push(host);
            }
        }
    }
    out
}

fn invites_in(s: &str) -> usize {
    let l = s.to_lowercase();
    ["discord.gg/", "discord.com/invite/", "discordapp.com/invite/"].iter().map(|p| l.matches(p).count()).sum()
}

fn emoji_count(s: &str) -> usize {
    let custom = s.matches("<:").count() + s.matches("<a:").count();
    let unicode = s.chars().filter(|c| matches!(*c as u32, 0x1F300..=0x1FAFF | 0x2600..=0x27BF)).count();
    custom + unicode
}

fn language(s: &str) -> &'static str {
    let (mut ar, mut latin) = (0, 0);
    for c in s.chars() {
        match c as u32 {
            0x0600..=0x06FF | 0x0750..=0x077F | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => ar += 1,
            _ if c.is_ascii_alphabetic() => latin += 1,
            _ => {}
        }
    }
    if ar == 0 && latin == 0 {
        "other"
    } else if ar >= latin {
        "ar"
    } else {
        "en"
    }
}

/// Lowercase, Arabic letter variants joined, look-alike digits and symbols as letters, spaced-out letters joined
/// ("f r e e" → "free"), as AutoMod does.
pub fn normalize(s: &str) -> String {
    let mapped: String = s
        .to_lowercase()
        .chars()
        .filter(|c| !matches!(*c as u32, 0x064B..=0x065F | 0x0640 | 0x200B..=0x200F))
        .map(|c| match c {
            'أ' | 'إ' | 'آ' | 'ٱ' => 'ا',
            'ة' => 'ه',
            'ى' => 'ي',
            'ؤ' => 'و',
            'ئ' => 'ي',
            '@' | '4' => 'a',
            '0' => 'o',
            '1' | '!' | '|' => 'i',
            '3' => 'e',
            '5' | '$' => 's',
            '7' => 't',
            _ => c,
        })
        .collect();
    // Join runs of single letters separated by single spaces or dots.
    let words: Vec<&str> = mapped.split([' ', '.', '-', '_']).filter(|w| !w.is_empty()).collect();
    let mut out: Vec<String> = vec![];
    let mut run = String::new();
    for w in words {
        if w.chars().count() == 1 {
            run.push_str(w);
        } else {
            if !run.is_empty() {
                out.push(std::mem::take(&mut run));
            }
            out.push(w.to_string());
        }
    }
    if !run.is_empty() {
        out.push(run);
    }
    out.join(" ")
}
