//! The evaluator and test runner: plugins' tests pass when they should, fail (with a useful message) when they
//! shouldn't, and the actions come out as the engine needs them.

use rrl::eval::{self, ChannelInfo, Counter, Effect, EventData, MemberInfo, ServerInfo, Settings, Value, World};
use rrl::testing::TestResult;
use serde_json::Value as Json;
use std::collections::BTreeMap;

const HEAD: &str = "plugin \"T\" for system\nversion 1\n";

fn tests(body: &str) -> Vec<TestResult> {
    let src = format!("{HEAD}{body}");
    let (report, results) = rrl::test_source(&src);
    let errors: Vec<String> = report.errors().map(|d| d.to_string()).collect();
    assert!(errors.is_empty(), "doesn't check:\n{}\n{src}", errors.join("\n"));
    results.expect("tests ran")
}

fn passes(body: &str) {
    for t in tests(body) {
        assert!(t.passed, "test \"{}\" failed: {:?}", t.name, t.failures);
    }
}

/// The first failure's message.
fn fails(body: &str) -> String {
    let r = tests(body);
    let t = r.iter().find(|t| !t.passed).unwrap_or_else(|| panic!("expected a failing test in:\n{body}"));
    t.failures[0].message.clone()
}

#[test]
fn every_official_plugin_passes_its_tests() {
    for src in [include_str!("../examples/streaks.rrl"), include_str!("../examples/boosts.rrl")] {
        let (_, results) = rrl::test_source(src);
        for t in results.expect("checks") {
            assert!(t.passed, "{}: {:?}", t.name, t.failures);
        }
    }
}

#[test]
fn a_wrong_expectation_fails_and_says_why() {
    let body = "store member.n: number = 0\nrule \"count\"\nwhen message\nthen set member.n = member.n + 1\n\ntest \"t\"\n  when message \"hi\"\n  expect member.n = 2\n";
    assert_eq!(fails(body), "Expected member.n = 2, but member.n is 1.");
}

#[test]
fn expect_nothing_and_expect_reply_are_checked() {
    let body = "rule \"r\"\nwhen message\nthen react :fire:\n\ntest \"t\"\n  when message \"hi\"\n  expect nothing\n";
    assert_eq!(fails(body), "Expected nothing, but it did: reaction.");
    let body = "rule \"r\"\nwhen message\nthen reply \"Hello there\"\n\ntest \"t\"\n  when message \"hi\"\n  expect reply contains \"bye\"\n";
    assert_eq!(fails(body), "Expected a reply containing \"bye\"; it said \"Hello there\".");
    let body = "rule \"r\"\nwhen message\nthen reply \"Hello there\"\n\ntest \"t\"\n  when message \"hi\"\n  expect reply contains \"hello\"\n";
    passes(body);
}

#[test]
fn rules_run_in_order_and_see_earlier_changes() {
    passes(
        "store member.a: number = 0\nstore member.b: number = 0\n\
         rule \"one\"\nwhen message\nthen set member.a = 5\n\
         rule \"two\"\nwhen message\nthen set member.b = member.a * 2\n\
         test \"t\"\n  when message \"x\"\n  expect member.b = 10\n",
    );
}

#[test]
fn a_failing_rule_leaves_nothing_behind() {
    // Divides by zero after setting a value: the value isn't kept and nothing is sent.
    let body = "input every: number = 0 \"Every\"\nstore member.n: number = 0\n\
                rule \"r\"\nwhen message\nthen\n  set member.n = 7\n  reply \"x\"\n  set member.n = member.n / input.every\n\
                test \"t\"\n  when message \"hi\"\n  expect member.n = 0\n";
    let r = tests(body);
    let msgs: Vec<&str> = r[0].failures.iter().map(|f| f.message.as_str()).collect();
    assert_eq!(msgs, vec!["The rule \"r\" failed: A number was divided by zero."], "the store change was rolled back, the failure reported");
}

#[test]
fn channel_filters_and_empty_inputs() {
    passes(
        "input channels: channels \"Where\"\nstore member.n: number = 0\n\
         rule \"r\"\nwhen message in input.channels\nthen set member.n = member.n + 1\n\
         test \"not picked yet: never runs\"\n  when message \"hi\" in channel \"general\"\n  expect member.n = 0\n\
         test \"only in the picked channel\"\n  given input.channels = [channel \"a\"]\n  when message \"hi\" in channel \"b\"\n  when message \"hi\" in channel \"a\"\n  expect member.n = 1\n",
    );
}

#[test]
fn timers_fire_when_the_clock_passes_them_and_restart() {
    passes(
        "store member.fired: number = 0\n\
         rule \"start\"\nwhen message\nthen start timer \"t\" after 1h\n\
         rule \"fire\"\nwhen timer \"t\"\nthen set member.fired = member.fired + 1\n\
         test \"restart pushes it back\"\n  when message \"a\"\n  wait 50m\n  when message \"b\"\n  wait 50m\n  expect member.fired = 0\n  wait 20m\n  expect member.fired = 1\n",
    );
}

