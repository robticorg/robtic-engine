//! The checker: every name exists, every type fits, every event only uses what it has, limits hold. It also works out
//! the plugin's permissions from what the code does (`robtic_rules.md` §23–§26).

use crate::ast::*;
use crate::{Diagnostic, Report};
use std::collections::{BTreeMap, HashMap, HashSet};

// ── types ─────────────────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum Ty {
    Number,
    Percent,
    Duration,
    Time,
    Date,
    Text,
    Bool,
    Color,
    Emoji,
    /// An uploaded picture (its URL).
    Image,
    Role,
    Channel,
    Member,
    List(Box<Ty>),
    /// A table input, by name.
    Table(String),
    Message,
    Server,
    Inputs,
    Lists,
    Options,
    Answers,
    /// A row of a table input (`row` in `row_added` / `row_edited` / `row_removed` rules), by the table's name.
    Row(String),
    /// Something already reported: matches anything, so one mistake gives one error.
    Unknown,
}

impl Ty {
    fn list(t: Ty) -> Ty {
        Ty::List(Box::new(t))
    }
    fn fits(&self, other: &Ty) -> bool {
        match (self, other) {
            (Ty::Unknown, _) | (_, Ty::Unknown) => true,
            (Ty::List(a), Ty::List(b)) => a.fits(b),
            _ => self == other,
        }
    }
    fn is_ordered(&self) -> bool {
        matches!(self, Ty::Number | Ty::Percent | Ty::Duration | Ty::Time | Ty::Date | Ty::Unknown)
    }
    pub fn describe(&self) -> String {
        match self {
            Ty::Number => "a number".into(),
            Ty::Percent => "a percent".into(),
            Ty::Duration => "a duration".into(),
            Ty::Time => "a time".into(),
            Ty::Date => "a date".into(),
            Ty::Text => "text".into(),
            Ty::Bool => "yes/no".into(),
            Ty::Color => "a colour".into(),
            Ty::Emoji => "an emoji".into(),
            Ty::Image => "an image".into(),
            Ty::Role => "a role".into(),
            Ty::Channel => "a channel".into(),
            Ty::Member => "a member".into(),
            Ty::List(t) => format!("a list of {}", t.describe().trim_start_matches("a ").trim_start_matches("an ")),
            Ty::Table(_) => "a table".into(),
            Ty::Message => "the message".into(),
            Ty::Server => "the server".into(),
            Ty::Inputs => "`input`".into(),
            Ty::Lists => "`list`".into(),
            Ty::Options => "`option`".into(),
            Ty::Answers => "`answer`".into(),
            Ty::Row(_) => "a row".into(),
            Ty::Unknown => "a value".into(),
        }
    }
}

fn input_ty(i: &Input) -> Option<Ty> {
    Some(match i.ty.as_str() {
        "text" => Ty::Text,
        "number" => Ty::Number,
        "percent" => Ty::Percent,
        "duration" => Ty::Duration,
        "bool" => Ty::Bool,
        "color" => Ty::Color,
        "emoji" => Ty::Emoji,
        "image" => Ty::Image,
        "role" => Ty::Role,
        "roles" => Ty::list(Ty::Role),
        "channel" => Ty::Channel,
        "channels" => Ty::list(Ty::Channel),
        "words" => Ty::list(Ty::Text),
        "table" => Ty::Table(i.name.clone()),
        _ => return None,
    })
}

fn simple_ty(name: &str, allowed: &[&str]) -> Option<Ty> {
    if !allowed.contains(&name) {
        return None;
    }
    Some(match name {
        "text" | "long_text" => Ty::Text,
        "number" => Ty::Number,
        "percent" => Ty::Percent,
        "duration" => Ty::Duration,
        "time" => Ty::Time,
        "date" => Ty::Date,
        "bool" => Ty::Bool,
        "role" => Ty::Role,
        "channel" => Ty::Channel,
        "member" => Ty::Member,
        "emoji" => Ty::Emoji,
        "image" => Ty::Image,
        _ => return None,
    })
}

const STORE_TYPES: &[&str] = &["number", "text", "bool", "duration", "time", "date"];
const OPTION_TYPES: &[&str] = &["text", "number", "bool", "member", "role", "channel", "duration"];
const FIELD_TYPES: &[&str] = &["text", "long_text", "number"];
const COLUMN_TYPES: &[&str] = &["text", "number", "duration", "role", "channel", "emoji", "member", "image"];
const BOTS: &[&str] = &["system", "ticket", "staff", "guard", "voice"];

// ── events ────────────────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, Default)]
struct EventInfo {
    message: bool,
    member: bool,
    channel: bool,
    option: bool,
    answer: bool,
    value: bool,
    emoji: bool,
    minutes: bool,
    /// `row`: a row of a table input the server added, edited or removed on the settings page.
    row: bool,
    /// Needs a name: `command "x"`.
    named: bool,
    /// `reply … private`, `show form` work here.
    interactive: bool,
}

fn event_info(kind: &str) -> Option<EventInfo> {
    let e = EventInfo::default();
    Some(match kind {
        "message" | "message_edit" => EventInfo { message: true, member: true, channel: true, ..e },
        "member_join" | "member_leave" | "member_update" | "boost" | "boost_end" | "tag_change" => EventInfo { member: true, ..e },
        "reaction_add" | "reaction_remove" => EventInfo { message: true, member: true, channel: true, emoji: true, ..e },
        "voice_join" => EventInfo { member: true, channel: true, ..e },
        "voice_leave" => EventInfo { member: true, channel: true, minutes: true, ..e },
        "command" => EventInfo { member: true, channel: true, option: true, named: true, interactive: true, ..e },
        "button" | "select" => EventInfo { member: true, channel: true, message: true, value: true, named: true, interactive: true, ..e },
        "form" => EventInfo { member: true, channel: true, answer: true, named: true, interactive: true, ..e },
        "timer" => EventInfo { member: true, named: true, ..e },
        "row_added" | "row_edited" | "row_removed" => EventInfo { row: true, named: true, ..e },
        "schedule" => e,
        _ => return None,
    })
}

const EVENTS: &str = "message, message_edit, member_join, member_leave, member_update, boost, boost_end, tag_change, reaction_add, reaction_remove, voice_join, voice_leave, command, button, select, form, timer, schedule, row_added, row_edited, row_removed";

#[derive(Debug, Clone, Default)]
struct Ctx {
    event: String,
    info: EventInfo,
    command: Option<String>,
    form: Option<String>,
    /// The table input a row event is about.
    table: Option<String>,
    lets: HashMap<String, Ty>,
    in_test: bool,
    in_input_default: bool,
    top_row: bool,
    checks: Vec<String>,
    depth: usize,
}

impl Ctx {
    fn for_event(ev: &Event, info: EventInfo) -> Self {
        Ctx {
            event: ev.kind.clone(),
            info,
            command: if ev.kind == "command" { ev.arg.clone() } else { None },
            form: if ev.kind == "form" { ev.arg.clone() } else { None },
            table: if ev.kind.starts_with("row_") { ev.arg.clone() } else { None },
            ..Default::default()
        }
    }
    /// Tests, migrations and declarations: the member, the server, inputs and storage.
    fn plain(in_test: bool) -> Self {
        Ctx { event: if in_test { "test".into() } else { "migrate".into() }, info: EventInfo { member: true, ..Default::default() }, in_test, ..Default::default() }
    }
}

// ── permissions, in the order they're shown ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Perm {
    StoreMember,
    StoreServer,
    Commands,
    Send,
    React,
    Dm,
    Roles,
    Points,
    Schedule,
    Moderate,
}

// ── the checker ───────────────────────────────────────────────────────────────────────────────────

struct Checker<'a> {
    p: &'a Plugin,
    out: Vec<Diagnostic>,
    inputs: HashMap<&'a str, &'a Input>,
    member_store: HashMap<&'a str, &'a Store>,
    server_store: HashMap<&'a str, &'a Store>,
    row_store: HashMap<&'a str, &'a Store>,
    /// Buttons posted in a row rule carry that row: button id → table.
    button_tables: HashMap<String, String>,
    checks: HashMap<&'a str, &'a Check>,
    lists: HashMap<&'a str, &'a ListDecl>,
    commands: HashMap<&'a str, &'a Command>,
    forms: HashMap<&'a str, &'a Form>,
    used_inputs: HashSet<String>,
    used_stores: HashSet<(Scope, String)>,
    used_checks: HashSet<String>,
    used_lists: HashSet<String>,
    timers_started: BTreeMap<String, Span>,
    timers_handled: BTreeMap<String, Span>,
    buttons: BTreeMap<String, Span>,
    button_rules: HashSet<String>,
    command_rules: HashSet<String>,
    form_shown: HashSet<String>,
    regex: usize,
    perms: BTreeMap<Perm, String>,
    filtered_reads: bool,
    unfiltered_reads: bool,
}

