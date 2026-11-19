use super::*;
use std::collections::HashMap;

/// The same rules as the dashboard's tests (libs/shared/test/robtic-rules.test.ts).
const SRC: &str = r#"input caps_limit: percent = 70% "Caps limit"
input warn_text: text = "Please don't shout" "Warning message"
list trusted = ["youtube.com", "tenor.com"]

rule "No shouting"
when message
if message.length >= 10
and message.caps_ratio > input.caps_limit
and not member.has_role("Staff")
then
  delete
  strike "caps"
  if member.strikes("caps", 1h) >= 3 then mute 30m "Stop shouting" else warn input.warn_text

rule "Raid guard"
when member_join
if server.joins(10s) > 8
and member.account_age < 7d
then
  timeout 1h "Raid protection"
  alert "Possible raid"
  slowmode 30s for 10m
"#;

struct F {
    text: String,
    roles: Vec<String>,
    strikes: f64,
    age_days: f64,
}

impl Facts for F {
    fn message_content(&self) -> &str { &self.text }
    fn account_age_secs(&self) -> f64 { self.age_days * 86_400.0 }
    fn has_role(&self, role: &str) -> bool { self.roles.iter().any(|r| r.eq_ignore_ascii_case(role)) }
    fn member_messages(&self, _: f64) -> f64 { 1.0 }
    fn same_message(&self, _: f64) -> f64 { 0.0 }
    fn strikes(&self, _: &str, _: f64) -> f64 { self.strikes }
    fn in_channel(&self, _: &str) -> bool { false }
    fn channel_messages(&self, _: f64) -> f64 { 0.0 }
    fn server_joins(&self, _: f64) -> f64 { 12.0 }
    fn any_word(&self, words: &[String]) -> bool { words.iter().any(|w| self.text.to_lowercase().contains(&w.to_lowercase())) }
    fn matches(&self, p: &str) -> bool { regex::Regex::new(p).map(|r| r.is_match(&self.text)).unwrap_or(false) }
}

#[test]
fn parses_inputs_lists_rules_and_escalation() {
    let set = parse(SRC).expect("parses");
    assert_eq!(set.inputs.iter().map(|i| i.key.as_str()).collect::<Vec<_>>(), ["caps_limit", "warn_text"]);
    assert_eq!(set.lists[0].items, ["youtube.com", "tenor.com"]);
    assert_eq!(set.rules.len(), 2);
    assert_eq!(set.rules[0].conditions.len(), 3);
    assert_eq!(set.rules[0].escalate.as_ref().unwrap().then[0].kind, ActionKind::Mute);
    assert_eq!(set.rules[1].actions.iter().map(|a| a.kind).collect::<Vec<_>>(), [ActionKind::Timeout, ActionKind::Alert, ActionKind::Slowmode]);
}

#[test]
fn errors_point_at_the_line() {
    let e = parse("rule \"x\"\nwhen message\nif message.colour > 3\nthen delete").unwrap_err();
    assert_eq!(e.line, 3);
    assert!(e.message.contains("isn't a field"));
}

#[test]
fn refuses_unknown_inputs_and_mixed_joins() {
    assert!(parse("rule \"x\"\nwhen message\nif message.length > input.nope\nthen delete").unwrap_err().message.contains("no input"));
    assert!(parse("rule \"x\"\nwhen message\nif message.length > 3\nand message.lines > 2\nor message.words > 1\nthen delete").unwrap_err().message.contains("only “and” or only “or”"));
}

#[test]
fn caps_rule_escalates_from_strikes() {
    let set = parse(SRC).unwrap();
    let inputs = HashMap::new();
    let ev = Evaluator::new(&set, &inputs);
    let calm = F { text: "why is nobody answering".into(), roles: vec![], strikes: 0.0, age_days: 400.0 };
    assert!(ev.run(When::Message, &calm).is_empty());
    let loud = F { text: "WHY IS NOBODY ANSWERING".into(), roles: vec![], strikes: 0.0, age_days: 400.0 };
    let out = ev.run(When::Message, &loud);
    assert_eq!(out[0].actions.iter().map(|a| a.kind).collect::<Vec<_>>(), [ActionKind::Delete, ActionKind::Strike, ActionKind::Warn]);
    assert_eq!(out[0].actions[2].args[0], Some(Value::Str("Please don't shout".into())), "warn uses the input default");
    let repeat = F { strikes: 3.0, ..loud };
    assert_eq!(ev.run(When::Message, &repeat)[0].actions.last().unwrap().kind, ActionKind::Mute);
    let staff = F { text: "WHY IS NOBODY ANSWERING".into(), roles: vec!["staff".into()], strikes: 0.0, age_days: 400.0 };
    assert!(ev.run(When::Message, &staff).is_empty());
}

#[test]
fn installer_inputs_override_defaults() {
    let set = parse(SRC).unwrap();
    let mut inputs = HashMap::new();
    inputs.insert("caps_limit".to_string(), Value::Pct(99.0));
    let ev = Evaluator::new(&set, &inputs);
    let loud = F { text: "WHY IS NOBODY answering".into(), roles: vec![], strikes: 0.0, age_days: 400.0 };
    assert!(ev.run(When::Message, &loud).is_empty());
}

#[test]
fn dashboard_json_values_deserialise() {
    let v: HashMap<String, Value> = serde_json::from_str(r#"{"a":{"t":"pct","v":80},"b":{"t":"str","v":"hi"},"c":{"t":"dur","v":1800}}"#).unwrap();
    assert_eq!(v["a"], Value::Pct(80.0));
    assert_eq!(v["c"], Value::Dur(1800.0));
}

#[test]
fn raid_rule_runs_on_member_join() {
    let set = parse(SRC).unwrap();
    let inputs = HashMap::new();
    let ev = Evaluator::new(&set, &inputs);
    let fresh = F { text: String::new(), roles: vec![], strikes: 0.0, age_days: 1.0 };
    assert_eq!(ev.run(When::MemberJoin, &fresh)[0].rule, "Raid guard");
}
