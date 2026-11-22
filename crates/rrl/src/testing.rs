//! The test runner (`robtic_rules.md` §20): runs a plugin's `test` blocks against a pretend server, with the same
//! evaluator the engine uses. Nothing touches Discord.

use crate::ast::*;
use crate::eval::{self, ChannelInfo, Counter, Effect, EventData, Id, MemberInfo, MessageInfo, ServerInfo, Settings, Value, World};
use serde::Serialize;
use serde_json::Value as Json;
use std::collections::{BTreeMap, HashMap};

/// The clock every test starts at: 2026-01-01 12:00 UTC.
pub const START: f64 = 1_767_268_800.0;
const TESTER: &str = "member:Tester";
const DEFAULT_CHANNEL: &str = "channel:general";

#[derive(Debug, Clone, Serialize)]
pub struct TestResult {
    pub name: String,
    pub line: usize,
    pub passed: bool,
    /// Why it failed, at the step's line.
    pub failures: Vec<TestFailure>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TestFailure {
    pub line: usize,
    pub col: usize,
    pub message: String,
}

/// Runs every test in the plugin, each on a fresh pretend server.
pub fn run_tests(p: &Plugin) -> Vec<TestResult> {
    p.tests.iter().map(|t| run_test(p, t)).collect()
}

#[derive(Debug, Clone)]
struct Timer {
    due: f64,
    name: String,
    member: Id,
    /// A role given `for` a while: taking it back, not a plugin timer.
    role: Option<Id>,
}

/// A pretend server: members, channels, stored values, timers.
struct Bench {
    now: f64,
    members: BTreeMap<Id, MemberInfo>,
    member_store: BTreeMap<Id, BTreeMap<String, Json>>,
    server_store: BTreeMap<String, Json>,
    timers: Vec<Timer>,
    /// `store row.…` values by row id.
    row_store: BTreeMap<Id, BTreeMap<String, Json>>,
    /// Messages posted and kept (`send … as`), so a later send edits them; and each kept row's values.
    posted: Vec<String>,
    rows: BTreeMap<Id, BTreeMap<String, Value>>,
    /// (when, member, channel) of every pretend message.
    messages: Vec<(f64, Id, Id)>,
    joins: Vec<f64>,
}

impl Bench {
    fn new() -> Self {
        Bench { now: START, members: BTreeMap::new(), member_store: BTreeMap::new(), server_store: BTreeMap::new(), timers: vec![], row_store: BTreeMap::new(), posted: vec![], rows: BTreeMap::new(), messages: vec![], joins: vec![] }
    }

    fn member_mut(&mut self, id: &str) -> &mut MemberInfo {
        let now = self.now;
        self.members.entry(id.to_string()).or_insert_with(|| pretend_member(id, now))
    }
}

fn pretend_member(id: &str, now: f64) -> MemberInfo {
    let name = id.split_once(':').map(|(_, n)| n).unwrap_or(id).to_string();
    MemberInfo { id: id.to_string(), avatar: format!("https://cdn.discordapp.com/embed/avatars/0.png?{id}"), name, created_at: now - 365.0 * 86400.0, joined_at: now - 30.0 * 86400.0, ..Default::default() }
}

impl World for Bench {
    fn now(&self) -> f64 {
        self.now
    }
    fn server(&self) -> ServerInfo {
        ServerInfo { id: "server:test".into(), name: "Test server".into(), member_count: self.members.len().max(1) as f64, language: "en".into(), ..Default::default() }
    }
    fn member(&self, id: &str) -> Option<MemberInfo> {
        Some(self.members.get(id).cloned().unwrap_or_else(|| pretend_member(id, self.now)))
    }
    fn channel(&self, id: &str) -> Option<ChannelInfo> {
        let name = id.split_once(':').map(|(_, n)| n).unwrap_or(id).to_string();
        Some(ChannelInfo { id: id.to_string(), name, is_nsfw: false })
    }
    fn member_store(&self, id: &str) -> BTreeMap<String, Json> {
        self.member_store.get(id).cloned().unwrap_or_default()
    }
    fn server_store(&self) -> BTreeMap<String, Json> {
        self.server_store.clone()
    }
    fn row_store(&self, row: &str) -> BTreeMap<String, Json> {
        self.row_store.get(row).cloned().unwrap_or_default()
    }
    fn top(&self, key: &str, n: usize) -> Vec<(Id, f64)> {
        let mut rows: Vec<(Id, f64)> = self.member_store.iter().filter_map(|(id, s)| s.get(key).and_then(Json::as_f64).filter(|v| *v > 0.0).map(|v| (id.clone(), v))).collect();
        rows.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        rows.truncate(n);
        rows
    }
    fn count(&self, c: Counter<'_>) -> f64 {
        let since = |secs: f64| self.now - secs;
        (match c {
            Counter::MemberMessages { member, secs } => self.messages.iter().filter(|(t, m, _)| m == member && *t >= since(secs)).count(),
            Counter::ChannelMessages { channel, secs } => self.messages.iter().filter(|(t, _, ch)| ch == channel && *t >= since(secs)).count(),
            Counter::ServerJoins { secs } => self.joins.iter().filter(|t| **t >= since(secs)).count(),
            Counter::Strikes { .. } => 0,
        }) as f64
    }
    fn seed(&self) -> u64 {
        42
    }
}

struct TestRun<'a> {
    p: &'a Plugin,
    bench: Bench,
    settings: Settings,
    lets: HashMap<String, Value>,
    /// What the last `when` (and any timers a `wait` fired) did.
    last: Vec<Effect>,
    failures: Vec<TestFailure>,
}

