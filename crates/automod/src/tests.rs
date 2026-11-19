use super::model::*;
use super::*;

struct M {
    text: String,
    age_days: f64,
    recent: f64,
}

impl Facts for M {
    fn message_content(&self) -> &str { &self.text }
    fn account_age_secs(&self) -> f64 { self.age_days * 86_400.0 }
    fn has_role(&self, _: &str) -> bool { false }
    fn member_messages(&self, _: f64) -> f64 { self.recent }
    fn same_message(&self, _: f64) -> f64 { 0.0 }
    fn strikes(&self, _: &str, _: f64) -> f64 { 0.0 }
    fn in_channel(&self, _: &str) -> bool { false }
    fn channel_messages(&self, _: f64) -> f64 { 0.0 }
    fn server_joins(&self, _: f64) -> f64 { 0.0 }
    fn any_word(&self, words: &[String]) -> bool { WordMatcher::new(words, &[]).find(&self.text).is_some() }
    fn matches(&self, p: &str) -> bool { compile_regex(p).map(|r| r.is_match(&self.text)).unwrap_or(false) }
}
impl MessageFacts for M {
    fn channel_id(&self) -> &str { "1" }
}

fn msg(text: &str) -> M { M { text: text.into(), age_days: 400.0, recent: 1.0 } }

/// A template exactly as the dashboard stores it.
fn template(json: &str) -> TemplateVersion {
    TemplateVersion { template_id: "t".into(), name: "Test".into(), version: 1, contents: serde_json::from_str(json).unwrap() }
}

#[test]
fn words_regex_and_checks_from_dashboard_json() {
    let t = template(r#"{"words":["free nitro","*scam*"],"regex":["discord\\.gg/\\w+"],"allow":[],"conditions":[{"kind":"caps","percent":70,"minLength":10},{"kind":"links","allowDomains":["youtube.com"]}],"native":null,"rules":""}"#);
    let c = CompiledTemplate::compile(&t, &[]);
    let a = Actions::default();
    let none = HashMap::new();
    assert!(c.check(When::Message, &msg("get FREE N1TRO now"), &a, &none)[0].reason.starts_with("word"));
    assert_eq!(c.check(When::Message, &msg("join discord.gg/abc"), &a, &none)[0].reason, "regex");
    assert_eq!(c.check(When::Message, &msg("WHY IS NOBODY ANSWERING"), &a, &none)[0].reason, "check: caps");
    assert_eq!(c.check(When::Message, &msg("see https://evil.example/x"), &a, &none)[0].reason, "check: link");
    assert!(c.check(When::Message, &msg("see https://www.youtube.com/watch"), &a, &none).is_empty());
    assert!(c.check(When::Message, &msg("hello friends"), &a, &none).is_empty());
}

#[test]
fn installed_actions_become_planned_steps() {
    let t = template(r#"{"words":["badword"]}"#);
    let c = CompiledTemplate::compile(&t, &[]);
    let a = Actions { remove: true, alert: false, punish: Punishment::Timeout, minutes: 30, reason: "No".into() };
    let v = c.check(When::Message, &msg("badword"), &a, &HashMap::new());
    assert_eq!(v[0].actions, vec![Planned::Delete, Planned::Timeout { seconds: 1800, reason: "No".into() }]);
}

#[test]
fn server_allow_list_wins() {
    let t = template(r#"{"words":["*ass*"]}"#);
    let c = CompiledTemplate::compile(&t, &["class".to_string()]);
    assert!(c.check(When::Message, &msg("first class"), &Actions::default(), &HashMap::new()).is_empty());
}

#[test]
fn rules_with_inputs_run() {
    let rules = "input limit: number = 3 \"Limit\"\n\nrule \"Flood\"\nwhen message\nif member.messages(5s) > input.limit\nthen\n  delete\n  timeout 10m \"Slow down\"";
    let t = TemplateVersion { template_id: "t".into(), name: "Smart".into(), version: 1, contents: Contents { rules: rules.into(), ..Default::default() } };
    let c = CompiledTemplate::compile(&t, &[]);
    let busy = M { text: "hi".into(), age_days: 400.0, recent: 5.0 };
    let v = c.check(When::Message, &busy, &Actions::default(), &HashMap::new());
    assert_eq!(v[0].reason, "rule: Flood");
    assert_eq!(v[0].actions[1], Planned::Timeout { seconds: 600, reason: "Slow down".into() });
    let mut inputs = HashMap::new();
    inputs.insert("limit".into(), Value::Num(10.0));
    assert!(c.check(When::Message, &busy, &Actions::default(), &inputs).is_empty());
}

#[test]
fn profile_templates_check_names_not_messages() {
    use crate::model::{Actions, Contents, NativeRule, TemplateVersion};
    let tv = TemplateVersion { template_id: "n".into(), name: "Names".into(), version: 1, contents: Contents { words: vec!["badname".into()], native: Some(NativeRule::Profile), ..Default::default() } };
    let t = crate::CompiledTemplate::compile(&tv, &[]);
    let a = Actions::default();
    let v = t.check_profile(&["Mr Badname"], &a).expect("name caught");
    assert!(!v.actions.iter().any(|p| matches!(p, crate::Planned::Delete)));
    assert!(t.check_profile(&["Nice person"], &a).is_none());
    assert_eq!(t.mention_limit, 5);
}