pub fn check(p: &Plugin) -> Report {
    let mut c = Checker {
        p,
        out: vec![],
        inputs: HashMap::new(),
        member_store: HashMap::new(),
        server_store: HashMap::new(),
        row_store: HashMap::new(),
        button_tables: HashMap::new(),
        checks: HashMap::new(),
        lists: HashMap::new(),
        commands: HashMap::new(),
        forms: HashMap::new(),
        used_inputs: HashSet::new(),
        used_stores: HashSet::new(),
        used_checks: HashSet::new(),
        used_lists: HashSet::new(),
        timers_started: BTreeMap::new(),
        timers_handled: BTreeMap::new(),
        buttons: BTreeMap::new(),
        button_rules: HashSet::new(),
        command_rules: HashSet::new(),
        form_shown: HashSet::new(),
        regex: 0,
        perms: BTreeMap::new(),
        filtered_reads: false,
        unfiltered_reads: false,
    };
    c.run();
    let mut diagnostics = c.out;
    diagnostics.sort_by_key(|d| (d.line, d.col, d.severity as u8));
    diagnostics.dedup();
    let mut permissions: Vec<String> = c.perms.into_values().collect();
    if c.unfiltered_reads || c.filtered_reads {
        let read = if c.unfiltered_reads { "Read messages in every channel it can see" } else { "Read messages in the channels you pick" };
        permissions.insert(0, read.into());
    }
    Report { diagnostics, permissions }
}

impl<'a> Checker<'a> {
    fn error(&mut self, s: Span, m: impl Into<String>) {
        self.out.push(Diagnostic::error(s.line, s.col, m));
    }
    fn warn(&mut self, s: Span, m: impl Into<String>) {
        self.out.push(Diagnostic::warning(s.line, s.col, m));
    }
    fn perm(&mut self, p: Perm, text: impl Into<String>) {
        self.perms.entry(p).or_insert_with(|| text.into());
    }

    fn run(&mut self) {
        let p = self.p;
        self.header();
        self.declarations();
        for r in &p.rules {
            if r.when.kind.starts_with("row_") {
                if let Some(t) = &r.when.arg {
                    let mut ids = vec![];
                    button_ids(&r.then, &mut ids);
                    for id in ids {
                        self.button_tables.insert(id, t.clone());
                    }
                }
            }
        }
        for r in &p.rules {
            self.rule(r);
        }
        for t in &p.tests {
            self.test(t);
        }
        for m in &p.migrations {
            if m.from >= p.version {
                self.error(m.span, format!("`migrate from {}` must be older than this version ({}).", m.from, p.version));
            }
            let mut ctx = Ctx::plain(false);
            ctx.info.member = true;
            self.stmts(&m.body, &mut ctx);
        }
        for u in &p.uses {
            self.error(u.span, format!("Modules (`use \"{}\"`) aren't available yet.", u.module));
        }
        self.limits();
        self.unused();
        if !p.member_store().is_empty() {
            self.perm(Perm::StoreMember, "Store data for each member");
        }
        if !p.server_store().is_empty() {
            self.perm(Perm::StoreServer, "Store data for the server");
        }
        if !p.commands.is_empty() {
            let names: Vec<String> = p.commands.iter().map(|c| format!("/{}", c.name)).collect();
            self.perm(Perm::Commands, format!("Add the commands {}", names.join(", ")));
        }
    }

    fn header(&mut self) {
        let p = self.p;
        let mut seen: HashMap<&str, Span> = HashMap::new();
        for (k, s) in &p.header_spans {
            if seen.insert(k.as_str(), *s).is_some() {
                self.error(*s, format!("`{k}` is written twice."));
            }
        }
        match seen.get("plugin") {
            None => self.error(Span { line: 1, col: 1 }, "A plugin starts with its header: `plugin \"Name\" for system`."),
            Some(s) => {
                if p.name.trim().is_empty() || p.name.chars().count() > 40 {
                    self.error(*s, "The plugin's name must be 1 to 40 characters.");
                }
                if !BOTS.contains(&p.bot.as_str()) {
                    self.error(*s, format!("`{}` isn't a Robtic bot. Use system, ticket, staff, guard or voice.", p.bot));
                }
                if p.header_spans.first().map(|(k, _)| k.as_str()) != Some("plugin") {
                    self.error(*s, "The `plugin` line must come first.");
                }
            }
        }
        if !seen.contains_key("version") {
            self.error(Span { line: 1, col: 1 }, "Add a `version 1` line under the `plugin` line.");
        }
        if let Some(d) = &p.description {
            let mut ctx = Ctx::plain(false);
            ctx.in_input_default = true;
            self.expect_ty(d, &Ty::Text, &mut ctx, "The description");
        }
    }

    fn declarations(&mut self) {
        let p = self.p;
        let mut names: HashMap<String, Span> = HashMap::new();
        let mut dup = |c: &mut Self, kind: &str, name: &str, s: Span| {
            if let Some(first) = names.insert(format!("{kind}:{name}"), s) {
                c.error(s, format!("There's already a {kind} called `{name}` (line {}).", first.line));
            }
        };

        for i in &p.inputs {
            dup(self, "input", &i.name, i.span);
            self.inputs.insert(&i.name, i);
            let Some(ty) = input_ty(i) else {
                self.error(i.span, format!("`{}` isn't an input type. Use text, number, percent, duration, bool, color, emoji, image, role, roles, channel, channels, words or table.", i.ty));
                continue;
            };
            if i.ty == "table" {
                if i.columns.is_empty() {
                    self.error(i.span, "A table needs its columns on indented lines under it: `days: number \"Days\"`.");
                }
                let mut cols = HashSet::new();
                for col in &i.columns {
                    if !cols.insert(&col.name) {
                        self.error(col.span, format!("The column `{}` is written twice.", col.name));
                    }
                    if simple_ty(&col.ty, COLUMN_TYPES).is_none() {
                        self.error(col.span, format!("`{}` can't be a column. Use text, number, duration, role, channel, emoji, member or image.", col.ty));
                    }
                }
                if i.default.is_some() {
                    self.error(i.span, "A table can't have a default; the server adds the rows.");
                }
            } else if !i.columns.is_empty() {
                self.error(i.columns[0].span, "Only a `table` input has columns.");
            }
            if let Some(d) = &i.default {
                let mut ctx = Ctx::plain(false);
                ctx.in_input_default = true;
                let got = self.ty(d, &mut ctx);
                if matches!(i.ty.as_str(), "role" | "roles" | "channel" | "channels") {
                    self.error(d.span, "Roles and channels can't have a default; the server picks them.");
                } else if i.ty == "image" {
                    self.error(d.span, "An image can't have a default; the server uploads it.");
                } else if !got.fits(&ty) {
                    self.error(d.span, format!("The default for `{}` should be {}, not {}.", i.name, ty.describe(), got.describe()));
                }
            }
            let mut ctx = Ctx::plain(false);
            ctx.in_input_default = true;
            self.expect_ty(&i.label, &Ty::Text, &mut ctx, "The label");
        }

        for l in &p.lists {
            dup(self, "list", &l.name, l.span);
            self.lists.insert(&l.name, l);
            if l.items.is_empty() {
                self.warn(l.span, format!("The list `{}` is empty.", l.name));
            }
        }

        for s in &p.stores {
            let kind = match s.scope {
                Scope::Member => "member store",
                Scope::Server => "server store",
                Scope::Row => "row store",
            };
            dup(self, kind, &s.name, s.span);
            if s.scope == Scope::Row {
                self.row_store.insert(&s.name, s);
            } else if s.scope == Scope::Member {
                if BUILTIN_MEMBER.contains(&s.name.as_str()) {
                    self.error(s.span, format!("`member.{}` is already a member field. Pick another name.", s.name));
                }
                self.member_store.insert(&s.name, s);
            } else {
                if BUILTIN_SERVER.contains(&s.name.as_str()) {
                    self.error(s.span, format!("`server.{}` is already a server field. Pick another name.", s.name));
                }
                self.server_store.insert(&s.name, s);
            }
            match simple_ty(&s.ty, STORE_TYPES) {
                None => self.error(s.span, format!("`{}` can't be stored. Use number, text, bool, duration, time or date.", s.ty)),
                Some(ty) => {
                    if let Some(d) = &s.default {
                        let mut ctx = Ctx::plain(false);
                        let got = self.ty(d, &mut ctx);
                        if !got.fits(&ty) {
                            self.error(d.span, format!("The default for `{}` should be {}, not {}.", s.name, ty.describe(), got.describe()));
                        }
                    }
                }
            }
        }

        for c in &p.checks {
            dup(self, "check", &c.name, c.span);
            if RESERVED.contains(&c.name.as_str()) {
                self.error(c.span, format!("`{}` is a built-in name. Pick another name for the check.", c.name));
            }
            self.checks.insert(&c.name, c);
        }

        for cmd in &p.commands {
            dup(self, "command", &cmd.name, cmd.span);
            self.commands.insert(&cmd.name, cmd);
            if cmd.name.is_empty() || cmd.name.len() > 32 || !cmd.name.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_') {
                self.error(cmd.span, "Command names are 1 to 32 lowercase letters, digits, `-` or `_`.");
            }
            let mut ctx = Ctx::plain(false);
            ctx.in_input_default = true;
            self.expect_ty(&cmd.description, &Ty::Text, &mut ctx, "The description");
            let mut seen = HashSet::new();
            let mut optional_seen = false;
            for o in &cmd.options {
                if !seen.insert(&o.name) {
                    self.error(o.span, format!("The option `{}` is written twice.", o.name));
                }
                if simple_ty(&o.ty, OPTION_TYPES).is_none() {
                    self.error(o.span, format!("`{}` can't be an option. Use text, number, bool, member, role, channel or duration.", o.ty));
                }
                if o.required && optional_seen {
                    self.error(o.span, "Required options must come before optional ones (Discord's rule).");
                }
                optional_seen |= !o.required;
            }
            if cmd.options.len() > 10 {
                self.error(cmd.span, "At most 10 options per command.");
            }
        }