#[test]
fn or_else_and_text_inputs_with_values() {
    passes(
        "input greeting: text = \"Hi {member.name}!\" \"Greeting\"\ninput where: channel \"Where\"\n\
         rule \"r\"\nwhen message\nthen send input.greeting to input.where or here\n\
         test \"t\"\n  when message \"x\"\n  expect send contains \"Hi Tester!\"\n",
    );
    // Text the server typed in the settings holds values too (`{{` keeps the braces for the plugin to fill).
    passes(
        "input greeting: text = \"Hi\" \"Greeting\"\ninput where: channel \"Where\" required\n\
         rule \"r\"\nwhen member_join\nthen send input.greeting to input.where\n\
         test \"t\"\n  given input.where = channel \"welcome\"\n  given input.greeting = \"Welcome, {{member.name}}\"\n  when member_join by member \"Sara\"\n  expect send contains \"Welcome, Sara\"\n",
    );
}

/// A test bench can't fill a table, so this one runs the evaluator directly.
struct OneMember;
impl World for OneMember {
    fn now(&self) -> f64 {
        1_767_268_800.0
    }
    fn server(&self) -> ServerInfo {
        ServerInfo { language: "ar".into(), ..Default::default() }
    }
    fn member(&self, id: &str) -> Option<MemberInfo> {
        Some(MemberInfo { id: id.into(), name: "Sara".into(), roles: vec!["r5".into()], ..Default::default() })
    }
    fn channel(&self, id: &str) -> Option<ChannelInfo> {
        Some(ChannelInfo { id: id.into(), name: "general".into(), is_nsfw: false })
    }
    fn member_store(&self, _: &str) -> BTreeMap<String, Json> {
        BTreeMap::from([("n".to_string(), Json::from(10))])
    }
    fn server_store(&self) -> BTreeMap<String, Json> {
        BTreeMap::new()
    }
    fn top(&self, _: &str, _: usize) -> Vec<(String, f64)> {
        vec![("m1".into(), 12.0)]
    }
    fn count(&self, _: Counter<'_>) -> f64 {
        0.0
    }
}

fn run(body: &str, settings: Settings, ev: EventData) -> eval::Outcome {
    let src = format!("{HEAD}{body}");
    let (p, report) = rrl::check_source(&src);
    assert!(report.ok(), "{:?}", report.diagnostics);
    eval::run(&p.unwrap(), &settings, &OneMember, &ev)
}

fn said(content: &str) -> EventData {
    EventData { kind: "message".into(), member: Some("m1".into()), channel: Some("c1".into()), message: Some(eval::MessageInfo { content: content.into(), ..Default::default() }), ..Default::default() }
}