fn run_test(p: &Plugin, t: &Test) -> TestResult {
    let mut r = TestRun { p, bench: Bench::new(), settings: Settings::new(), lets: HashMap::new(), last: vec![], failures: vec![] };
    for step in &t.steps {
        let s = step_span(step);
        let before = r.failures.len();
        if let Err(msg) = r.step(step) {
            r.failures.push(TestFailure { line: s.line, col: s.col, message: msg });
        }
        // A rule that failed while this step ran is reported at the step.
        for f in &mut r.failures[before..] {
            if f.line == 0 {
                (f.line, f.col) = (s.line, s.col);
            }
        }
    }
    TestResult { name: t.name.clone(), line: t.span.line, passed: r.failures.is_empty(), failures: r.failures }
}

fn step_span(s: &TestStep) -> Span {
    match s {
        TestStep::Given { span, .. } | TestStep::Let { span, .. } | TestStep::When { span, .. } | TestStep::Wait { span, .. } | TestStep::Expect { span, .. } | TestStep::ExpectAction { span, .. } => *span,
    }
}

impl<'a> TestRun<'a> {
    /// Expressions in a test see the test member, the server, inputs and storage.
    fn eval(&self, e: &Expr) -> Result<Value, String> {
        let ev = EventData { kind: "test".into(), member: Some(TESTER.into()), channel: Some(DEFAULT_CHANNEL.into()), ..Default::default() };
        eval::eval_expr(self.p, &self.settings, &self.bench, &ev, &self.lets, e)
    }

    fn step(&mut self, step: &TestStep) -> Result<(), String> {
        match step {
            TestStep::Given { target, value, .. } => {
                let v = self.eval(value)?;
                self.given(target, v)
            }
            TestStep::Let { name, value, .. } => {
                let v = self.eval(value)?;
                self.lets.insert(name.clone(), v);
                Ok(())
            }
            TestStep::When { event, arg, channel, by, with, .. } => self.when(event, arg.as_deref(), channel.as_ref(), by.as_ref(), with),
            TestStep::Wait { duration, .. } => {
                let Value::Duration(d) = self.eval(duration)? else { return Err("`wait` needs a duration.".into()) };
                self.wait(d);
                Ok(())
            }
            TestStep::Expect { cond, .. } => {
                if self.eval(cond)? == Value::Bool(true) {
                    return Ok(());
                }
                Err(self.explain(cond))
            }
            TestStep::ExpectAction { action, contains, .. } => self.expect_action(action, contains.as_deref()),
        }
    }