        for f in &p.forms {
            dup(self, "form", &f.id, f.span);
            self.forms.insert(&f.id, f);
            if f.fields.is_empty() || f.fields.len() > 5 {
                self.error(f.span, "A form has 1 to 5 fields.");
            }
            let mut seen = HashSet::new();
            for fl in &f.fields {
                if !seen.insert(&fl.name) {
                    self.error(fl.span, format!("The field `{}` is written twice.", fl.name));
                }
                if simple_ty(&fl.ty, FIELD_TYPES).is_none() {
                    self.error(fl.span, format!("`{}` can't be a form field. Use text, long_text or number.", fl.ty));
                }
            }
        }

        let mut rules = HashSet::new();
        for r in &p.rules {
            if !rules.insert(&r.name) {
                self.error(r.span, format!("There's already a rule called \"{}\".", r.name));
            }
        }
        let mut tests = HashSet::new();
        for t in &p.tests {
            if !tests.insert(&t.name) {
                self.error(t.span, format!("There's already a test called \"{}\".", t.name));
            }
        }
    }

    fn limits(&mut self) {
        let p = self.p;
        let s = p.span;
        let lim = |c: &mut Self, n: usize, max: usize, what: &str| {
            if n > max {
                c.error(s, format!("At most {max} {what} per plugin (this one has {n})."));
            }
        };
        lim(self, p.rules.len(), 30, "rules");
        lim(self, p.commands.len(), 5, "commands");
        lim(self, p.forms.len(), 3, "forms");
        lim(self, p.inputs.len(), 25, "inputs");
        lim(self, p.stores.len(), 20, "stored values");
        lim(self, p.lists.len(), 10, "lists");
        lim(self, p.lists.iter().map(|l| l.items.len()).sum(), 5000, "list entries");
        lim(self, self.regex, 50, "regex patterns");
        let schedules: Vec<&Rule> = p.rules.iter().filter(|r| r.when.kind == "schedule").collect();
        if schedules.len() > 1 {
            self.error(schedules[1].span, "Only one `schedule` per plugin. Use timers for anything per member.");
        }
    }

    fn unused(&mut self) {
        let p = self.p;
        for i in &p.inputs {
            if !self.used_inputs.contains(&i.name) {
                self.warn(i.span, format!("The input `{}` is never used.", i.name));
            }
        }
        for s in &p.stores {
            if !self.used_stores.contains(&(s.scope, s.name.clone())) {
                let scope = match s.scope {
                    Scope::Member => "member",
                    Scope::Server => "server",
                    Scope::Row => "row",
                };
                self.warn(s.span, format!("`{scope}.{}` is stored but never used.", s.name));
            }
        }
        for c in &p.checks {
            if !self.used_checks.contains(&c.name) {
                self.warn(c.span, format!("The check `{}` is never used.", c.name));
            }
        }
        for l in &p.lists {
            if !self.used_lists.contains(&l.name) {
                self.warn(l.span, format!("The list `{}` is never used.", l.name));
            }
        }
        let started = self.timers_started.clone();
        let handled = self.timers_handled.clone();
        for (name, s) in &handled {
            if !started.contains_key(name) {
                self.warn(*s, format!("The timer \"{name}\" is handled but never started."));
            }
        }
        for (name, s) in &started {
            if !handled.contains_key(name) {
                self.warn(*s, format!("The timer \"{name}\" is started but no `when timer \"{name}\"` rule handles it."));
            }
        }
        for (id, s) in self.buttons.clone() {
            if !self.button_rules.contains(&id) {
                self.warn(s, format!("Nothing handles the button \"{id}\". Add a `when button \"{id}\"` rule."));
            }
        }
        for cmd in &p.commands {
            if !self.command_rules.contains(&cmd.name) {
                self.warn(cmd.span, format!("The command \"{}\" has no rule. Add `when command \"{}\"`.", cmd.name, cmd.name));
            }
        }
        for f in &p.forms {
            if !self.form_shown.contains(&f.id) {
                self.warn(f.span, format!("The form \"{}\" is never shown. Use `show form \"{}\"`.", f.id, f.id));
            }
        }
    }

    // ── rules ─────────────────────────────────────────────────────────────────────────────────────

    fn rule(&mut self, r: &'a Rule) {
        let ev = &r.when;
        let Some(info) = event_info(&ev.kind) else {
            self.error(ev.span, format!("`{}` isn't an event. Events: {EVENTS}.", ev.kind));
            return;
        };
        let mut ctx = Ctx::for_event(ev, info);
        // A button posted in a row rule brings its row.
        if matches!(ev.kind.as_str(), "button" | "select") {
            if let Some(t) = ev.arg.as_ref().and_then(|a| self.button_tables.get(a)) {
                ctx.table = Some(t.clone());
                ctx.info.row = true;
            }
        }

        if info.named {
            match &ev.arg {
                None => self.error(ev.span, format!("Say which {}: `when {} \"name\"`.", ev.kind, ev.kind)),
                Some(name) => match ev.kind.as_str() {
                    "command" => {
                        self.command_rules.insert(name.clone());
                        if !self.commands.contains_key(name.as_str()) {
                            self.error(ev.span, format!("There's no command \"{name}\". Declare it with `command \"{name}\" \"Description\"`."));
                        }
                    }
                    "form" => {
                        if !self.forms.contains_key(name.as_str()) {
                            self.error(ev.span, format!("There's no form \"{name}\". Declare it with `form \"{name}\" \"Title\"`."));
                        }
                    }
                    "timer" => {
                        self.timers_handled.entry(name.clone()).or_insert(ev.span);
                    }
                    "row_added" | "row_edited" | "row_removed" => {
                        if !self.inputs.get(name.as_str()).is_some_and(|i| i.ty == "table") {
                            self.error(ev.span, format!("There's no table input \"{name}\". Rows come from a `table` input: `when {} \"partners\"`.", ev.kind));
                        }
                    }
                    _ => {
                        self.button_rules.insert(name.clone());
                    }
                },
            }
        } else if ev.arg.is_some() {
            self.error(ev.span, format!("`when {}` doesn't take a name.", ev.kind));
        }

        if ev.kind == "schedule" {
            self.perm(Perm::Schedule, "Run on a schedule");
            if ev.every.is_some_and(|e| e < 600.0) {
                self.error(ev.span, "A schedule runs at most every 10 minutes (`every 10m`).");
            }
            if let Some(at) = &ev.at {
                let ok = at.len() == 5 && at.as_bytes()[2] == b':' && at[..2].parse::<u8>().is_ok_and(|h| h < 24) && at[3..].parse::<u8>().is_ok_and(|m| m < 60);
                if !ok {
                    self.error(ev.span, "The time is written as \"HH:MM\" in UTC, like \"00:00\" or \"18:30\".");
                }
            }
        }

        if let Some(f) = &ev.filter {
            if !info.channel || ev.kind == "command" || info.named {
                self.error(f.span, format!("`when {} in …` doesn't work: this event has no channel to filter.", ev.kind));
            } else {
                let t = self.ty(f, &mut ctx);
                if !t.fits(&Ty::Channel) && !t.fits(&Ty::list(Ty::Channel)) {
                    self.error(f.span, format!("`in` needs a channel or a list of channels, not {}.", t.describe()));
                }
            }
        }
        if ev.kind == "message" || ev.kind == "message_edit" {
            if ev.filter.is_some() {
                self.filtered_reads = true;
            } else {
                self.unfiltered_reads = true;
            }
        }

        if let Some(c) = &r.conditions {
            self.expect_ty(c, &Ty::Bool, &mut ctx, "The condition");
        }
        if r.then.is_empty() {
            self.warn(r.span, "This rule does nothing.");
        }
        self.stmts(&r.then, &mut ctx);
    }

    fn stmts(&mut self, list: &'a [Stmt], ctx: &mut Ctx) {
        for s in list {
            self.stmt(s, ctx);
        }
    }

    fn stmt(&mut self, s: &'a Stmt, ctx: &mut Ctx) {
        match s {
            Stmt::Let { name, value, span } => {
                if RESERVED.contains(&name.as_str()) || self.checks.contains_key(name.as_str()) || ctx.lets.contains_key(name) {
                    self.error(*span, format!("`{name}` is already a name here. Pick another one."));
                }
                let t = self.ty(value, ctx);
                ctx.lets.insert(name.clone(), t);
            }
            Stmt::Set { target, value, span } => {
                let Some((scope, field, store_ty)) = self.store_target(target, ctx) else {
                    self.error(*span, "`set` only changes stored values: `set member.streak = 0`. Declare them with `store`.");
                    return;
                };
                let _ = (scope, field);
                let got = self.ty(value, ctx);
                if !got.fits(&store_ty) {
                    self.error(value.span, format!("This stores {}, but the value is {}.", store_ty.describe(), got.describe()));
                }
            }
            Stmt::Clear { target, span } => {
                if self.store_target(target, ctx).is_none() {
                    let t = self.ty(target, ctx);
                    if !t.fits(&Ty::Member) {
                        self.error(*span, "`clear` takes a stored value (`clear member.streak`) or a member (`clear member`).");
                    } else if self.p.member_store().is_empty() {
                        self.error(*span, "`clear member` forgets stored values, but this plugin stores nothing per member.");
                    }
                }
            }
            Stmt::If { cond, then, otherwise, span, .. } => {
                ctx.depth += 1;
                if ctx.depth > 3 {
                    self.error(*span, "`if` can be nested 3 deep at most. Split this into another rule or a check.");
                }
                self.expect_ty(cond, &Ty::Bool, ctx, "The condition");
                self.stmts(then, ctx);
                self.stmts(otherwise, ctx);
                ctx.depth -= 1;
            }
            Stmt::Action(a) => self.action(a, ctx),
        }
    }

    /// `member.x`, `option.user.x`, `server.x` where x is stored: (scope, name, type).
    fn store_target(&mut self, e: &'a Expr, ctx: &mut Ctx) -> Option<(Scope, String, Ty)> {
        let ExprKind::Field { base, name } = &e.kind else { return None };
        let bt = self.ty(base, ctx);
        let (scope, st) = match bt {
            Ty::Member => (Scope::Member, self.member_store.get(name.as_str()).copied()?),
            Ty::Server => (Scope::Server, self.server_store.get(name.as_str()).copied()?),
            Ty::Row(_) => (Scope::Row, self.row_store.get(name.as_str()).copied()?),
            _ => return None,
        };
        let ty = simple_ty(&st.ty, STORE_TYPES).unwrap_or(Ty::Unknown);
        self.used_stores.insert((scope, name.clone()));
        Some((scope, name.clone(), ty))
    }

    fn need(&mut self, ctx: &Ctx, what: bool, span: Span, name: &str) -> bool {
        if !what {
            self.error(span, format!("`{name}` needs {}, and a `{}` rule doesn't have one.", needs_word(name), ctx.event));
        }
        what
    }

    fn member_target(&mut self, a: &'a Action, ctx: &mut Ctx) {
        match &a.target {
            Some(t) => {
                self.expect_ty(t, &Ty::Member, ctx, "The member");
            }
            None => {
                if !ctx.info.member {
                    self.error(a.span, format!("A `{}` rule has no member. Say who: `… to option.user`.", ctx.event));
                }
            }
        }
    }

    fn action(&mut self, a: &'a Action, ctx: &mut Ctx) {
        let k = a.kind.as_str();
        if let Some(m) = &a.message {
            self.message(m, ctx);
        }
        for b in &a.buttons {
            // The same button may be posted from several rules (a card posted and later edited): one handler.
            self.buttons.entry(b.id.clone()).or_insert(b.span);
            self.expect_ty(&b.label, &Ty::Text, ctx, "The button's label");
        }
        match k {
            "reply" => {
                self.perm(Perm::Send, "Send messages");
                if a.private && !ctx.info.interactive {
                    self.error(a.span, "`private` replies only work in command, button, select and form rules.");
                }
                if !ctx.info.interactive && !ctx.info.message {
                    self.error(a.span, format!("There's nothing to reply to in a `{}` rule. Use `send … to <channel>` or `dm`.", ctx.event));
                }
                if let Some(d) = &a.duration {
                    self.expect_ty(d, &Ty::Duration, ctx, "How long it stays");
                }
            }
            "send" => {
                self.perm(Perm::Send, "Send messages");
                if let Some(t) = &a.target {
                    self.expect_ty(t, &Ty::Channel, ctx, "Where to send it");
                }
                // `as row.post`: the message is kept there, and sending again edits it.
                if let Some(v) = &a.value {
                    match self.store_target(v, ctx) {
                        Some((_, _, Ty::Text)) | Some((_, _, Ty::Unknown)) => {}
                        _ => self.error(v.span, "`as` keeps the message in a stored text value, like `as row.post` (`store row.post: text`)."),
                    }
                }
            }
            "dm" => {
                self.perm(Perm::Dm, "Send direct messages");
                if let Some(t) = &a.target {
                    self.expect_ty(t, &Ty::Member, ctx, "Who to message");
                }
            }
            "react" => {
                self.perm(Perm::React, "React to messages");
                self.need(ctx, ctx.info.message, a.span, "react");
                if let Some(v) = &a.value {
                    self.expect_ty(v, &Ty::Emoji, ctx, "The reaction");
                }
            }
            "give_role" | "take_role" => {
                self.perm(Perm::Roles, "Give and take the roles you choose");
                if let Some(v) = &a.value {
                    self.expect_ty(v, &Ty::Role, ctx, "The role");
                    if !from_input(v) {
                        self.error(v.span, "Roles must come from an input, so the server chooses them: `give role input.vip`.");
                    }
                }
                if let Some(d) = &a.duration {
                    self.expect_ty(d, &Ty::Duration, ctx, "How long");
                    self.max_30d(d);
                }
                self.member_target(a, ctx);
            }
            "tier_roles" => {
                self.perm(Perm::Roles, "Give and take the roles you choose");
                if let Some(v) = &a.value {
                    let t = self.ty(v, ctx);
                    match &t {
                        Ty::Table(name) => {
                            let i = self.inputs[name.as_str()];
                            let has_role = i.columns.iter().any(|c| c.ty == "role");
                            let has_num = i.columns.iter().any(|c| c.ty == "number");
                            if !has_role || !has_num {
                                self.error(v.span, "`tier roles` needs a table with a `number` column and a `role` column.");
                            }
                        }
                        Ty::Unknown => {}
                        other => self.error(v.span, format!("`tier roles` takes a table input, not {}.", other.describe())),
                    }
                }
                if let Some(e) = &a.extra {
                    self.expect_ty(e, &Ty::Number, ctx, "The number reached");
                }
                self.member_target(a, ctx);
            }
            "give_points" => {
                self.perm(Perm::Points, "Give Points");
                if let Some(v) = &a.value {
                    self.expect_ty(v, &Ty::Number, ctx, "The amount");
                }
                if let Some(e) = &a.extra {
                    self.expect_ty(e, &Ty::Text, ctx, "The reason");
                }
                self.member_target(a, ctx);
            }
            "start_timer" | "stop_timer" => {
                let name = a.name.clone().unwrap_or_default();
                if k == "start_timer" {
                    self.timers_started.entry(name).or_insert(a.span);
                    if let Some(d) = &a.duration {
                        self.expect_ty(d, &Ty::Duration, ctx, "How long");
                        self.max_30d(d);
                    }
                }
                // `… for server`: one timer for the whole server (its rule has no member).
                let for_server = a.target.as_ref().is_some_and(|t| matches!(&t.kind, ExprKind::Name { name } if name == "server"));
                if !for_server {
                    self.member_target(a, ctx);
                }
            }
            "update" => {
                self.perm(Perm::Send, "Send messages");
                if !matches!(ctx.event.as_str(), "button" | "select") {
                    self.error(a.span, "`update` replaces the message whose button or menu was used, so it only works in button and select rules.");
                }
            }
            "show_form" => {
                let id = a.name.clone().unwrap_or_default();
                self.form_shown.insert(id.clone());
                if !self.forms.contains_key(id.as_str()) {
                    self.error(a.span, format!("There's no form \"{id}\"."));
                }
                if !matches!(ctx.event.as_str(), "command" | "button" | "select") {
                    self.error(a.span, "A form can only be shown from a command, button or select rule.");
                }
            }
            "delete" => match &a.value {
                // `delete row.post`: a message the plugin posted and kept.
                Some(v) => self.expect_ty(v, &Ty::Text, ctx, "The message to delete"),
                None => {
                    self.perm(Perm::Moderate, "Moderate members (delete messages, warn, mute…)");
                    self.need(ctx, ctx.info.message, a.span, "delete");
                }
            },
            "warn" | "jail" | "alert" | "mute" | "timeout" | "strike" | "slowmode" | "lock" => {
                self.perm(Perm::Moderate, "Moderate members (delete messages, warn, mute…)");
                if matches!(k, "warn" | "jail" | "mute" | "timeout" | "strike") {
                    self.need(ctx, ctx.info.member, a.span, k);
                }
                if matches!(k, "slowmode" | "lock") {
                    self.need(ctx, ctx.info.channel, a.span, k);
                }
                if let Some(v) = &a.value {
                    self.expect_ty(v, &Ty::Text, ctx, "The reason");
                }
                if let Some(d) = &a.duration {
                    self.expect_ty(d, &Ty::Duration, ctx, "How long");
                    self.max_30d(d);
                }
                if let Some(e) = &a.extra {
                    self.expect_ty(e, &Ty::Duration, ctx, "How long");
                }
            }
            "log" => {
                if let Some(v) = &a.value {
                    self.ty(v, ctx);
                }
            }
            _ => self.error(a.span, format!("`{k}` isn't an action.")),
        }
    }

    fn max_30d(&mut self, d: &Expr) {
        if let ExprKind::Duration { v } = d.kind {
            if v > 30.0 * 86400.0 {
                self.error(d.span, "At most 30 days.");
            }
        }
    }

    fn message(&mut self, m: &'a Message, ctx: &mut Ctx) {
        match m {
            Message::Text { text } => self.expect_ty(text, &Ty::Text, ctx, "The message"),
            Message::Embed { fields } | Message::Components { fields } => {
                let what = if matches!(m, Message::Embed { .. }) { "embed" } else { "components message" };
                let mut seen = HashSet::new();
                for f in fields {
                    if !seen.insert(f.name.as_str()) {
                        self.error(f.span, format!("`{}` is written twice in this {what}.", f.name));
                    }
                    match f.name.as_str() {
                        "title" | "text" | "footer" => self.expect_ty(&f.value, &Ty::Text, ctx, &format!("The {what}'s `{}`", f.name)),
                        "color" => self.expect_ty(&f.value, &Ty::Color, ctx, &format!("The {what}'s `color`")),
                        // A picture: an `image` input, or a link in text.
                        "image" | "thumbnail" => {
                            let t = self.ty(&f.value, ctx);
                            if !t.fits(&Ty::Image) && !t.fits(&Ty::Text) {
                                self.error(f.value.span, format!("The {what}'s `{}` should be an image or a link, not {}.", f.name, t.describe()));
                            }
                        }
                        other => self.error(f.span, format!("`{other}` isn't a field here. Use title, text, footer, color, image or thumbnail.")),
                    }
                }
            }
        }
    }

    // ── tests ─────────────────────────────────────────────────────────────────────────────────────

    fn test(&mut self, t: &'a Test) {
        let mut ctx = Ctx::plain(true);
        if t.steps.is_empty() {
            self.warn(t.span, "This test has no steps.");
        }
        for step in &t.steps {
            match step {
                TestStep::Given { target, value, span } => {
                    let tt = self.given_target(target, &mut ctx, *span);
                    let vt = self.ty(value, &mut ctx);
                    if !vt.fits(&tt) {
                        self.error(value.span, format!("This is {}, but the value is {}.", tt.describe(), vt.describe()));
                    }
                }
                TestStep::Let { name, value, span } => {
                    if RESERVED.contains(&name.as_str()) || ctx.lets.contains_key(name) {
                        self.error(*span, format!("`{name}` is already a name here."));
                    }
                    let t = self.ty(value, &mut ctx);
                    ctx.lets.insert(name.clone(), t);
                }
                TestStep::When { event, arg, channel, by, with, span } => {
                    let Some(info) = event_info(event) else {
                        self.error(*span, format!("`{event}` isn't an event."));
                        continue;
                    };
                    if event != "message" && event != "message_edit" {
                        if info.named && arg.is_none() {
                            self.error(*span, format!("Say which {event}: `when {event} \"name\"`."));
                        }
                        if let Some(a) = arg {
                            match event.as_str() {
                                "command" if !self.commands.contains_key(a.as_str()) => self.error(*span, format!("There's no command \"{a}\".")),
                                "form" if !self.forms.contains_key(a.as_str()) => self.error(*span, format!("There's no form \"{a}\".")),
                                "row_added" | "row_edited" | "row_removed" if !self.inputs.get(a.as_str()).is_some_and(|i| i.ty == "table") => self.error(*span, format!("There's no table input \"{a}\".")),
                                _ if !info.named => self.error(*span, format!("`when {event}` doesn't take a name.")),
                                _ => {}
                            }
                        }
                    }
                    if let Some(c) = channel {
                        self.expect_ty(c, &Ty::Channel, &mut ctx, "The channel");
                    }
                    if let Some(b) = by {
                        self.expect_ty(b, &Ty::Member, &mut ctx, "Who does it");
                    }
                    for (k, v) in with {
                        let want = match event.as_str() {
                            "command" => arg.as_deref().and_then(|c| self.commands.get(c)).and_then(|c| c.options.iter().find(|o| &o.name == k)).map(|o| simple_ty(&o.ty, OPTION_TYPES).unwrap_or(Ty::Unknown)),
                            "form" => arg.as_deref().and_then(|f| self.forms.get(f)).and_then(|f| f.fields.iter().find(|o| &o.name == k)).map(|o| simple_ty(&o.ty, FIELD_TYPES).unwrap_or(Ty::Unknown)),
                            "row_added" | "row_edited" | "row_removed" => arg.as_deref().and_then(|t| self.inputs.get(t)).and_then(|i| i.columns.iter().find(|c| &c.name == k)).map(|c| simple_ty(&c.ty, COLUMN_TYPES).unwrap_or(Ty::Unknown)),
                            _ => Some(Ty::Unknown),
                        };
                        match want {
                            None => self.error(v.span, format!("`{k}` isn't an option of this {event}.")),
                            Some(w) => self.expect_ty(v, &w, &mut ctx, &format!("`{k}`")),
                        }
                    }
                }
                TestStep::Wait { duration, .. } => self.expect_ty(duration, &Ty::Duration, &mut ctx, "How long to wait"),
                TestStep::Expect { cond, .. } => self.expect_ty(cond, &Ty::Bool, &mut ctx, "What's expected"),
                TestStep::ExpectAction { action, contains, span } => {
                    if action == "nothing" && contains.is_some() {
                        self.error(*span, "`expect nothing` can't have `contains`.");
                    }
                }
            }
        }
    }

    /// What `given` can set: inputs, stored values, and (in tests only) member fields like `is_admin`.
    fn given_target(&mut self, e: &'a Expr, ctx: &mut Ctx, span: Span) -> Ty {
        if let Some((_, _, t)) = self.store_target(e, ctx) {
            return t;
        }
        match &e.kind {
            ExprKind::Field { .. } => self.ty(e, ctx),
            _ => {
                self.error(span, "`given` sets an input, a stored value or a member field: `given member.streak = 3`.");
                Ty::Unknown
            }
        }
    }

    // ── expressions ───────────────────────────────────────────────────────────────────────────────

    fn expect_ty(&mut self, e: &'a Expr, want: &Ty, ctx: &mut Ctx, what: &str) {
        let got = self.ty(e, ctx);
        if !got.fits(want) {
            self.error(e.span, format!("{what} should be {}, not {}.", want.describe(), got.describe()));
        }
    }

    fn ty(&mut self, e: &'a Expr, ctx: &mut Ctx) -> Ty {
        match &e.kind {
            ExprKind::Number { .. } => Ty::Number,
            ExprKind::Percent { .. } => Ty::Percent,
            ExprKind::Duration { .. } => Ty::Duration,
            ExprKind::Bool { .. } => Ty::Bool,
            ExprKind::Color { .. } => Ty::Color,
            ExprKind::Emoji { .. } => Ty::Emoji,
            ExprKind::Now => Ty::Time,
            ExprKind::Today | ExprKind::Yesterday => Ty::Date,
            ExprKind::Here => {
                if !ctx.info.channel && !ctx.in_input_default {
                    self.error(e.span, format!("`here` is the event's channel, and a `{}` rule doesn't have one.", ctx.event));
                }
                Ty::Channel
            }
            ExprKind::Text { parts } => {
                if !ctx.in_input_default {
                    for p in parts {
                        if let TextPart::Expr { e } = p {
                            self.ty(e, ctx);
                        }
                    }
                }
                Ty::Text
            }
            ExprKind::Bilingual { en, ar } => {
                self.ty(en, ctx);
                self.ty(ar, ctx);
                Ty::Text
            }
            ExprKind::Entity { kind, .. } => {
                if !ctx.in_test {
                    self.error(e.span, format!("`{kind} \"…\"` only works in tests. In rules, roles and channels come from inputs."));
                }
                match kind.as_str() {
                    "member" => Ty::Member,
                    "channel" => Ty::Channel,
                    _ => Ty::Role,
                }
            }
            ExprKind::Name { name } => self.name(name, e.span, ctx),
            ExprKind::Field { base, name } => {
                let bt = self.ty(base, ctx);
                self.field(&bt, name, e.span, ctx)
            }
            ExprKind::Call { func, args } => self.call(func, args, e.span, ctx),
            ExprKind::List { items } => {
                let mut t = Ty::Unknown;
                for (n, it) in items.iter().enumerate() {
                    let it_t = self.ty(it, ctx);
                    if n == 0 {
                        t = it_t;
                    } else if !it_t.fits(&t) {
                        self.error(it.span, format!("Everything in a list must be the same kind: this is {}, the first is {}.", it_t.describe(), t.describe()));
                    }
                }
                Ty::list(t)
            }
            ExprKind::Neg { expr } => {
                let t = self.ty(expr, ctx);
                if !matches!(t, Ty::Number | Ty::Percent | Ty::Duration | Ty::Unknown) {
                    self.error(e.span, format!("`-` needs a number, not {}.", t.describe()));
                }
                t
            }
            ExprKind::Not { expr } => {
                self.expect_ty(expr, &Ty::Bool, ctx, "What follows `not`");
                Ty::Bool
            }
            ExprKind::Group { expr } => self.ty(expr, ctx),
            ExprKind::IfElse { cond, then, otherwise } => {
                self.expect_ty(cond, &Ty::Bool, ctx, "The condition");
                let a = self.ty(then, ctx);
                let b = self.ty(otherwise, ctx);
                if !a.fits(&b) {
                    self.error(otherwise.span, format!("Both sides of `if … then … else` must be the same kind: {} and {}.", a.describe(), b.describe()));
                }
                if a == Ty::Unknown {
                    b
                } else {
                    a
                }
            }
            ExprKind::Top { field, count, line } => {
                let ok = matches!(&field.kind, ExprKind::Field { base, name } if matches!(&base.kind, ExprKind::Name { name: b } if b == "member") && self.member_store.get(name.as_str()).is_some_and(|s| s.ty == "number"));
                if ok {
                    if let ExprKind::Field { name, .. } = &field.kind {
                        self.used_stores.insert((Scope::Member, name.clone()));
                    }
                } else {
                    self.error(field.span, "`top` ranks a stored number: `top(member.streak, 5)`.");
                }
                self.expect_ty(count, &Ty::Number, ctx, "How many");
                if let ExprKind::Number { v } = count.kind {
                    if !(1.0..=25.0).contains(&v) {
                        self.error(count.span, "`top` shows 1 to 25 members.");
                    }
                }
                let mut row = ctx.clone();
                row.top_row = true;
                for p in line {
                    if let TextPart::Expr { e } = p {
                        self.ty(e, &mut row);
                    }
                }
                Ty::Text
            }
            ExprKind::Binary { op, left, right } => self.binary(*op, left, right, e.span, ctx),
        }
    }

    fn name(&mut self, name: &str, span: Span, ctx: &mut Ctx) -> Ty {
        if let Some(t) = ctx.lets.get(name) {
            return t.clone();
        }
        if ctx.top_row {
            match name {
                "rank" | "value" => return Ty::Number,
                "name" | "mention" => return Ty::Text,
                _ => {}
            }
        }
        let i = ctx.info;
        let ev = ctx.event.clone();
        let missing = |c: &mut Self, what: &str| {
            c.error(span, format!("`{what}` isn't available in a `{ev}` rule."));
            Ty::Unknown
        };
        match name {
            "member" => {
                if i.member {
                    Ty::Member
                } else {
                    missing(self, name)
                }
            }
            "message" => {
                if i.message {
                    Ty::Message
                } else {
                    missing(self, name)
                }
            }
            "channel" => {
                if i.channel {
                    Ty::Channel
                } else {
                    missing(self, name)
                }
            }
            "option" => {
                if i.option {
                    Ty::Options
                } else {
                    missing(self, name)
                }
            }
            "answer" => {
                if i.answer {
                    Ty::Answers
                } else {
                    missing(self, name)
                }
            }
            "value" => {
                if i.value {
                    Ty::Text
                } else {
                    missing(self, name)
                }
            }
            "emoji" => {
                if i.emoji {
                    Ty::Emoji
                } else {
                    missing(self, name)
                }
            }
            "minutes" => {
                if i.minutes {
                    Ty::Number
                } else {
                    missing(self, name)
                }
            }
            "row" => match (&ctx.table, i.row) {
                (Some(t), true) => Ty::Row(t.clone()),
                (None, true) => Ty::Unknown,
                _ => missing(self, name),
            },
            "server" => Ty::Server,
            "input" => Ty::Inputs,
            "list" => Ty::Lists,
            _ => {
                if let Some(c) = self.checks.get(name).copied() {
                    self.used_checks.insert(name.to_string());
                    if ctx.checks.iter().any(|x| x == name) {
                        self.error(span, format!("The check `{name}` uses itself."));
                        return Ty::Bool;
                    }
                    ctx.checks.push(name.to_string());
                    let before = self.out.len();
                    self.expect_ty(&c.expr, &Ty::Bool, ctx, &format!("The check `{name}`"));
                    // Errors inside a check also point at where it's used.
                    let added: Vec<Diagnostic> = self.out[before..].iter().filter(|d| d.severity == crate::Severity::Error).cloned().collect();
                    for d in added {
                        if d.line != span.line {
                            self.error(span, format!("The check `{name}` can't be used here: {}", d.message));
                        }
                    }
                    ctx.checks.pop();
                    return Ty::Bool;
                }
                let hint = {
                    let mut known: Vec<&str> = vec!["member", "message", "channel", "server", "input", "option", "here", "now", "today"];
                    known.extend(self.checks.keys().copied());
                    known.extend(ctx.lets.keys().map(String::as_str));
                    suggest(name, &known)
                };
                self.error(span, format!("`{name}` isn't defined here.{hint}"));
                Ty::Unknown
            }
        }
    }

    fn field(&mut self, base: &Ty, name: &str, span: Span, ctx: &mut Ctx) -> Ty {
        match base {
            Ty::Unknown => Ty::Unknown,
            Ty::Member => match name {
                "id" | "name" | "mention" | "tag" => Ty::Text,
                "tag_before" => {
                    if !ctx.in_test && !matches!(ctx.event.as_str(), "member_update" | "tag_change") {
                        self.error(span, "`tag_before` only exists in `member_update` and `tag_change` rules.");
                    }
                    Ty::Text
                }
                "was_timed_out" => {
                    if !ctx.in_test && ctx.event != "member_update" {
                        self.error(span, "`was_timed_out` only exists in `member_update` rules.");
                    }
                    Ty::Bool
                }
                "is_bot" | "is_admin" | "is_booster" | "timed_out" => Ty::Bool,
                "avatar" => Ty::Text,
                "account_age" | "joined" => Ty::Duration,
                "roles" => Ty::list(Ty::Role),
                "level" | "warnings" => Ty::Number,
                _ => match self.member_store.get(name) {
                    Some(s) => {
                        self.used_stores.insert((Scope::Member, name.to_string()));
                        simple_ty(&s.ty, STORE_TYPES).unwrap_or(Ty::Unknown)
                    }
                    None => {
                        let hint = {
                            let mut known: Vec<&str> = BUILTIN_MEMBER.to_vec();
                            known.extend(self.member_store.keys().copied());
                            suggest(name, &known)
                        };
                        self.error(span, format!("Members don't have `{name}`.{hint} To remember something, add `store member.{name}: …`."));
                        Ty::Unknown
                    }
                },
            },
            Ty::Message => match name {
                "content" | "language" => Ty::Text,
                "length" | "words" | "lines" | "emoji_count" | "mention_count" | "role_mentions" | "link_count" | "invites" | "attachments" => Ty::Number,
                "caps_ratio" => Ty::Percent,
                "links" => Ty::list(Ty::Text),
                "has_image" | "is_reply" | "is_forwarded" => Ty::Bool,
                _ => {
                    self.error(span, format!("Messages don't have `{name}`.{}", suggest(name, BUILTIN_MESSAGE)));
                    Ty::Unknown
                }
            },
            Ty::Channel => match name {
                "id" | "name" | "mention" => Ty::Text,
                "is_nsfw" => Ty::Bool,
                _ => {
                    self.error(span, format!("Channels don't have `{name}`. They have id, name, mention, is_nsfw."));
                    Ty::Unknown
                }
            },
            Ty::Server => match name {
                "id" | "name" => Ty::Text,
                "member_count" | "boosts" | "boost_level" => Ty::Number,
                "raid_mode" => Ty::Bool,
                _ => match self.server_store.get(name) {
                    Some(s) => {
                        self.used_stores.insert((Scope::Server, name.to_string()));
                        simple_ty(&s.ty, STORE_TYPES).unwrap_or(Ty::Unknown)
                    }
                    None => {
                        self.error(span, format!("The server doesn't have `{name}`. To remember something, add `store server.{name}: …`."));
                        Ty::Unknown
                    }
                },
            },
            Ty::Inputs => match self.inputs.get(name) {
                Some(i) => {
                    self.used_inputs.insert(name.to_string());
                    input_ty(i).unwrap_or(Ty::Unknown)
                }
                None => {
                    let hint = suggest(name, &self.inputs.keys().copied().collect::<Vec<_>>());
                    self.error(span, format!("There's no input `{name}`.{hint}"));
                    Ty::Unknown
                }
            },
            Ty::Table(t) => {
                let i = self.inputs[t.as_str()];
                match i.columns.iter().find(|c| c.name == name) {
                    Some(c) => Ty::list(simple_ty(&c.ty, COLUMN_TYPES).unwrap_or(Ty::Unknown)),
                    None => {
                        let cols: Vec<&str> = i.columns.iter().map(|c| c.name.as_str()).collect();
                        self.error(span, format!("The table `{t}` has no column `{name}`. Its columns: {}.", cols.join(", ")));
                        Ty::Unknown
                    }
                }
            }
            Ty::Lists => match self.lists.get(name) {
                Some(_) => {
                    self.used_lists.insert(name.to_string());
                    Ty::list(Ty::Text)
                }
                None => {
                    self.error(span, format!("There's no list `{name}`. Declare it with `list {name} = [\"…\"]`."));
                    Ty::Unknown
                }
            },
            Ty::Options => {
                let cmd = ctx.command.as_deref().and_then(|c| self.commands.get(c).copied());
                match cmd.and_then(|c| c.options.iter().find(|o| o.name == name)) {
                    Some(o) => simple_ty(&o.ty, OPTION_TYPES).unwrap_or(Ty::Unknown),
                    None => {
                        if cmd.is_some() {
                            self.error(span, format!("This command has no option `{name}`."));
                        }
                        Ty::Unknown
                    }
                }
            }
            Ty::Row(t) => match self.inputs.get(t.as_str()).and_then(|i| i.columns.iter().find(|c| c.name == name)) {
                Some(c) => simple_ty(&c.ty, COLUMN_TYPES).unwrap_or(Ty::Unknown),
                None if self.row_store.contains_key(name) => {
                    self.used_stores.insert((Scope::Row, name.to_string()));
                    simple_ty(&self.row_store[name].ty, STORE_TYPES).unwrap_or(Ty::Unknown)
                }
                None => {
                    let cols: Vec<&str> = self.inputs.get(t.as_str()).map(|i| i.columns.iter().map(|c| c.name.as_str()).collect()).unwrap_or_default();
                    self.error(span, format!("The table `{t}` has no column `{name}`. Its columns: {}.", cols.join(", ")));
                    Ty::Unknown
                }
            },
            Ty::Answers => {
                let form = ctx.form.as_deref().and_then(|f| self.forms.get(f).copied());
                match form.and_then(|f| f.fields.iter().find(|o| o.name == name)) {
                    Some(o) => simple_ty(&o.ty, FIELD_TYPES).unwrap_or(Ty::Unknown),
                    None => {
                        if form.is_some() {
                            self.error(span, format!("This form has no field `{name}`."));
                        }
                        Ty::Unknown
                    }
                }
            }
            other => {
                self.error(span, format!("{} has no fields, so `.{name}` doesn't work.", capitalise(&other.describe())));
                Ty::Unknown
            }
        }
    }

    fn call(&mut self, func: &'a Expr, args: &'a [Expr], span: Span, ctx: &mut Ctx) -> Ty {
        // Methods: member.has_role(…), message.matches(…), server.joins(10s)…
        if let ExprKind::Field { base, name } = &func.kind {
            let bt = self.ty(base, ctx);
            let sig: Option<(Vec<Ty>, Ty)> = match (&bt, name.as_str()) {
                (Ty::Member, "has_role") => {
                    self.arity(args, 1, span, "has_role");
                    if let Some(a) = args.first() {
                        let t = self.ty(a, ctx);
                        if !t.fits(&Ty::Role) && !t.fits(&Ty::list(Ty::Role)) {
                            self.error(a.span, format!("`has_role` takes a role or a list of roles, not {}.", t.describe()));
                        }
                    }
                    return Ty::Bool;
                }
                (Ty::Member, "messages") | (Ty::Channel, "messages") | (Ty::Server, "joins") => Some((vec![Ty::Duration], Ty::Number)),
                (Ty::Member, "strikes") => Some((vec![Ty::Text, Ty::Duration], Ty::Number)),
                (Ty::Message, "matches") => {
                    self.arity(args, 1, span, "matches");
                    if let Some(a) = args.first() {
                        self.expect_ty(a, &Ty::Text, ctx, "The pattern");
                        self.regex_literal(a);
                    }
                    return Ty::Bool;
                }
                (Ty::Unknown, _) => return Ty::Unknown,
                _ => None,
            };
            let Some((params, ret)) = sig else {
                self.error(span, format!("{} has no `{name}(…)`.", capitalise(&bt.describe())));
                return Ty::Unknown;
            };
            self.arity(args, params.len(), span, name);
            for (a, p) in args.iter().zip(&params) {
                self.expect_ty(a, p, ctx, &format!("`{name}`'s value"));
            }
            return ret;
        }
        let ExprKind::Name { name } = &func.kind else {
            self.error(span, "Only functions and methods can be called with `( )`.");
            return Ty::Unknown;
        };
        let tys: Vec<Ty> = args.iter().map(|a| self.ty(a, ctx)).collect();
        let n = name.as_str();
        let numeric = |t: &Ty| matches!(t, Ty::Number | Ty::Duration | Ty::Percent | Ty::Unknown);
        match n {
            "max" | "min" => {
                self.arity(args, 2, span, n);
                if tys.len() == 2 {
                    if !numeric(&tys[0]) || !tys[0].fits(&tys[1]) {
                        self.error(span, format!("`{n}` compares two numbers or two durations of the same kind, not {} and {}.", tys[0].describe(), tys[1].describe()));
                    }
                    return tys[0].clone();
                }
                Ty::Unknown
            }
            "round" => {
                self.arity(args, 1, span, n);
                tys.first().cloned().unwrap_or(Ty::Unknown)
            }
            "random" => {
                self.arity(args, 2, span, n);
                for (a, t) in args.iter().zip(&tys) {
                    if !t.fits(&Ty::Number) {
                        self.error(a.span, "`random` takes two numbers.");
                    }
                }
                Ty::Number
            }
            "choose" => {
                if args.len() < 2 {
                    self.error(span, "`choose` needs at least two things to choose from.");
                }
                for (a, t) in args.iter().zip(&tys).skip(1) {
                    if !t.fits(&tys[0]) {
                        self.error(a.span, "Everything in `choose` must be the same kind.");
                    }
                }
                tys.first().cloned().unwrap_or(Ty::Unknown)
            }
            "lower" | "upper" | "normalize" => {
                self.arity(args, 1, span, n);
                if let (Some(a), Some(t)) = (args.first(), tys.first()) {
                    if !t.fits(&Ty::Text) {
                        self.error(a.span, format!("`{n}` takes text, not {}.", t.describe()));
                    }
                }
                Ty::Text
            }
            "length" => {
                self.arity(args, 1, span, n);
                if let (Some(a), Some(t)) = (args.first(), tys.first()) {
                    if !matches!(t, Ty::Text | Ty::List(_) | Ty::Unknown) {
                        self.error(a.span, format!("`length` takes text or a list, not {}.", t.describe()));
                    }
                }
                Ty::Number
            }
            "any_word" => {
                self.arity(args, 2, span, n);
                if tys.len() == 2 && (!tys[0].fits(&Ty::Text) || !tys[1].fits(&Ty::list(Ty::Text))) {
                    self.error(span, "`any_word` takes text and a list of words: `any_word(message.content, input.words)`.");
                }
                Ty::Bool
            }
            "lookup" => {
                self.arity(args, 3, span, n);
                if tys.len() == 3 {
                    match (&tys[0], &tys[1]) {
                        (Ty::List(v), Ty::List(k)) => {
                            if !tys[2].fits(k) {
                                self.error(args[2].span, format!("`lookup` looks for {} among the keys, not {}.", k.describe(), tys[2].describe()));
                            }
                            return (**v).clone();
                        }
                        (Ty::Unknown, _) | (_, Ty::Unknown) => return Ty::Unknown,
                        _ => self.error(span, "`lookup` takes two lists and a key: `lookup(input.milestones.points, input.milestones.days, member.streak)`."),
                    }
                }
                Ty::Unknown
            }
            "plural" => {
                self.arity(args, 3, span, n);
                if tys.len() == 3 && (!tys[0].fits(&Ty::Number) || !tys[1].fits(&Ty::Text) || !tys[2].fits(&Ty::Text)) {
                    self.error(span, "`plural` takes a number and two texts: `plural(n, \"day\", \"days\")`.");
                }
                Ty::Text
            }
            "top" => {
                self.error(span, "`top(…)` needs `as \"…\"` to say how each line looks.");
                Ty::Unknown
            }
            _ => {
                self.error(span, format!("`{n}` isn't a function.{}", suggest(n, FUNCTIONS)));
                Ty::Unknown
            }
        }
    }

    fn arity(&mut self, args: &[Expr], n: usize, span: Span, name: &str) {
        if args.len() != n {
            self.error(span, format!("`{name}` takes {n} value{}, not {}.", if n == 1 { "" } else { "s" }, args.len()));
        }
    }

    fn regex_literal(&mut self, e: &Expr) {
        self.regex += 1;
        if let ExprKind::Text { parts } = &e.kind {
            if let [TextPart::Lit { v }] = parts.as_slice() {
                if v.chars().count() > 260 {
                    self.error(e.span, "A pattern can be at most 260 characters.");
                } else if let Err(err) = regex::Regex::new(v) {
                    let first = err.to_string().lines().last().unwrap_or("invalid").trim().to_string();
                    self.error(e.span, format!("This pattern isn't valid: {first}"));
                }
            }
        }
    }

    fn binary(&mut self, op: BinOp, l: &'a Expr, r: &'a Expr, span: Span, ctx: &mut Ctx) -> Ty {
        let a = self.ty(l, ctx);
        let b = self.ty(r, ctx);
        use BinOp::*;
        use Ty as T;
        let unk = a == T::Unknown || b == T::Unknown;
        let bad = |c: &mut Self, msg: String| {
            c.error(span, msg);
            T::Unknown
        };
        match op {
            And => {
                if !a.fits(&T::Bool) {
                    self.error(l.span, format!("`and` joins yes/no conditions; this is {}.", a.describe()));
                }
                if !b.fits(&T::Bool) {
                    self.error(r.span, format!("`and` joins yes/no conditions; this is {}.", b.describe()));
                }
                T::Bool
            }
            Or => {
                if a.fits(&T::Bool) && b.fits(&T::Bool) {
                    return T::Bool;
                }
                // "or else": option.user or member
                if !a.fits(&b) {
                    return bad(self, format!("`a or b` needs both sides the same kind: {} and {}.", a.describe(), b.describe()));
                }
                if a == T::Unknown {
                    b
                } else {
                    a
                }
            }
            Eq | Ne => {
                if !a.fits(&b) {
                    return bad(self, format!("Can't compare {} with {}.", a.describe(), b.describe()));
                }
                T::Bool
            }
            Lt | Le | Gt | Ge => {
                if !unk && (!a.is_ordered() || a != b) {
                    return bad(self, format!("Can't compare {} with {} using `{}`.", a.describe(), b.describe(), op.word()));
                }
                T::Bool
            }
            Contains => {
                let ok = unk || (a == T::Text && b == T::Text) || matches!(&a, T::List(x) if x.fits(&b));
                if !ok {
                    return bad(self, format!("`contains` looks for text in text, or a thing in a list; not {} in {}.", b.describe(), a.describe()));
                }
                T::Bool
            }
            StartsWith | EndsWith => {
                if !unk && (a != T::Text || b != T::Text) {
                    return bad(self, format!("`{}` works on text.", op.word()));
                }
                T::Bool
            }
            Matches => {
                if !unk && (a != T::Text || b != T::Text) {
                    return bad(self, "`matches` checks text against a pattern in quotes.".into());
                }
                self.regex_literal(r);
                T::Bool
            }
            In | NotIn => {
                let ok = unk || matches!(&b, T::List(x) if x.fits(&a));
                if !ok {
                    return bad(self, format!("`{}` needs a list on the right: {} {} {}.", op.word(), a.describe(), op.word(), b.describe()));
                }
                T::Bool
            }
            AnyIn => {
                let ok = unk || matches!((&a, &b), (T::List(x), T::List(y)) if x.fits(y));
                if !ok {
                    return bad(self, "`any in` compares two lists: `message.links any in list.trusted`.".into());
                }
                T::Bool
            }
            Add | Sub | Mul | Div => {
                if unk {
                    return T::Unknown;
                }
                let res = match (op, &a, &b) {
                    (Add, T::Text, _) | (Add, _, T::Text) => Some(T::Text),
                    (_, T::Number, T::Number) => Some(T::Number),
                    (Add | Sub, T::Percent, T::Percent) => Some(T::Percent),
                    (Add | Sub, T::Duration, T::Duration) => Some(T::Duration),
                    (Add | Sub, T::Time, T::Duration) => Some(T::Time),
                    (Add, T::Duration, T::Time) => Some(T::Time),
                    (Sub, T::Time, T::Time) => Some(T::Duration),
                    (Add | Sub, T::Date, T::Duration) => Some(T::Date),
                    (Add, T::Duration, T::Date) => Some(T::Date),
                    (Sub, T::Date, T::Date) => Some(T::Duration),
                    (Mul | Div, T::Duration, T::Number) | (Mul, T::Number, T::Duration) => Some(T::Duration),
                    (Div, T::Duration, T::Duration) => Some(T::Number),
                    _ => None,
                };
                match res {
                    Some(t) => t,
                    None => bad(self, format!("Can't use `{}` with {} and {}.", op.word(), a.describe(), b.describe())),
                }
            }
        }
    }
}