#[test]
fn tier_roles_with_a_saved_table() {
    let body = "input rewards: table \"Rewards\"\n  days: number \"Days\"\n  role: role \"Role\"\nstore member.n: number = 0\nrule \"r\"\nwhen message\nthen tier roles input.rewards at member.n\n";
    let p = rrl::check_source(&format!("{HEAD}{body}")).0.unwrap();
    let saved: serde_json::Map<String, Json> = serde_json::from_str(r#"{"rewards":[{"days":5,"role":"r5"},{"days":10,"role":"r10"},{"days":30,"role":"r30"}]}"#).unwrap();
    let out = run(body, eval::settings_from_json(&p, &saved), said("hi"));
    assert_eq!(
        out.effects,
        vec![Effect::TakeRole { member: "m1".into(), role: "r5".into() }, Effect::GiveRole { member: "m1".into(), role: "r10".into(), for_secs: None }],
        "at 10: takes the 5-day role they have, gives the 10-day one"
    );
}

#[test]
fn image_inputs_and_components_messages() {
    let body = "input about: text = \"A line\" \"Description\"\ninput banner: image \"Banner\"\ninput color: color = #5865f2 \"Colour\"\n\
                rule \"r\"\nwhen message\nthen reply components {\n  text: input.about\n  image: input.banner\n  color: input.color\n}\n";
    let settings = Settings::from([("banner".to_string(), Value::Image("https://cdn.robtic.org/b.png".into()))]);
    let out = run(body, settings, said("hi"));
    let Effect::Reply { message, .. } = &out.effects[0] else { panic!("{:?}", out.effects) };
    assert_eq!(message.style, "components");
    assert_eq!(message.text.as_deref(), Some("A line"));
    assert_eq!(message.image.as_deref(), Some("https://cdn.robtic.org/b.png"));
    assert_eq!(message.color.as_deref(), Some("#5865f2"));
    // Without a banner the message just has no image.
    let out = run(body, Settings::new(), said("hi"));
    let Effect::Reply { message, .. } = &out.effects[0] else { panic!() };
    assert_eq!(message.image, None);
}

#[test]
fn bilingual_text_follows_the_server_language_and_values_read_well() {
    let body = "store member.n: number = 0\nrule \"r\"\nwhen message\nthen reply en \"{member.n} days, {2d}, {today}\" ar \"{member.name}: {member.n} · {90m}\"\n";
    let out = run(body, Settings::new(), said("hi"));
    let Effect::Reply { message, .. } = &out.effects[0] else { panic!() };
    assert_eq!(message.content.as_deref(), Some("Sara: 10 · 1 ساعة و30 دقيقة"));
}

#[test]
fn top_lists_lines() {
    let body = "store member.n: number = 0\nrule \"r\"\nwhen message\nthen reply top(member.n, 5) as \"{rank}. {name} — {value}\"\n";
    let out = run(body, Settings::new(), said("hi"));
    let Effect::Reply { message, .. } = &out.effects[0] else { panic!() };
    assert_eq!(message.content.as_deref(), Some("1. Sara — 12"));
}

#[test]
fn message_fields() {
    let body = "rule \"r\"\nwhen message\nif message.link_count = 2 and \"youtube.com\" in message.links and message.matches(\"(?i)free\\\\s+nitro\") and message.language = \"en\"\nthen delete\n";
    let out = run(body, Settings::new(), said("FREE  nitro https://www.youtube.com/x http://bad.example/y"));
    assert_eq!(out.effects, vec![Effect::Delete]);
}

#[test]
fn image_checks() {
    let (_, r) = rrl::check_source(&format!("{HEAD}input pic: image = \"x\" \"Picture\"\n"));
    assert!(r.diagnostics.iter().any(|d| d.message.contains("An image can't have a default")), "{:?}", r.diagnostics);
    let (_, r) = rrl::check_source(&format!("{HEAD}input n: number \"N\"\nrule \"r\"\nwhen message\nthen reply embed {{\n  image: input.n\n}}\n"));
    assert!(r.diagnostics.iter().any(|d| d.message.contains("should be an image or a link")), "{:?}", r.diagnostics);
}

#[test]
fn missing_required_inputs() {
    let p = rrl::check_source(&format!("{HEAD}input c: channel \"C\" required\ninput n: number = 1 \"N\" required\nrule \"r\"\nwhen boost\nthen send \"x\" to input.c\n")).0.unwrap();
    assert_eq!(eval::missing_required(&p, &Settings::new()), vec!["c"]);
    let s = Settings::from([("c".to_string(), Value::Channel("1".into()))]);
    assert!(eval::missing_required(&p, &s).is_empty());
}

#[test]
fn row_events_check_their_table() {
    let errs = |body: &str| rrl::check_source(&format!("{HEAD}{body}")).1.errors().map(|d| d.message.clone()).collect::<Vec<_>>().join(" | ");
    let table = "input partners: table \"Partners\"\n  name: text \"Name\"\n  who: member \"Representative\"\n";
    assert!(errs("rule \"r\"\nwhen row_added \"nope\"\nthen log \"x\"\n").contains("There's no table input \"nope\""));
    assert!(errs(&format!("{table}rule \"r\"\nwhen message\nthen log row.name\n")).contains("`row` isn't available in a `message` rule"));
    assert!(errs(&format!("{table}rule \"r\"\nwhen row_added \"partners\"\nthen log row.nope\n")).contains("has no column `nope`"));
    assert_eq!(errs(&format!("{table}rule \"r\"\nwhen row_added \"partners\"\nif row.who in input.partners.who\nthen log row.who.mention\n")), "");
}

#[test]
fn lookup_finds_the_matching_row() {
    let body = "input milestones: table \"Milestones\"\n  days: number \"Days\"\n  points: number \"Points\"\nstore member.n: number = 0\nrule \"r\"\nwhen message\nthen give points lookup(input.milestones.points, input.milestones.days, member.n)\n";
    let p = rrl::check_source(&format!("{HEAD}{body}")).0.unwrap();
    let saved: serde_json::Map<String, Json> = serde_json::from_str(r#"{"milestones":[{"days":7,"points":20},{"days":10,"points":50}]}"#).unwrap();
    let out = run(body, eval::settings_from_json(&p, &saved), said("hi"));
    assert_eq!(out.effects, vec![Effect::GivePoints { member: "m1".into(), amount: 50.0, reason: None }], "OneMember stores n = 10");
    let none: serde_json::Map<String, Json> = serde_json::from_str(r#"{"milestones":[{"days":7,"points":20}]}"#).unwrap();
    assert!(run(body, eval::settings_from_json(&p, &none), said("hi")).effects.is_empty(), "no milestone at 10: no points");
}

#[test]
fn update_only_in_button_rules() {
    let (_, r) = rrl::check_source(&format!("{HEAD}rule \"r\"\nwhen message\nthen update \"x\"\n"));
    assert!(r.errors().any(|d| d.message.contains("only works in button and select rules")));
}
