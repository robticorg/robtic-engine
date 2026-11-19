//! AutoMod templates on the Robtic Engine: word lists, regex, checks and Robtic Rules → what to do with a message.
//!
//! [`CompiledTemplate::check`] turns one message into [`Verdict`]s; the engine carries them out (or only logs them in
//! dry-run mode).

pub mod model;
pub mod normalize;
pub mod words;

use model::{Actions, Condition, Contents, NativeRule, Punishment, TemplateVersion};
use regex::{Regex, RegexSet, RegexSetBuilder};
use robtic_rules::{ActionKind, Evaluator, Facts, RuleSet, Value, When};
use std::collections::HashMap;
use std::sync::LazyLock;
use words::WordMatcher;

/// What the engine should do. Durations are in seconds.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Planned {
    Delete,
    Warn { reason: String },
    Mute { seconds: u64, reason: String },
    Timeout { seconds: u64, reason: String },
    Jail { reason: String },
    Alert { note: String },
    Reply { text: String, delete_after: Option<u64> },
    React { emoji: String },
    Strike { name: String },
    Slowmode { delay: u64, seconds: u64 },
    Lock { seconds: u64 },
    RaidMode { seconds: u64 },
    LogOnly,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Verdict {
    pub template_id: String,
    pub template: String,
    /// Why, for the log channel ("word: …", "check: caps", "rule: No shouting"). Never shown to the member for
    /// Protected templates.
    pub reason: String,
    pub actions: Vec<Planned>,
}

/// Message facts beyond what Robtic Rules asks for.
pub trait MessageFacts: Facts {
    fn channel_id(&self) -> &str;
    /// The server's own invite codes (vanity + known), for "allow own invites".
    fn own_invite_codes(&self) -> &[String] { &[] }
}

pub struct CompiledTemplate {
    pub template_id: String,
    pub name: String,
    /// A Discord AutoMod rule this template asks for (spam, mention spam, word presets — the planner creates it in
    /// Discord) or `profile` (names and profiles: the engine checks them itself, with `profile_words`).
    pub native: Option<NativeRule>,
    /// The mention limit for a Discord mention-spam rule (from a `mentions` check, else 5).
    pub mention_limit: u8,
    profile_words: WordMatcher,
    words: WordMatcher,
    regex: Option<RegexSet>,
    conditions: Vec<Condition>,
    rules: Option<RuleSet>,
}

/// A regex as Discord's AutoMod and the dashboard accept it: Rust syntax, bounded size, case-insensitive.
pub fn compile_regex(pattern: &str) -> Result<Regex, String> {
    regex::RegexBuilder::new(pattern).case_insensitive(true).size_limit(1 << 20).build().map_err(|e| e.to_string())
}

static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)https?://([^/\s:?#]+)").unwrap());
static INVITE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:discord\.gg|discord(?:app)?\.com/invite)/([A-Za-z0-9-]+)").unwrap());

fn domain_allowed(host: &str, allowed: &[String]) -> bool {
    let host = host.trim_start_matches("www.").to_lowercase();
    allowed.iter().any(|d| {
        let d = d.trim().trim_start_matches("www.").to_lowercase();
        !d.is_empty() && (host == d || host.ends_with(&format!(".{d}")))
    })
}

fn summary_actions(a: &Actions) -> Vec<Planned> {
    let reason = if a.reason.trim().is_empty() { "AutoMod".to_string() } else { a.reason.clone() };
    let mut out = Vec::new();
    if a.remove {
        out.push(Planned::Delete);
    }
    match a.punish {
        Punishment::None => {}
        Punishment::Warn => out.push(Planned::Warn { reason: reason.clone() }),
        Punishment::Mute => out.push(Planned::Mute { seconds: a.minutes.max(1) * 60, reason: reason.clone() }),
        Punishment::Timeout => out.push(Planned::Timeout { seconds: a.minutes.clamp(1, 40_320) * 60, reason: reason.clone() }),
        Punishment::Jail => out.push(Planned::Jail { reason: reason.clone() }),
    }
    if a.alert {
        out.push(Planned::Alert { note: String::new() });
    }
    out
}