impl Plugin {
    fn member_store(&self) -> Vec<&Store> {
        self.stores.iter().filter(|s| s.scope == Scope::Member).collect()
    }
    fn server_store(&self) -> Vec<&Store> {
        self.stores.iter().filter(|s| s.scope != Scope::Member).collect()
    }
}

const BUILTIN_MEMBER: &[&str] = &[
    "id", "name", "mention", "avatar", "tag", "tag_before", "was_timed_out", "is_bot", "is_admin", "is_booster", "timed_out", "account_age", "joined", "roles", "level", "warnings", "has_role", "messages", "strikes",
];
const BUILTIN_SERVER: &[&str] = &["id", "name", "member_count", "boosts", "boost_level", "raid_mode", "joins"];
const BUILTIN_MESSAGE: &[&str] = &[
    "content", "language", "length", "words", "lines", "emoji_count", "mention_count", "role_mentions", "link_count", "invites", "attachments", "caps_ratio", "links", "has_image", "is_reply", "is_forwarded", "matches",
];
const FUNCTIONS: &[&str] = &["max", "min", "round", "random", "choose", "lower", "upper", "normalize", "length", "any_word", "plural", "lookup", "top"];
const RESERVED: &[&str] = &[
    "member", "message", "channel", "server", "input", "list", "option", "answer", "value", "emoji", "minutes", "row", "here", "now", "today", "yesterday", "on", "off", "yes", "no", "true", "false", "and", "or", "not", "if", "then", "else", "in",
];