    fn given(&mut self, target: &Expr, v: Value) -> Result<(), String> {
        let ExprKind::Field { base, name } = &target.kind else { return Err("`given` sets an input, a stored value or a member field.".into()) };
        if matches!(&base.kind, ExprKind::Name { name } if name == "input") {
            self.settings.insert(name.clone(), v);
            return Ok(());
        }
        let b = self.eval(base)?;
        let stored = |scope: Scope| self.p.stores.iter().any(|s| s.scope == scope && &s.name == name);
        match b {
            Value::Member(id) if stored(Scope::Member) => {
                self.bench.member_store.entry(id).or_default().insert(name.clone(), v.to_json());
            }
            Value::Member(id) => {
                let now = self.bench.now;
                let m = self.bench.member_mut(&id);
                let text = |v: &Value| match v {
                    Value::Text(s) => s.clone(),
                    _ => String::new(),
                };
                let flag = matches!(v, Value::Bool(true));
                match name.as_str() {
                    "name" => m.name = text(&v),
                    "tag" => m.tag = text(&v),
                    "tag_before" => m.tag_before = text(&v),
                    "is_bot" => m.is_bot = flag,
                    "is_admin" => m.is_admin = flag,
                    "is_booster" => m.is_booster = flag,
                    "timed_out" => m.timed_out = flag,
                    "was_timed_out" => m.was_timed_out = flag,
                    "level" => m.level = v.to_json().as_f64().unwrap_or(0.0),
                    "warnings" => m.warnings = v.to_json().as_f64().unwrap_or(0.0),
                    "joined" => m.joined_at = now - v.to_json().as_f64().unwrap_or(0.0),
                    "account_age" => m.created_at = now - v.to_json().as_f64().unwrap_or(0.0),
                    "roles" => {
                        m.roles = match v {
                            Value::List(l) => l.into_iter().filter_map(|r| if let Value::Role(r) = r { Some(r) } else { None }).collect(),
                            _ => vec![],
                        }
                    }
                    other => return Err(format!("A test can't set `member.{other}`.")),
                }
            }
            Value::Ref(eval::Ref::Server) if stored(Scope::Server) => {
                self.bench.server_store.insert(name.clone(), v.to_json());
            }
            _ => return Err(format!("A test can't set `{name}` here.")),
        }
        Ok(())
    }

    fn when(&mut self, kind: &str, arg: Option<&str>, channel: Option<&Expr>, by: Option<&Expr>, with: &[(String, Expr)]) -> Result<(), String> {
        let member = match by {
            Some(b) => match self.eval(b)? {
                Value::Member(id) => id,
                _ => return Err("`by` needs a member.".into()),
            },
            None => TESTER.to_string(),
        };
        let channel = match channel {
            Some(c) => match self.eval(c)? {
                Value::Channel(id) => id,
                _ => return Err("`in` needs a channel.".into()),
            },
            None => DEFAULT_CHANNEL.to_string(),
        };
        let mut ev = EventData { kind: kind.to_string(), member: Some(member.clone()), channel: Some(channel.clone()), ..Default::default() };
        let message = matches!(kind, "message" | "message_edit" | "reaction_add" | "reaction_remove" | "button" | "select");
        if kind == "message" || kind == "message_edit" {
            let content = arg.unwrap_or("hello").to_string();
            ev.message = Some(MessageInfo { id: "message:test".into(), content, ..Default::default() });
        } else {
            ev.name = arg.map(str::to_string);
            if message {
                ev.message = Some(MessageInfo { id: "message:test".into(), ..Default::default() });
            }
        }
        for (k, e) in with {
            let v = self.eval(e)?;
            match kind {
                "command" => {
                    ev.options.insert(k.clone(), v);
                }
                "form" => {
                    ev.answers.insert(k.clone(), v);
                }
                "row_added" | "row_edited" | "row_removed" => {
                    ev.row.insert(k.clone(), v);
                }
                // A button posted for a row: `with` names the row (its first column, like `with name = "Robtic"`).
                "button" | "select" if !matches!(k.as_str(), "value" | "emoji" | "minutes") => {
                    ev.row.insert(k.clone(), v);
                }
                _ => match k.as_str() {
                    "value" => ev.value = Some(if let Value::Text(s) = v { s } else { String::new() }),
                    "emoji" => ev.emoji = Some(if let Value::Emoji(s) | Value::Text(s) = v { s } else { String::new() }),
                    "minutes" => ev.minutes = v.to_json().as_f64(),
                    _ => {
                        let field = Expr { kind: ExprKind::Field { base: Box::new(Expr { kind: ExprKind::Entity { kind: "member".into(), name: member.split_once(':').map(|x| x.1).unwrap_or(&member).into() }, span: Span::default() }), name: k.clone() }, span: Span::default() };
                        self.given(&field, v)?;
                    }
                },
            }
        }
        if kind.starts_with("row_") {
            ev.member = None;
            ev.channel = None;
        }
        // A pretend row's id is its first value, so the same partner is the same row across steps.
        if !ev.row.is_empty() {
            let id = format!("row:{}", with.first().map(|(_, e)| crate::testing::expr_text(e)).unwrap_or_default().trim_matches('"'));
            ev.row.insert(eval::ROW_ID.into(), Value::Text(id.clone()));
            if kind == "button" || kind == "select" {
                // A click brings the row as it is kept, plus what `with` said.
                let mut full = self.bench.rows.get(&id).cloned().unwrap_or_default();
                full.extend(ev.row.clone());
                ev.row = full;
            } else if kind == "row_removed" {
                self.bench.rows.remove(&id);
            } else {
                self.bench.rows.insert(id, ev.row.clone());
            }
        }
        if kind == "member_join" {
            self.bench.joins.push(self.bench.now);
        }
        self.last = self.fire(&ev);
        if kind == "message" {
            self.bench.messages.push((self.bench.now, member, channel));
        }
        Ok(())
    }

