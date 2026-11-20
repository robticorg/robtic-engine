//! The official example plugins must pass the checker cleanly, and common mistakes must give the right message at
//! the right place.

use rrl::{check_source, Severity};

fn show(src: &str) -> String {
    let (_, r) = check_source(src);
    r.diagnostics.iter().map(|d| d.to_string()).collect::<Vec<_>>().join("\n")
}

#[test]
fn streaks_is_clean() {
    let src = include_str!("../examples/streaks.rrl");
    let (p, r) = check_source(src);
    assert!(r.diagnostics.is_empty(), "streaks.rrl:\n{}", show(src));
    let p = p.unwrap();
    assert_eq!(p.name, "Streaks");
    assert_eq!(p.rules.len(), 9);
    assert_eq!(p.tests.len(), 5);
    assert_eq!(
        r.permissions,
        vec![
            "Read messages in the channels you pick",
            "Store data for each member",
            "Add the commands /streak, /streak-top, /streak-return",
            "Send messages",
            "React to messages",
            "Send direct messages",
            "Give and take the roles you choose",
            "Give Points and RC",
        ]
    );
}

#[test]
fn boosts_is_clean() {
    let src = include_str!("../examples/boosts.rrl");
    let (_, r) = check_source(src);
    assert!(r.diagnostics.is_empty(), "boosts.rrl:\n{}", show(src));
}

const HEAD: &str = "plugin \"T\" for system\nversion 1\n";

/// The first error, as "line:col message".
fn first_error(body: &str) -> String {
    let src = format!("{HEAD}{body}");
    let (_, r) = check_source(&src);
    let d = r.diagnostics.iter().find(|d| d.severity == Severity::Error).unwrap_or_else(|| panic!("expected an error in:\n{src}\ngot:\n{}", show(&src)));
    format!("{}:{} {}", d.line, d.col, d.message)
}

fn has_error(body: &str, needle: &str) {
    let src = format!("{HEAD}{body}");
    let all = show(&src);
    assert!(all.contains(needle), "expected {needle:?} in:\n{src}\ngot:\n{all}");
}

#[test]
fn mixed_and_or_needs_brackets() {
    has_error("rule \"x\"\nwhen message\nif member.is_bot and member.is_admin or member.is_booster\nthen delete\n", "Add brackets");
    has_error("rule \"x\"\nwhen message\nif member.is_bot\nand member.is_admin\nor member.is_booster\nthen delete\n", "lines are mixed");
}

#[test]
fn types_are_checked() {
    has_error("input every: duration = 1d \"Every\"\nrule \"x\"\nwhen message\nif message.length > input.every\nthen delete\n", "Can't compare a number with a duration");
    has_error("store member.n: number = 0\nrule \"x\"\nwhen message\nthen set member.n = \"hi\"\n", "This stores a number, but the value is text");
}

#[test]
fn event_names_are_checked() {
    has_error("rule \"x\"\nwhen timer \"t\"\nthen react :fire:\n", "`react` needs a message");
    has_error("rule \"x\"\nwhen boost\nif message.length > 3\nthen log \"a\"\n", "`message` isn't available in a `boost` rule");
    has_error("rule \"x\"\nwhen command \"nope\"\nthen reply \"a\"\n", "There's no command \"nope\"");
}

#[test]
fn roles_come_from_inputs() {
    has_error("command \"r\" \"R\"\n  option role: role \"Role\" required\nrule \"x\"\nwhen command \"r\"\nthen give role option.role\n", "Roles must come from an input");
}

#[test]
fn unknown_names_suggest() {
    has_error("input channels: channels \"C\"\nrule \"x\"\nwhen message in input.chanels\nthen delete\n", "Did you mean `channels`?");
}

#[test]
fn errors_point_at_the_spot() {
    assert_eq!(first_error("rule \"x\"\nwhen message\nthen\n  set member.nope = 1\n"), "6:3 `set` only changes stored values: `set member.streak = 0`. Declare them with `store`.");
    assert!(first_error("rule \"x\"\nwhen message\nthen\n\treply \"a\"\n").starts_with("6:1 Tabs"));
}

#[test]
fn else_lines_up_with_if() {
    let ok = "store member.n: number = 0\nrule \"x\"\nwhen message\nthen\n  if member.n > 1\n    react :a:\n  else if member.n = 1\n    react :b:\n  else\n    react :c:\n";
    let src = format!("{HEAD}{ok}");
    assert!(check_source(&src).1.ok(), "{}", show(&src));
    has_error("rule \"x\"\nwhen message\nthen\n  react :a:\n  else\n    react :b:\n", "has no `if` above it");
}

#[test]
fn if_depth_is_limited() {
    has_error(
        "rule \"x\"\nwhen message\nthen\n  if on\n    if on\n      if on\n        if on\n          react :a:\n",
        "nested 3 deep at most",
    );
}

#[test]
fn warnings_for_unused_things() {
    let src = format!("{HEAD}input a: number = 1 \"A\"\nrule \"x\"\nwhen member_join\nthen start timer \"t\" after 1d\n");
    let all = show(&src);
    assert!(all.contains("The input `a` is never used"), "{all}");
    assert!(all.contains("The timer \"t\" is started but no"), "{all}");
}

#[test]
fn header_is_required() {
    let (_, r) = check_source("rule \"x\"\nwhen message\nthen delete\n");
    assert!(r.diagnostics.iter().any(|d| d.message.contains("starts with its header")));
}

#[test]
fn test_only_names() {
    has_error("rule \"x\"\nwhen message\nif channel = channel \"general\"\nthen delete\n", "Expected the end of the line");
}

#[test]
fn ban_is_refused() {
    has_error("rule \"x\"\nwhen message\nthen ban\n", "Plugins can't ban members");
}

#[test]
fn every_broken_item_is_reported() {
    // Three broken items, each reported at its own line; the good rule between them doesn't hide anything.
    let src = format!("{HEAD}rule \"a\"\nwhen message\nthen\n  if member.is_\n\nrule \"ok\"\nwhen message\nthen react :a:\n\ninput x channel \"X\"\n\nrule \"b\"\nwhen message\nthen give thing\n");
    let (p, r) = check_source(&src);
    assert!(p.is_none());
    let lines: Vec<usize> = r.diagnostics.iter().map(|d| d.line).collect();
    assert_eq!(lines, vec![6, 12, 16], "{}", show(&src));
}
