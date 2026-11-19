//! Code → rules. Same grammar, same limits and (near enough) the same error messages as the dashboard's parser, so a
//! template the dashboard accepts is accepted here and vice versa.

use crate::ast::*;
use crate::catalog::{self, limits, ActionKind, InputType, Op, ValueType, When};
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    Word,
    Str,
    Num,
    Pct,
    Dur,
    Op,
    Punct,
}

#[derive(Debug, Clone)]
struct Tok {
    k: Kind,
    v: String,
    n: f64,
    line: usize,
    col: usize,
}

fn err(line: usize, col: usize, message: impl Into<String>) -> RuleError {
    RuleError { line, col, message: message.into() }
}

fn tokenize(src: &str) -> Result<Vec<Tok>, RuleError> {
    let mut toks = Vec::new();
    for (li, line) in src.lines().enumerate() {
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let ch = chars[i];
            let col = i + 1;
            let ln = li + 1;
            if ch == ' ' || ch == '\t' {
                i += 1;
                continue;
            }
            if ch == '#' {
                break;
            }
            if ch == '"' {
                let mut s = String::new();
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        i += 1;
                    }
                    s.push(chars[i]);
                    i += 1;
                }
                if i >= chars.len() {
                    return Err(err(ln, col, "This text is missing its closing \"."));
                }
                i += 1;
                toks.push(Tok { k: Kind::Str, v: s, n: 0.0, line: ln, col });
                continue;
            }
            if ch.is_ascii_digit() {
                let start = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if i + 1 < chars.len() && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
                    i += 1;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                let num: String = chars[start..i].iter().collect();
                let n: f64 = num.parse().unwrap_or(0.0);
                if i < chars.len() && chars[i] == '%' {
                    i += 1;
                    toks.push(Tok { k: Kind::Pct, v: format!("{num}%"), n, line: ln, col });
                    continue;
                }
                if i < chars.len() && "smhdw".contains(chars[i]) {
                    let next_is_word = i + 1 < chars.len() && (chars[i + 1].is_ascii_alphabetic() || chars[i + 1] == '_');
                    if !next_is_word {
                        let mult = match chars[i] { 's' => 1.0, 'm' => 60.0, 'h' => 3600.0, 'd' => 86_400.0, _ => 604_800.0 };
                        let unit = chars[i];
                        i += 1;
                        toks.push(Tok { k: Kind::Dur, v: format!("{num}{unit}"), n: n * mult, line: ln, col });
                        continue;
                    }
                }
                toks.push(Tok { k: Kind::Num, v: num, n, line: ln, col });
                continue;
            }
            let two: String = chars[i..(i + 2).min(chars.len())].iter().collect();
            if two == ">=" || two == "<=" || two == "!=" {
                toks.push(Tok { k: Kind::Op, v: two, n: 0.0, line: ln, col });
                i += 2;
                continue;
            }
            if ch == '>' || ch == '<' || ch == '=' {
                toks.push(Tok { k: Kind::Op, v: ch.to_string(), n: 0.0, line: ln, col });
                i += 1;
                continue;
            }
            if "(),[]:".contains(ch) {
                toks.push(Tok { k: Kind::Punct, v: ch.to_string(), n: 0.0, line: ln, col });
                i += 1;
                continue;
            }
            if ch.is_ascii_alphabetic() || ch == '_' {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '.') {
                    i += 1;
                }
                toks.push(Tok { k: Kind::Word, v: chars[start..i].iter().collect(), n: 0.0, line: ln, col });
                continue;
            }
            // A bare emoji / symbol (after `react`).
            let start = i;
            while i < chars.len() && !chars[i].is_whitespace() {
                i += 1;
            }
            toks.push(Tok { k: Kind::Str, v: chars[start..i].iter().collect(), n: 0.0, line: ln, col });
        }
    }
    Ok(toks)
}

struct Parser<'a> {
    toks: &'a [Tok],
    i: usize,
    inputs: HashSet<String>,
    lists: HashSet<String>,
}