    /// Runs the event and applies what it did to the pretend server.
    fn fire(&mut self, ev: &EventData) -> Vec<Effect> {
        let out = eval::run(self.p, &self.settings, &self.bench, ev);
        for (id, w) in &out.member_writes {
            let s = self.bench.member_store.entry(id.clone()).or_default();
            if w.clear {
                s.clear();
            }
            for (k, v) in &w.set {
                if v.is_null() {
                    s.remove(k);
                } else {
                    s.insert(k.clone(), v.clone());
                }
            }
        }
        for (id, w) in &out.row_writes {
            let s = self.bench.row_store.entry(id.clone()).or_default();
            for (k, v) in &w.set {
                if v.is_null() {
                    s.remove(k);
                } else {
                    s.insert(k.clone(), v.clone());
                }
            }
        }
        for (k, v) in &out.server_writes {
            if v.is_null() {
                self.bench.server_store.remove(k);
            } else {
                self.bench.server_store.insert(k.clone(), v.clone());
            }
        }
        let now = self.bench.now;
        for e in &out.effects {
            match e {
                // Kept messages: a new one gets a pretend reference; one that's kept is edited in place.
                Effect::Send { keep: Some(k), .. } => {
                    let reference = match &k.existing {
                        Some(r) if self.bench.posted.contains(r) => r.clone(),
                        _ => {
                            let r = format!("channel:test/message:{}", self.bench.posted.len() + 1);
                            self.bench.posted.push(r.clone());
                            r
                        }
                    };
                    let store = match k.scope.as_str() {
                        "row" => self.bench.row_store.entry(k.owner.clone()).or_default(),
                        "member" => self.bench.member_store.entry(k.owner.clone()).or_default(),
                        _ => &mut self.bench.server_store,
                    };
                    store.insert(k.key.clone(), Json::String(reference));
                }
                Effect::DeleteMessage { reference } => self.bench.posted.retain(|r| r != reference),
                Effect::StartTimer { name, member, after } => {
                    self.bench.timers.retain(|t| !(t.role.is_none() && &t.name == name && &t.member == member));
                    self.bench.timers.push(Timer { due: now + after, name: name.clone(), member: member.clone(), role: None });
                }
                Effect::StopTimer { name, member } => self.bench.timers.retain(|t| !(t.role.is_none() && &t.name == name && &t.member == member)),
                Effect::GiveRole { member, role, for_secs } => {
                    let m = self.bench.member_mut(member);
                    if !m.roles.contains(role) {
                        m.roles.push(role.clone());
                    }
                    if let Some(s) = for_secs {
                        self.bench.timers.push(Timer { due: now + s, name: String::new(), member: member.clone(), role: Some(role.clone()) });
                    }
                }
                Effect::TakeRole { member, role } => self.bench.member_mut(member).roles.retain(|r| r != role),
                _ => {}
            }
        }
        for l in out.log.iter().filter(|l| l.status == "failed") {
            self.failures.push(TestFailure { line: 0, col: 0, message: format!("The rule \"{}\" failed: {}", l.rule, l.text) });
        }
        out.effects
    }

    /// Moves the clock forward; timers that run out fire, in order.
    fn wait(&mut self, d: f64) {
        let end = self.bench.now + d.max(0.0);
        let mut did = vec![];
        loop {
            let next = self.bench.timers.iter().enumerate().filter(|(_, t)| t.due <= end).min_by(|a, b| a.1.due.total_cmp(&b.1.due)).map(|(i, _)| i);
            let Some(i) = next else { break };
            let t = self.bench.timers.remove(i);
            self.bench.now = self.bench.now.max(t.due);
            if let Some(role) = t.role {
                self.bench.member_mut(&t.member).roles.retain(|r| r != &role);
                did.push(Effect::TakeRole { member: t.member, role });
                continue;
            }
            // A server timer's rule has no member.
            let member = if t.member == eval::SERVER_TIMER { None } else { Some(t.member) };
            let ev = EventData { kind: "timer".into(), name: Some(t.name), member, ..Default::default() };
            did.extend(self.fire(&ev));
        }
        self.bench.now = end;
        self.last = did;
    }