fn button_ids(list: &[Stmt], out: &mut Vec<String>) {
    for s in list {
        match s {
            Stmt::Action(a) => out.extend(a.buttons.iter().map(|b| b.id.clone())),
            Stmt::If { then, otherwise, .. } => {
                button_ids(then, out);
                button_ids(otherwise, out);
            }
            _ => {}
        }
    }
}

fn needs_word(action: &str) -> &'static str {
    match action {
        "react" | "delete" => "a message",
        "slowmode" | "lock" => "a channel",
        _ => "a member",
    }
}

/// `input.x` (or a column of it): roles that the server chose.
fn from_input(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Field { base, .. } => matches!(&base.kind, ExprKind::Name { name } if name == "input") || from_input(base),
        ExprKind::Group { expr } => from_input(expr),
        ExprKind::IfElse { then, otherwise, .. } => from_input(then) && from_input(otherwise),
        _ => false,
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// " Did you mean `x`?" for a close name.
fn suggest(name: &str, known: &[&str]) -> String {
    let best = known.iter().map(|k| (distance(name, k), *k)).filter(|(d, _)| *d <= 2).min();
    match best {
        Some((_, k)) => format!(" Did you mean `{k}`?"),
        None => String::new(),
    }
}

fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        prev = cur;
    }
    prev[b.len()]
}