type R<T> = Result<T, RuleError>;

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a Tok> {
        self.toks.get(self.i)
    }
    fn fail_at<T>(&self, t: Option<&Tok>, message: impl Into<String>) -> R<T> {
        let (line, col) = t.or(self.toks.last()).map(|t| (t.line, t.col)).unwrap_or((1, 1));
        Err(err(line, col, message))
    }
    fn fail<T>(&self, message: impl Into<String>) -> R<T> {
        self.fail_at(self.peek(), message)
    }
    fn is_word(&self, v: &str) -> bool {
        matches!(self.peek(), Some(t) if t.k == Kind::Word && t.v == v)
    }
    fn eat(&mut self, v: &str) -> bool {
        if matches!(self.peek(), Some(t) if t.v == v) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn need(&mut self, v: &str) -> R<()> {
        if self.eat(v) { Ok(()) } else { self.fail(format!("Expected “{v}” here.")) }
    }

    fn value(&mut self) -> R<Value> {
        let Some(t) = self.peek() else { return self.fail("A value is missing.") };
        self.i += 1;
        Ok(match t.k {
            Kind::Num => Value::Num(t.n),
            Kind::Pct => Value::Pct(t.n),
            Kind::Dur => Value::Dur(t.n),
            Kind::Str => Value::Str(t.v.clone()),
            Kind::Word if t.v == "true" || t.v == "false" => Value::Bool(t.v == "true"),
            Kind::Word if t.v.starts_with("input.") => {
                let key = &t.v[6..];
                if !self.inputs.contains(key) {
                    return self.fail_at(Some(t), format!("There's no input called “{key}”."));
                }
                Value::Input(key.to_string())
            }
            Kind::Word if t.v == "list" => {
                self.need("(")?;
                let Some(n) = self.peek().filter(|n| n.k == Kind::Str) else {
                    return self.fail("Write the list name in quotes: list(\"name\").");
                };
                self.i += 1;
                if !self.lists.contains(&n.v) {
                    return self.fail_at(Some(n), format!("There's no list called “{}”.", n.v));
                }
                self.need(")")?;
                Value::List(n.v.clone())
            }
            _ => return self.fail_at(Some(t), format!("“{}” isn't a value. Use a number, 70%, 10m, \"text\", list(\"name\") or input.name.", t.v)),
        })
    }

    fn condition(&mut self) -> R<Condition> {
        let not = self.eat("not");
        let Some(ft) = self.peek().filter(|t| t.k == Kind::Word) else {
            return self.fail("Expected a field like message.length here.");
        };
        let Some(f) = catalog::field(&ft.v) else {
            return self.fail_at(Some(ft), format!("“{}” isn't a field. Try message.length, member.account_age, member.has_role(…).", ft.v));
        };
        self.i += 1;
        let mut args = Vec::new();
        if !f.args.is_empty() {
            if !self.eat("(") {
                return self.fail(format!("Expected “(” — {} needs {} value{}.", f.key, f.args.len(), if f.args.len() == 1 { "" } else { "s" }));
            }
            for a in 0..f.args.len() {
                if a > 0 {
                    self.need(",")?;
                }
                args.push(self.value()?);
            }
            self.need(")")?;
        }
        if f.ty == ValueType::Bool {
            return Ok(Condition { not, field: f.key.to_string(), args, op: Op::Is, value: None });
        }
        let ot = self.peek();
        let op = ot.filter(|t| t.k == Kind::Op || matches!(t.v.as_str(), "contains" | "starts_with" | "ends_with")).and_then(|t| Op::parse(&t.v));
        let Some(op) = op else {
            let eg = if f.ty == ValueType::Text { "contains \"word\"" } else { "> 5" };
            return self.fail(format!("Compare {} with something, e.g. {eg}.", f.key));
        };
        if !catalog::ops_for(f.ty).contains(&op) {
            return self.fail_at(ot, format!("“{}” doesn't work with {}.", ot.map(|t| t.v.as_str()).unwrap_or(""), f.label.to_lowercase()));
        }
        self.i += 1;
        let value = self.value()?;
        Ok(Condition { not, field: f.key.to_string(), args, op, value: Some(value) })
    }

    fn action(&mut self) -> R<Action> {
        let Some(t) = self.peek().filter(|t| t.k == Kind::Word) else {
            return self.fail("Expected an action like delete, warn \"…\" or mute 10m \"…\".");
        };
        let Some(info) = catalog::action(&t.v) else {
            return self.fail_at(Some(t), format!("“{}” isn't an action. Try delete, warn, mute, timeout, jail, alert, reply, react, strike.", t.v));
        };
        self.i += 1;
        let mut args = Vec::new();
        for a in info.args {
            let n = self.peek();
            let on_line = matches!(n, Some(n) if n.line == t.line && n.v != "," && n.v != "else");
            if let Some(kw) = a.keyword {
                if on_line && n.map(|n| n.v.as_str()) == Some(kw) {
                    self.i += 1;
                    args.push(Some(self.value()?));
                    continue;
                }
                if a.optional {
                    args.push(None);
                    continue;
                }
                return self.fail_at(n.or(Some(t)), format!("{} needs “{kw} <time>”, e.g. {} {kw} 10m.", info.label, t.v));
            }
            if !on_line {
                if a.optional {
                    args.push(None);
                    continue;
                }
                return self.fail_at(n.or(Some(t)), format!("{} needs a {}.", info.label, a.name));
            }
            args.push(Some(self.value()?));
        }
        Ok(Action { kind: info.kind, args })
    }

    fn actions_inline(&mut self) -> R<Vec<Action>> {
        let mut list = vec![self.action()?];
        while self.eat(",") {
            list.push(self.action()?);
        }
        Ok(list)
    }

    fn rule(&mut self) -> R<Rule> {
        self.need("rule")?;
        let Some(nt) = self.peek().filter(|t| t.k == Kind::Str) else {
            return self.fail("Give the rule a name in quotes: rule \"No caps\".");
        };
        self.i += 1;
        self.need("when")?;
        let wt = self.peek();
        let Some(when) = wt.and_then(|t| When::parse(&t.v)) else {
            return self.fail_at(wt, "When what? message, message_edit, member_join or member_update.");
        };
        self.i += 1;
        let mut conditions = Vec::new();
        let mut join = Join::And;
        if self.eat("if") {
            conditions.push(self.condition()?);
            let mut seen: Option<&str> = None;
            while self.is_word("and") || self.is_word("or") {
                let j = if self.is_word("and") { "and" } else { "or" };
                if seen.is_some() && seen != Some(j) {
                    return self.fail("Use only “and” or only “or” in one rule — split it into two rules.");
                }
                seen = Some(j);
                self.i += 1;
                conditions.push(self.condition()?);
            }
            join = if seen == Some("or") { Join::Or } else { Join::And };
        }
        self.need("then")?;
        let mut actions = Vec::new();
        let mut escalate = None;
        while self.peek().is_some() && !self.is_word("rule") {
            if self.is_word("if") {
                if escalate.is_some() {
                    return self.fail("A rule can have one escalation step.");
                }
                self.i += 1;
                let condition = self.condition()?;
                self.need("then")?;
                let then = self.actions_inline()?;
                let otherwise = if self.eat("else") { self.actions_inline()? } else { Vec::new() };
                escalate = Some(Escalate { condition, then, otherwise });
                continue;
            }
            let line = self.peek().map(|t| t.line).unwrap_or(0);
            actions.push(self.action()?);
            while matches!(self.peek(), Some(t) if t.v == "," && t.line == line) {
                self.i += 1;
                actions.push(self.action()?);
            }
        }
        if actions.is_empty() && escalate.is_none() {
            return self.fail("Add at least one action after “then”.");
        }
        Ok(Rule { name: nt.v.clone(), when, join, conditions, actions, escalate })
    }
}