    fn expect_action(&self, action: &str, contains: Option<&str>) -> Result<(), String> {
        // Timers are bookkeeping: `expect nothing` means nothing members would see.
        let real: Vec<&Effect> = self.last.iter().filter(|e| !matches!(e, Effect::StartTimer { .. } | Effect::StopTimer { .. })).collect();
        if action == "nothing" {
            return if real.is_empty() { Ok(()) } else { Err(format!("Expected nothing, but it did: {}.", summary(&real))) };
        }
        let of_kind: Vec<&&Effect> = real.iter().filter(|e| e.test_word() == action).collect();
        if of_kind.is_empty() {
            return Err(if real.is_empty() { format!("Expected a {action}, but nothing happened.") } else { format!("Expected a {action}, but it did: {}.", summary(&real)) });
        }
        if let Some(needle) = contains {
            let n = needle.to_lowercase();
            let hit = of_kind.iter().any(|e| match e.message() {
                Some(m) => m.all_text().to_lowercase().contains(&n),
                None => matches!(e, Effect::React { emoji } if emoji.contains(needle)),
            });
            if !hit {
                let said: Vec<String> = of_kind.iter().filter_map(|e| e.message().map(|m| format!("\"{}\"", m.all_text().replace('\n', " ")))).collect();
                return Err(format!("Expected a {action} containing \"{needle}\"; it said {}.", if said.is_empty() { "nothing".into() } else { said.join(", ") }));
            }
        }
        Ok(())
    }

    /// "Expected member.streak = 1, but member.streak is 0."
    fn explain(&self, cond: &Expr) -> String {
        if let ExprKind::Binary { op, left, .. } = &cond.kind {
            if !matches!(op, BinOp::And | BinOp::Or) {
                let got = self.eval(left).map(|v| show_plain(&v)).unwrap_or_default();
                return format!("Expected {}, but {} is {}.", expr_text(cond), expr_text(left), if got.is_empty() { "empty".into() } else { got });
            }
        }
        format!("Expected {}, but it isn't.", expr_text(cond))
    }
}

fn summary(effects: &[&Effect]) -> String {
    let words: Vec<&str> = effects.iter().map(|e| e.test_word()).collect();
    words.join(", ")
}

fn show_plain(v: &Value) -> String {
    match v {
        Value::Empty => String::new(),
        Value::Number(n) => trim_num(*n),
        Value::Duration(s) => eval::duration_words(*s, false),
        Value::Date(d) => eval::date_words(*d, false),
        Value::Bool(b) => if *b { "on" } else { "off" }.into(),
        Value::Text(s) => format!("\"{s}\""),
        other => other.to_json().to_string(),
    }
}

fn trim_num(n: f64) -> String {
    if n.fract() == 0.0 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// An expression written back roughly as it was, for failure messages.
pub fn expr_text(e: &Expr) -> String {
    match &e.kind {
        ExprKind::Number { v } => trim_num(*v),
        ExprKind::Percent { v } => format!("{}%", trim_num(*v)),
        ExprKind::Duration { v } => eval::duration_words(*v, false),
        ExprKind::Bool { v } => if *v { "on" } else { "off" }.into(),
        ExprKind::Color { v } => v.clone(),
        ExprKind::Emoji { v } => format!(":{v}:"),
        ExprKind::Text { parts } => {
            let s: String = parts
                .iter()
                .map(|p| match p {
                    TextPart::Lit { v } => v.clone(),
                    TextPart::Expr { e } => format!("{{{}}}", expr_text(e)),
                })
                .collect();
            format!("\"{s}\"")
        }
        ExprKind::Bilingual { en, .. } => expr_text(en),
        ExprKind::Now => "now".into(),
        ExprKind::Today => "today".into(),
        ExprKind::Yesterday => "yesterday".into(),
        ExprKind::Here => "here".into(),
        ExprKind::Name { name } => name.clone(),
        ExprKind::Field { base, name } => format!("{}.{name}", expr_text(base)),
        ExprKind::Call { func, args } => format!("{}({})", expr_text(func), args.iter().map(expr_text).collect::<Vec<_>>().join(", ")),
        ExprKind::List { items } => format!("[{}]", items.iter().map(expr_text).collect::<Vec<_>>().join(", ")),
        ExprKind::Neg { expr } => format!("-{}", expr_text(expr)),
        ExprKind::Not { expr } => format!("not {}", expr_text(expr)),
        ExprKind::Group { expr } => format!("({})", expr_text(expr)),
        ExprKind::IfElse { cond, then, otherwise } => format!("if {} then {} else {}", expr_text(cond), expr_text(then), expr_text(otherwise)),
        ExprKind::Top { field, count, .. } => format!("top({}, {})", expr_text(field), expr_text(count)),
        ExprKind::Entity { kind, name } => format!("{kind} \"{name}\""),
        ExprKind::Binary { op, left, right } => format!("{} {} {}", expr_text(left), op.word(), expr_text(right)),
    }
}