fn text(v: &Option<Value>) -> String {
    match v {
        Some(Value::Str(s) | Value::List(s)) => s.clone(),
        Some(Value::Num(n) | Value::Pct(n) | Value::Dur(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn secs(v: &Option<Value>) -> u64 {
    match v {
        Some(Value::Dur(n) | Value::Num(n)) => n.max(0.0) as u64,
        _ => 0,
    }
}

fn rule_action(kind: ActionKind, args: &[Option<Value>]) -> Planned {
    let a = |i: usize| args.get(i).cloned().flatten();
    match kind {
        ActionKind::Delete => Planned::Delete,
        ActionKind::Warn => Planned::Warn { reason: text(&a(0)) },
        ActionKind::Mute => Planned::Mute { seconds: secs(&a(0)), reason: text(&a(1)) },
        ActionKind::Timeout => Planned::Timeout { seconds: secs(&a(0)).min(2_419_200), reason: text(&a(1)) },
        ActionKind::Jail => Planned::Jail { reason: text(&a(0)) },
        ActionKind::Alert => Planned::Alert { note: text(&a(0)) },
        ActionKind::Reply => Planned::Reply { text: text(&a(0)), delete_after: a(1).as_ref().map(|_| secs(&a(1))) },
        ActionKind::React => Planned::React { emoji: text(&a(0)) },
        ActionKind::Strike => Planned::Strike { name: text(&a(0)) },
        ActionKind::Slowmode => Planned::Slowmode { delay: secs(&a(0)).min(21_600), seconds: secs(&a(1)) },
        ActionKind::Lock => Planned::Lock { seconds: secs(&a(0)) },
        ActionKind::RaidMode => Planned::RaidMode { seconds: secs(&a(0)) },
        ActionKind::LogOnly => Planned::LogOnly,
    }
}

impl CompiledTemplate {
    /// Builds the matchers once per template version. Regex that won't compile (shouldn't happen: the dashboard checks)
    /// are skipped; broken rules disable the rules part only.
    pub fn compile(t: &TemplateVersion, server_allow: &[String]) -> Self {
        let c: &Contents = &t.contents;
        let mut allow = c.allow.clone();
        allow.extend(server_allow.iter().cloned());
        let good: Vec<&String> = c.regex.iter().filter(|r| compile_regex(r).is_ok()).collect();
        let regex = (!good.is_empty()).then(|| RegexSetBuilder::new(good).case_insensitive(true).size_limit(4 << 20).build().ok()).flatten();
        let rules = if c.rules.trim().is_empty() { None } else { robtic_rules::parse(&c.rules).ok() };
        // A profile template's words are for names and profiles, never for messages.
        let profile = c.native == Some(NativeRule::Profile);
        let (msg_words, profile_words) = if profile { (WordMatcher::new(&[], &[]), WordMatcher::new(&c.words, &allow)) } else { (WordMatcher::new(&c.words, &allow), WordMatcher::new(&[], &[])) };
        let mention_limit = c.conditions.iter().find_map(|x| if let Condition::Mentions { max } = x { Some((*max).clamp(1, 50) as u8) } else { None }).unwrap_or(5);
        Self {
            template_id: t.template_id.clone(), name: t.name.clone(), native: c.native, mention_limit, profile_words, words: msg_words,
            regex: if profile { None } else { regex }, conditions: c.conditions.clone(), rules,
        }
    }

    /// A member's name or profile text against a profile template (on join and on change). No message to delete.
    pub fn check_profile(&self, texts: &[&str], actions: &Actions) -> Option<Verdict> {
        if self.native != Some(NativeRule::Profile) {
            return None;
        }
        let hit = texts.iter().find_map(|t| self.profile_words.find(t))?;
        let planned = summary_actions(actions).into_iter().filter(|p| !matches!(p, Planned::Delete)).collect();
        Some(Verdict { template_id: self.template_id.clone(), template: self.name.clone(), reason: format!("name: {hit}"), actions: planned })
    }

    /// Strike names the rules ask about (`member.strikes("caps", 1h)`), so the engine can fetch them once per message.
    pub fn strike_names(&self) -> Vec<String> {
        let Some(set) = &self.rules else { return Vec::new() };
        let mut names = Vec::new();
        for r in &set.rules {
            for c in r.conditions.iter().chain(r.escalate.iter().map(|e| &e.condition)) {
                if c.field == "member.strikes" {
                    if let Some(Value::Str(n)) = c.args.first() {
                        if !names.contains(n) {
                            names.push(n.clone());
                        }
                    }
                }
            }
        }
        names
    }

    pub fn has_rules_for(&self, when: When) -> bool {
        self.rules.as_ref().is_some_and(|s| s.rules.iter().any(|r| r.when == when))
    }

    fn simple_reason(&self, f: &dyn MessageFacts) -> Option<String> {
        let content = f.message_content();
        if let Some(w) = self.words.find(content) {
            return Some(format!("word: {w}"));
        }
        if let Some(set) = &self.regex {
            if set.is_match(content) {
                return Some("regex".into());
            }
        }
        for c in &self.conditions {
            let hit = match c {
                Condition::Caps { percent, min_length } => content.chars().count() >= *min_length && robtic_rules::eval::caps_ratio(content) >= *percent,
                Condition::Emojis { max } => robtic_rules::eval::emoji_count(content) > *max,
                Condition::Mentions { max } => robtic_rules::eval::mention_count(content) > *max,
                Condition::Repeats { count, seconds } => f.member_messages(*seconds as f64) >= *count as f64,
                Condition::Duplicate { min_length } => content.chars().count() >= *min_length && f.same_message(60.0) >= 1.0,
                Condition::Links { allow_domains } => URL.captures_iter(content).any(|m| !domain_allowed(&m[1], allow_domains)),
                Condition::Invites { allow_own } => INVITE.captures_iter(content).any(|m| !(*allow_own && f.own_invite_codes().iter().any(|c| c.eq_ignore_ascii_case(&m[1])))),
                Condition::AccountAge { days } => f.account_age_secs() < days * 86_400.0,
            };
            if hit {
                return Some(format!("check: {}", condition_name(c)));
            }
        }
        None
    }

    /// Everything this template wants done about the event.
    pub fn check(&self, when: When, f: &dyn MessageFacts, actions: &Actions, inputs: &HashMap<String, Value>) -> Vec<Verdict> {
        let mut out = Vec::new();
        if matches!(when, When::Message | When::MessageEdit) {
            if let Some(reason) = self.simple_reason(f) {
                out.push(Verdict { template_id: self.template_id.clone(), template: self.name.clone(), reason, actions: summary_actions(actions) });
            }
        }
        if let Some(set) = &self.rules {
            for o in Evaluator::new(set, inputs).run(when, f) {
                let planned = o.actions.iter().map(|a| rule_action(a.kind, &a.args)).collect();
                out.push(Verdict { template_id: self.template_id.clone(), template: self.name.clone(), reason: format!("rule: {}", o.rule), actions: planned });
            }
        }
        out
    }
}

fn condition_name(c: &Condition) -> &'static str {
    match c {
        Condition::Caps { .. } => "caps",
        Condition::Emojis { .. } => "emoji spam",
        Condition::Mentions { .. } => "mention spam",
        Condition::Repeats { .. } => "message flood",
        Condition::Duplicate { .. } => "duplicated text",
        Condition::Links { .. } => "link",
        Condition::Invites { .. } => "invite",
        Condition::AccountAge { .. } => "new account",
    }
}

#[cfg(test)]
mod tests;