fn is_input_key(s: &str) -> bool {
    let mut c = s.chars();
    matches!(c.next(), Some(ch) if ch.is_ascii_lowercase() || ch == '_') && c.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

/// Parses a whole rule set (inputs and lists first, then rules) and checks the limits.
pub fn parse(src: &str) -> Result<RuleSet, RuleError> {
    let toks = tokenize(src)?;
    let mut p = Parser { toks: &toks, i: 0, inputs: HashSet::new(), lists: HashSet::new() };
    let mut inputs: Vec<RuleInput> = Vec::new();
    let mut lists: Vec<RuleList> = Vec::new();

    while p.is_word("input") || p.is_word("list") {
        if p.eat("input") {
            let Some(k) = p.peek().filter(|k| k.k == Kind::Word && is_input_key(&k.v)) else {
                return p.fail("Name the input in lower_case: input caps_limit: percent = 70% \"Caps limit\".");
            };
            p.i += 1;
            p.need(":")?;
            let tt = p.peek();
            let Some(ty) = tt.and_then(|t| InputType::parse(&t.v)) else {
                return p.fail_at(tt, "Input type: text, number, percent, duration, role, channel, words or bool.");
            };
            p.i += 1;
            p.need("=")?;
            let default = p.value()?;
            let label = match p.peek() {
                Some(l) if l.k == Kind::Str && l.line == k.line => {
                    p.i += 1;
                    l.v.clone()
                }
                _ => k.v.clone(),
            };
            if inputs.iter().any(|x| x.key == k.v) {
                return p.fail_at(Some(k), format!("Two inputs are called “{}”.", k.v));
            }
            inputs.push(RuleInput { key: k.v.clone(), ty, label, default });
        } else {
            p.need("list")?;
            let Some(k) = p.peek().filter(|k| k.k == Kind::Word) else {
                return p.fail("Name the list: list trusted = [\"youtube.com\"].");
            };
            p.i += 1;
            p.need("=")?;
            p.need("[")?;
            let mut items = Vec::new();
            while let Some(s) = p.peek() {
                if s.v == "]" {
                    break;
                }
                if s.k != Kind::Str {
                    return p.fail_at(Some(s), "List items go in quotes.");
                }
                items.push(s.v.clone());
                p.i += 1;
                if !p.eat(",") {
                    break;
                }
            }
            p.need("]")?;
            lists.push(RuleList { name: k.v.clone(), items });
        }
    }

    p.inputs = inputs.iter().map(|x| x.key.clone()).collect();
    p.lists = lists.iter().map(|x| x.name.clone()).collect();
    let mut rules = Vec::new();
    while p.peek().is_some() {
        rules.push(p.rule()?);
    }
    let set = RuleSet { inputs, lists, rules };
    if let Some(problem) = problems(&set).into_iter().next() {
        return Err(err(1, 1, problem));
    }
    Ok(set)
}

/// Limit problems (the parser returns the first as an error).
pub fn problems(set: &RuleSet) -> Vec<String> {
    let mut e = Vec::new();
    if set.rules.len() > limits::RULES {
        e.push(format!("Up to {} rules per template.", limits::RULES));
    }
    if set.lists.len() > limits::LISTS {
        e.push(format!("Up to {} lists.", limits::LISTS));
    }
    if set.lists.iter().map(|l| l.items.len()).sum::<usize>() > limits::LIST_ITEMS {
        e.push(format!("Up to {} list entries in all.", limits::LIST_ITEMS));
    }
    if set.inputs.len() > limits::INPUTS {
        e.push(format!("Up to {} inputs.", limits::INPUTS));
    }
    let mut strikes = HashSet::new();
    for r in &set.rules {
        if r.conditions.len() > limits::CONDITIONS_PER_RULE {
            e.push(format!("“{}”: up to {} conditions.", r.name, limits::CONDITIONS_PER_RULE));
        }
        if r.actions.len() > limits::ACTIONS_PER_RULE {
            e.push(format!("“{}”: up to {} actions.", r.name, limits::ACTIONS_PER_RULE));
        }
        let esc = r.escalate.iter().flat_map(|x| x.then.iter().chain(x.otherwise.iter()));
        for a in r.actions.iter().chain(esc) {
            if a.kind == ActionKind::Strike {
                if let Some(Some(Value::Str(s))) = a.args.first() {
                    strikes.insert(s.clone());
                }
            }
        }
        let conds = r.conditions.iter().chain(r.escalate.iter().map(|x| &x.condition));
        for c in conds {
            if let Some(f) = catalog::field(&c.field) {
                if !f.events.contains(&r.when) {
                    e.push(format!("“{}”: {} isn’t known when {}.", r.name, f.label.to_lowercase(), r.when.describe()));
                }
            }
            for v in &c.args {
                if let Value::Dur(s) = v {
                    if *s as u64 > limits::MAX_WINDOW_SECONDS {
                        e.push(format!("“{}”: windows go up to 30 days.", r.name));
                    }
                }
            }
        }
    }
    if strikes.len() > limits::STRIKE_NAMES {
        e.push(format!("Up to {} strike names per template.", limits::STRIKE_NAMES));
    }
    e.dedup();
    e
}
