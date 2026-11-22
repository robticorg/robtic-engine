//! Tokens → the plugin tree (`ast.rs`). Recursive descent, one function per piece of the grammar in
//! `robtic_rules.md` §27. A problem stops the item it's in (the rule, input, command…); parsing goes on at the next
//! line that starts a new item, so a half-written file still shows every broken item at once.

use crate::ast::*;
use crate::lexer::{lex, Tok, Token};
use crate::Diagnostic;

type R<T> = Result<T, Diagnostic>;

/// The first problem only (the CLI's `ast`, and older callers).
pub fn parse(tokens: Vec<Token>) -> R<Plugin> {
    let (p, errors) = parse_all(tokens);
    match errors.into_iter().next() {
        Some(e) => Err(e),
        None => Ok(p),
    }
}

/// Every broken item's problem (one each, 50 at most), and the plugin as far as it could be read.
pub fn parse_all(tokens: Vec<Token>) -> (Plugin, Vec<Diagnostic>) {
    Parser { t: tokens, pos: 0, in_test: false }.plugin()
}

/// How many broken items are reported before giving up.
const MAX_PARSE_ERRORS: usize = 50;

struct Parser {
    t: Vec<Token>,
    pos: usize,
    in_test: bool,
}

const BOTS_HINT: &str = "system, ticket, staff, guard or voice";

impl Parser {
    // ── token helpers ─────────────────────────────────────────────────────────────────────────────

    fn peek(&self) -> &Tok {
        &self.t[self.pos].tok
    }
    fn peek_at(&self, n: usize) -> &Tok {
        &self.t[(self.pos + n).min(self.t.len() - 1)].tok
    }
    fn span(&self) -> Span {
        let t = &self.t[self.pos];
        Span { line: t.line, col: t.col }
    }
    fn bump(&mut self) -> Token {
        let t = self.t[self.pos].clone();
        if self.pos < self.t.len() - 1 {
            self.pos += 1;
        }
        t
    }
    fn err<T>(&self, msg: impl Into<String>) -> R<T> {
        let s = self.span();
        Err(Diagnostic::error(s.line, s.col, msg))
    }
    fn is_name(&self, n: &str) -> bool {
        matches!(self.peek(), Tok::Name(x) if x == n)
    }
    fn is_name_at(&self, k: usize, n: &str) -> bool {
        matches!(self.peek_at(k), Tok::Name(x) if x == n)
    }
    fn is_sym(&self, s: &str) -> bool {
        matches!(self.peek(), Tok::Sym(x) if *x == s)
    }
    fn eat_name(&mut self, n: &str) -> bool {
        if self.is_name(n) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn eat_sym(&mut self, s: &str) -> bool {
        if self.is_sym(s) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn expect_name(&mut self, n: &str, why: &str) -> R<()> {
        if self.eat_name(n) {
            Ok(())
        } else {
            self.err(format!("Expected `{n}` {why}."))
        }
    }
    fn expect_sym(&mut self, s: &str, why: &str) -> R<()> {
        if self.eat_sym(s) {
            Ok(())
        } else {
            self.err(format!("Expected `{s}` {why}."))
        }
    }
    fn ident(&mut self, what: &str) -> R<String> {
        match self.peek().clone() {
            Tok::Name(n) => {
                self.bump();
                Ok(n)
            }
            _ => self.err(format!("Expected {what}.")),
        }
    }
    fn quoted(&mut self, what: &str) -> R<String> {
        match self.peek().clone() {
            Tok::Text(s) => {
                self.bump();
                Ok(s)
            }
            _ => self.err(format!("Expected {what} in quotes.")),
        }
    }
    fn end_line(&mut self) -> R<()> {
        match self.peek() {
            Tok::Newline => {
                self.bump();
                Ok(())
            }
            Tok::Eof | Tok::Dedent => Ok(()),
            _ => self.err("Expected the end of the line here. Put the next thing on its own line, or check for a missing comma."),
        }
    }
    fn skip_newlines(&mut self) {
        while matches!(self.peek(), Tok::Newline) {
            self.bump();
        }
    }
    /// Text in quotes, or `en "…" ar "…"`.
    fn starts_text(&self) -> bool {
        matches!(self.peek(), Tok::Text(_)) || ((self.is_name("en") || self.is_name("ar")) && matches!(self.peek_at(1), Tok::Text(_)))
    }
    /// An indented block of `item` lines, if one follows.
    fn indented<T>(&mut self, mut item: impl FnMut(&mut Self) -> R<T>) -> R<Vec<T>> {
        let mut out = vec![];
        if !matches!(self.peek(), Tok::Indent) {
            return Ok(out);
        }
        self.bump();
        loop {
            match self.peek() {
                Tok::Dedent => {
                    self.bump();
                    break;
                }
                Tok::Eof => break,
                Tok::Newline => {
                    self.bump();
                }
                _ => out.push(item(self)?),
            }
        }
        Ok(out)
    }

    // ── the file ──────────────────────────────────────────────────────────────────────────────────

    fn plugin(&mut self) -> (Plugin, Vec<Diagnostic>) {
        let mut p = Plugin { span: self.span(), ..Default::default() };
        let mut docs: Vec<String> = vec![];
        let mut errors: Vec<Diagnostic> = vec![];
        loop {
            match self.item(&mut p, &mut docs) {
                Ok(true) => break,
                Ok(false) => {}
                Err(e) => {
                    errors.push(e);
                    if errors.len() >= MAX_PARSE_ERRORS {
                        break;
                    }
                    docs.clear();
                    self.in_test = false;
                    self.recover();
                }
            }
        }
        if !docs.is_empty() && errors.is_empty() {
            errors.push(self.err::<()>("`##` help text must sit just above an `input`.").unwrap_err());
        }
        (p, errors)
    }

    /// After a problem: skip to the next line that starts at the left edge with a word or `##` (a new item).
    fn recover(&mut self) {
        // Always move on at least one token, so a problem at an item's first word can't repeat forever.
        if !matches!(self.peek(), Tok::Eof) {
            self.bump();
        }
        loop {
            let t = &self.t[self.pos];
            match &t.tok {
                Tok::Eof => return,
                Tok::Name(_) | Tok::Doc(_) if t.col == 1 && self.pos > 0 && matches!(self.t[self.pos - 1].tok, Tok::Newline | Tok::Dedent) => return,
                _ => {
                    self.bump();
                }
            }
        }
    }

    /// One top-level item. `true` at the end of the file.
    fn item(&mut self, p: &mut Plugin, docs: &mut Vec<String>) -> R<bool> {
        self.skip_newlines();
        let span = self.span();
        let word = match self.peek().clone() {
            Tok::Eof => return Ok(true),
            Tok::Doc(d) => {
                self.bump();
                docs.push(d);
                self.end_line()?;
                return Ok(false);
            }
            Tok::Name(n) => n,
            Tok::Indent => return self.err("This line is indented, but nothing above it opens a block."),
            _ => return self.err("Expected a plugin line here: `input`, `store`, `rule`, `command`, `test`…"),
        };
        if word != "input" && !docs.is_empty() {
            return Err(Diagnostic::error(span.line, span.col, "`##` help text must sit just above an `input`."));
        }
        self.bump();
        match word.as_str() {
            "plugin" => {
                p.header_spans.push(("plugin".into(), span));
                p.name = self.quoted("the plugin's name")?;
                self.expect_name("for", "after the plugin's name, then the bot: `plugin \"Streaks\" for system`")?;
                p.bot = self.ident(&format!("the bot it runs with ({BOTS_HINT})"))?;
                self.end_line()?;
            }
            "version" => {
                p.header_spans.push(("version".into(), span));
                match self.peek().clone() {
                    Tok::Number(v) if v >= 1.0 && v.fract() == 0.0 => {
                        self.bump();
                        p.version = v as u32;
                    }
                    _ => return self.err("The version is a whole number, starting at 1."),
                }
                self.end_line()?;
            }
            "icon" => {
                p.header_spans.push(("icon".into(), span));
                p.icon = Some(self.quoted("the icon's name")?);
                self.end_line()?;
            }
            "description" => {
                p.header_spans.push(("description".into(), span));
                p.description = Some(self.text()?);
                self.end_line()?;
            }
            "input" => {
                let doc = if docs.is_empty() { None } else { Some(docs.join(" ")) };
                docs.clear();
                p.inputs.push(self.input(doc, span)?);
            }
            "list" => p.lists.push(self.list(span)?),
            "store" => p.stores.push(self.store(span)?),
            "check" => {
                let name = self.ident("the check's name")?;
                self.expect_sym("=", "after the check's name")?;
                let expr = self.expr()?;
                self.end_line()?;
                p.checks.push(Check { name, expr, span });
            }
            "command" => p.commands.push(self.command(span)?),
            "form" => p.forms.push(self.form(span)?),
            "rule" => p.rules.push(self.rule(span)?),
            "test" => {
                self.in_test = true;
                let t = self.test(span);
                self.in_test = false;
                p.tests.push(t?);
            }
            "migrate" => {
                self.expect_name("from", "after `migrate`: `migrate from 1`")?;
                let from = match self.peek().clone() {
                    Tok::Number(v) if v >= 1.0 && v.fract() == 0.0 => {
                        self.bump();
                        v as u32
                    }
                    _ => return self.err("Expected the old version number."),
                };
                self.end_line()?;
                if !matches!(self.peek(), Tok::Indent) {
                    return self.err("Put what the migration does on indented lines under it.");
                }
                let body = self.block()?;
                p.migrations.push(Migration { from, body, span });
            }
            "use" => {
                let module = self.quoted("the module's name")?;
                self.end_line()?;
                p.uses.push(Use { module, span });
            }
            "when" | "if" | "then" | "and" | "or" => {
                return Err(Diagnostic::error(span.line, span.col, format!("`{word}` belongs to a rule. Start the rule with `rule \"Name\"` on the line above.")));
            }
            _ => return Err(Diagnostic::error(span.line, span.col, format!("`{word}` can't start a line here. Expected `input`, `store`, `check`, `command`, `form`, `rule`, `test`…"))),
        }
        Ok(false)
    }

    fn input(&mut self, doc: Option<String>, span: Span) -> R<Input> {
        let name = self.ident("the input's name")?;
        self.expect_sym(":", "after the input's name, then its type: `input channel: channel \"Label\"`")?;
        let ty = self.ident("the input's type (text, number, duration, bool, role, roles, channel, channels, table…)")?;
        let default = if self.eat_sym("=") { Some(self.expr()?) } else { None };
        if !self.starts_text() {
            return self.err("Expected the label shown on the settings page, in quotes.");
        }
        let label = self.text()?;
        let required = self.eat_name("required");
        self.end_line()?;
        let columns = self.indented(|p| {
            let span = p.span();
            let name = p.ident("the column's name")?;
            p.expect_sym(":", "after the column's name")?;
            let ty = p.ident("the column's type")?;
            let label = p.text()?;
            p.end_line()?;
            Ok(Column { name, ty, label, span })
        })?;
        Ok(Input { name, ty, default, label, required, doc, columns, span })
    }

    fn list(&mut self, span: Span) -> R<ListDecl> {
        let name = self.ident("the list's name")?;
        self.expect_sym("=", "after the list's name")?;
        self.expect_sym("[", "to start the list")?;
        let mut items = vec![];
        while !self.is_sym("]") {
            items.push(self.quoted("a list entry")?);
            if !self.eat_sym(",") {
                break;
            }
        }
        self.expect_sym("]", "to end the list")?;
        self.end_line()?;
        Ok(ListDecl { name, items, span })
    }

    fn store(&mut self, span: Span) -> R<Store> {
        let scope = match self.ident("`member`, `server` or `row`")?.as_str() {
            "member" => Scope::Member,
            "server" => Scope::Server,
            "row" => Scope::Row,
            _ => return Err(Diagnostic::error(span.line, span.col + 6, "Storage is per member, per server or per table row: `store member.streak: number = 0`.")),
        };
        self.expect_sym(".", "between `member` / `server` and the name")?;
        let name = self.ident("the stored value's name")?;
        self.expect_sym(":", "after the name, then its type")?;
        let ty = self.ident("the type (number, text, bool, duration, time, date)")?;
        let default = if self.eat_sym("=") { Some(self.expr()?) } else { None };
        self.end_line()?;
        Ok(Store { scope, name, ty, default, span })
    }

    fn param(&mut self, word: &str) -> R<Param> {
        let span = self.span();
        self.expect_name(word, &format!("to start each line (`{word} name: type \"Label\"`)"))?;
        let name = self.ident(&format!("the {word}'s name"))?;
        self.expect_sym(":", &format!("after the {word}'s name"))?;
        let ty = self.ident(&format!("the {word}'s type"))?;
        let label = self.text()?;
        let required = self.eat_name("required");
        self.end_line()?;
        Ok(Param { name, ty, label, required, span })
    }

    fn command(&mut self, span: Span) -> R<Command> {
        let name = self.quoted("the command's name")?;
        let description = self.text()?;
        self.end_line()?;
        let options = self.indented(|p| p.param("option"))?;
        Ok(Command { name, description, options, span })
    }

    fn form(&mut self, span: Span) -> R<Form> {
        let id = self.quoted("the form's id")?;
        let title = self.text()?;
        self.end_line()?;
        let fields = self.indented(|p| p.param("field"))?;
        Ok(Form { id, title, fields, span })
    }

    // ── rules ─────────────────────────────────────────────────────────────────────────────────────

    fn rule(&mut self, span: Span) -> R<Rule> {
        let name = self.quoted("the rule's name")?;
        self.end_line()?;
        if !self.is_name("when") {
            return self.err("A rule needs `when` on the next line: what starts it (`when message`, `when command \"x\"`…).");
        }
        let es = self.span();
        self.bump();
        let when = self.event(es)?;
        self.end_line()?;

        let mut conditions: Option<Expr> = None;
        if self.eat_name("if") {
            let mut cond = self.expr()?;
            self.end_line()?;
            let mut joiner: Option<BinOp> = None;
            while self.is_name("and") || self.is_name("or") {
                let js = self.span();
                let op = if self.is_name("and") { BinOp::And } else { BinOp::Or };
                self.bump();
                if joiner.is_some_and(|j| j != op) {
                    return Err(Diagnostic::error(js.line, js.col, "`and` and `or` lines are mixed. Use one of them, and put brackets around the other inside a line."));
                }
                joiner = Some(op);
                let right = self.expr()?;
                self.end_line()?;
                mixed_check(&cond, op)?;
                mixed_check(&right, op)?;
                cond = Expr { span: cond.span, kind: ExprKind::Binary { op, left: Box::new(cond), right: Box::new(right) } };
            }
            conditions = Some(cond);
        }

        if !self.is_name("then") {
            return self.err("Expected `then` and what the rule does.");
        }
        self.bump();
        let then = if matches!(self.peek(), Tok::Newline) {
            self.bump();
            if !matches!(self.peek(), Tok::Indent) {
                return self.err("Put what the rule does on indented lines under `then`.");
            }
            self.block()?
        } else {
            self.stmt_line()?
        };
        Ok(Rule { name, when, conditions, then, span })
    }

    fn event(&mut self, span: Span) -> R<Event> {
        let kind = self.ident("the event (message, member_join, command, timer, schedule…)")?;
        let mut ev = Event { kind, arg: None, filter: None, every: None, at: None, span };
        if ev.kind == "schedule" {
            self.expect_name("every", "after `schedule`: `schedule every 1d`")?;
            match self.peek().clone() {
                Tok::Duration(d) => {
                    self.bump();
                    ev.every = Some(d);
                }
                _ => return self.err("Expected how often, like `1d` or `30m`."),
            }
            if self.eat_name("at") {
                ev.at = Some(self.quoted("the time, like \"00:00\"")?);
            }
            return Ok(ev);
        }
        if let Tok::Text(s) = self.peek().clone() {
            self.bump();
            ev.arg = Some(s);
        }
        if self.eat_name("in") {
            ev.filter = Some(self.expr()?);
        }
        Ok(ev)
    }

    /// Indent, statements, dedent. `else` lines attach to the `if` just above them.
    fn block(&mut self) -> R<Vec<Stmt>> {
        let mut out: Vec<Stmt> = vec![];
        if !matches!(self.peek(), Tok::Indent) {
            return self.err("Expected indented lines here.");
        }
        self.bump();
        loop {
            match self.peek() {
                Tok::Dedent => {
                    self.bump();
                    break;
                }
                Tok::Eof => break,
                Tok::Newline => {
                    self.bump();
                }
                _ if self.is_name("else") => {
                    let span = self.span();
                    self.bump();
                    let (branch, else_if) = self.else_branch()?;
                    attach_else(&mut out, branch, else_if, span)?;
                }
                _ => out.extend(self.stmt_line()?),
            }
        }
        Ok(out)
    }

    fn else_branch(&mut self) -> R<(Vec<Stmt>, bool)> {
        if self.is_name("if") {
            let (s, _) = self.stmt()?;
            if matches!(self.peek(), Tok::Newline) {
                self.bump();
            }
            return Ok((vec![s], true));
        }
        if matches!(self.peek(), Tok::Newline) {
            self.bump();
            return Ok((self.block()?, false));
        }
        Ok((self.stmt_line()?, false))
    }

    /// Statements on one line, separated by commas. A block `if` ends the line by itself.
    fn stmt_line(&mut self) -> R<Vec<Stmt>> {
        let mut out = vec![];
        loop {
            let (s, consumed_line) = self.stmt()?;
            out.push(s);
            if consumed_line {
                return Ok(out);
            }
            if !self.eat_sym(",") {
                break;
            }
        }
        self.end_line()?;
        Ok(out)
    }

    /// One statement. The flag says it already ended its line (an `if` with an indented block).
    fn stmt(&mut self) -> R<(Stmt, bool)> {
        let span = self.span();
        let word = match self.peek().clone() {
            Tok::Name(n) => n,
            _ => return self.err("Expected an action here (reply, send, set, give role…)."),
        };
        match word.as_str() {
            "let" => {
                self.bump();
                let name = self.ident("a name for the value")?;
                self.expect_sym("=", "after the name")?;
                let value = self.expr()?;
                Ok((Stmt::Let { name, value, span }, false))
            }
            "set" => {
                self.bump();
                let target = self.postfix()?;
                self.expect_sym("=", "after what you're setting: `set member.streak = 0`")?;
                let value = self.expr()?;
                Ok((Stmt::Set { target, value, span }, false))
            }
            "clear" => {
                self.bump();
                let target = self.postfix()?;
                Ok((Stmt::Clear { target, span }, false))
            }
            "if" => {
                self.bump();
                let cond = self.expr()?;
                if self.eat_name("then") {
                    let mut then = vec![self.stmt()?.0];
                    while self.eat_sym(",") {
                        then.push(self.stmt()?.0);
                    }
                    let mut otherwise = vec![];
                    let mut has_else = false;
                    if self.eat_name("else") {
                        has_else = true;
                        otherwise.push(self.stmt()?.0);
                        while self.eat_sym(",") {
                            otherwise.push(self.stmt()?.0);
                        }
                    }
                    Ok((Stmt::If { cond, then, otherwise, has_else, else_if: false, span }, false))
                } else if matches!(self.peek(), Tok::Newline) {
                    self.bump();
                    if !matches!(self.peek(), Tok::Indent) {
                        return Err(Diagnostic::error(span.line, span.col, "Put what happens on indented lines under the `if`, or write `if … then …` on one line."));
                    }
                    let then = self.block()?;
                    Ok((Stmt::If { cond, then, otherwise: vec![], has_else: false, else_if: false, span }, true))
                } else {
                    self.err("Expected `then` after the condition, or the end of the line and an indented block.")
                }
            }
            "else" => self.err("This `else` has no `if` above it."),
            _ => Ok((Stmt::Action(self.action()?), false)),
        }
    }

    // ── actions ───────────────────────────────────────────────────────────────────────────────────

    fn action(&mut self) -> R<Action> {
        let span = self.span();
        let word = self.ident("an action")?;
        let mut a = Action::new(&word, span);
        match word.as_str() {
            "reply" => {
                a.message = Some(self.message()?);
                loop {
                    if self.eat_name("private") {
                        a.private = true;
                    } else if self.eat_name("for") {
                        a.duration = Some(self.expr()?);
                    } else if self.is_name("with") {
                        self.buttons(&mut a)?;
                    } else {
                        break;
                    }
                }
            }
            // `update <message>`: replaces the message whose button or menu was used.
            "update" => {
                a.message = Some(self.message()?);
                self.buttons(&mut a)?;
            }
            "send" => {
                a.message = Some(self.message()?);
                self.expect_name("to", "and where to send it: `send \"Hi\" to input.channel`")?;
                a.target = Some(self.expr()?);
                if self.eat_name("as") {
                    a.value = Some(self.expr()?);
                }
                self.buttons(&mut a)?;
            }
            "dm" => {
                a.target = Some(self.expr()?);
                a.message = Some(self.message()?);
                self.buttons(&mut a)?;
            }
            "react" => a.value = Some(self.expr()?),
            "give" | "take" | "tier" => {
                let what = self.ident("what to give")?;
                a.kind = match (word.as_str(), what.as_str()) {
                    ("give", "role") => "give_role",
                    ("take", "role") => "take_role",
                    ("give", "points") => "give_points",
                    ("give", "rc") => return Err(Diagnostic::error(span.line, span.col, "RC is gone. Give `points` instead: `give points 5`.")),
                    ("tier", "roles") => "tier_roles",
                    ("tier", _) => return Err(Diagnostic::error(span.line, span.col, "Write `tier roles <table> at <number>`.")),
                    ("take", _) => return Err(Diagnostic::error(span.line, span.col, "Only roles can be taken: `take role input.role`.")),
                    _ => return Err(Diagnostic::error(span.line, span.col, "You can give a `role` or `points`.")),
                }
                .into();
                a.value = Some(self.expr()?);
                match a.kind.as_str() {
                    "give_role" => {
                        if self.eat_name("for") {
                            a.duration = Some(self.expr()?);
                        }
                        if self.eat_name("to") {
                            a.target = Some(self.expr()?);
                        }
                    }
                    "take_role" => {
                        if self.eat_name("from") {
                            a.target = Some(self.expr()?);
                        }
                    }
                    "tier_roles" => {
                        self.expect_name("at", "and the number reached: `tier roles input.rewards at member.streak`")?;
                        a.extra = Some(self.expr()?);
                        if self.eat_name("to") {
                            a.target = Some(self.expr()?);
                        }
                    }
                    _ => {
                        if self.starts_text() {
                            a.extra = Some(self.text()?);
                        }
                        if self.eat_name("to") {
                            a.target = Some(self.expr()?);
                        }
                    }
                }
            }
            "start" | "stop" => {
                self.expect_name("timer", &format!("after `{word}`: `{word} timer \"name\"`"))?;
                a.kind = format!("{word}_timer");
                a.name = Some(self.quoted("the timer's name")?);
                if word == "start" {
                    self.expect_name("after", "and how long: `start timer \"lost\" after 2d`")?;
                    a.duration = Some(self.expr()?);
                }
                if self.eat_name("for") {
                    a.target = Some(self.expr()?);
                }
            }
            "show" => {
                self.expect_name("form", "after `show`: `show form \"apply\"`")?;
                a.kind = "show_form".into();
                a.name = Some(self.quoted("the form's id")?);
            }
            "delete" => {
                if !matches!(self.peek(), Tok::Newline | Tok::Eof | Tok::Dedent) && !self.is_sym(",") {
                    a.value = Some(self.expr()?);
                }
            }
            "warn" | "jail" | "alert" | "log" => {
                if word == "warn" || word == "log" || self.starts_text() {
                    a.value = Some(self.expr()?);
                }
            }
            "mute" | "timeout" => {
                a.duration = Some(self.expr()?);
                if self.starts_text() {
                    a.value = Some(self.text()?);
                }
            }
            "strike" => a.name = Some(self.quoted("the strike's name")?),
            "slowmode" => {
                a.duration = Some(self.expr()?);
                self.expect_name("for", "and for how long: `slowmode 30s for 10m`")?;
                a.extra = Some(self.expr()?);
            }
            "lock" => {
                self.expect_name("for", "and for how long: `lock for 5m`")?;
                a.duration = Some(self.expr()?);
            }
            "ban" | "kick" => {
                return Err(Diagnostic::error(span.line, span.col, format!("Plugins can't {word} members. Use `timeout`, `mute` or `jail`.")));
            }
            other => {
                return Err(Diagnostic::error(
                    span.line,
                    span.col,
                    format!("`{other}` isn't an action. Actions: reply, send, dm, react, give role, take role, tier roles, give points, start timer, set, let, if…"),
                ))
            }
        }
        Ok(a)
    }

    fn message(&mut self) -> R<Message> {
        if self.is_name("embed") || self.is_name("components") {
            let kind = self.ident("")?;
            self.expect_sym("{", &format!("after `{kind}`"))?;
            let mut fields = vec![];
            while !self.is_sym("}") {
                let span = self.span();
                let name = self.ident("an embed field (title, text, footer, color, image, thumbnail)")?;
                self.expect_sym(":", "after the field's name")?;
                let value = self.expr()?;
                self.eat_sym(",");
                fields.push(EmbedField { name, value, span });
            }
            self.expect_sym("}", &format!("to end the {kind}"))?;
            Ok(if kind == "embed" { Message::Embed { fields } } else { Message::Components { fields } })
        } else {
            Ok(Message::Text { text: self.expr()? })
        }
    }

    fn buttons(&mut self, a: &mut Action) -> R<()> {
        while self.is_name("with") && self.is_name_at(1, "button") {
            let span = self.span();
            self.bump();
            self.bump();
            let id = self.quoted("the button's id")?;
            let label = self.text()?;
            let style = if matches!(self.peek(), Tok::Name(n) if matches!(n.as_str(), "primary" | "secondary" | "success" | "danger")) { Some(self.ident("")?) } else { None };
            a.buttons.push(Button { id, label, style, span });
        }
        Ok(())
    }

    // ── tests ─────────────────────────────────────────────────────────────────────────────────────

    fn test(&mut self, span: Span) -> R<Test> {
        let name = self.quoted("the test's name")?;
        self.end_line()?;
        if !matches!(self.peek(), Tok::Indent) {
            return self.err("Put the test's steps on indented lines under it.");
        }
        let steps = self.indented(|p| {
            let s = p.test_step()?;
            p.end_line()?;
            Ok(s)
        })?;
        Ok(Test { name, steps, span })
    }

    fn test_step(&mut self) -> R<TestStep> {
        let span = self.span();
        let word = self.ident("a test step (given, let, when, wait, expect)")?;
        match word.as_str() {
            "given" => {
                let target = self.postfix()?;
                self.expect_sym("=", "after what you're setting: `given member.streak = 3`")?;
                let value = self.expr()?;
                Ok(TestStep::Given { target, value, span })
            }
            "let" => {
                let name = self.ident("a name")?;
                self.expect_sym("=", "after the name")?;
                let value = self.expr()?;
                Ok(TestStep::Let { name, value, span })
            }
            "when" => {
                let event = self.ident("the event to pretend")?;
                let arg = if let Tok::Text(s) = self.peek().clone() {
                    self.bump();
                    Some(s)
                } else {
                    None
                };
                let (mut channel, mut by, mut with) = (None, None, vec![]);
                loop {
                    if self.eat_name("in") {
                        channel = Some(self.expr()?);
                    } else if self.eat_name("by") {
                        by = Some(self.expr()?);
                    } else if self.eat_name("with") {
                        loop {
                            let k = self.ident("a name to fill")?;
                            self.expect_sym("=", "after the name")?;
                            with.push((k, self.expr()?));
                            if !self.eat_sym(",") {
                                break;
                            }
                        }
                    } else {
                        break;
                    }
                }
                Ok(TestStep::When { event, arg, channel, by, with, span })
            }
            "wait" => Ok(TestStep::Wait { duration: self.expr()?, span }),
            "expect" => {
                let is_action = matches!(self.peek(), Tok::Name(n) if matches!(n.as_str(), "nothing" | "reply" | "update" | "send" | "edit" | "dm" | "reaction" | "role"))
                    && (matches!(self.peek_at(1), Tok::Newline | Tok::Eof | Tok::Dedent) || self.is_name_at(1, "contains"));
                if is_action {
                    let action = self.ident("")?;
                    let contains = if self.eat_name("contains") { Some(self.quoted("the text to look for")?) } else { None };
                    Ok(TestStep::ExpectAction { action, contains, span })
                } else {
                    Ok(TestStep::Expect { cond: self.expr()?, span })
                }
            }
            other => Err(Diagnostic::error(span.line, span.col, format!("`{other}` isn't a test step. Use given, let, when, wait or expect."))),
        }
    }

    // ── expressions ───────────────────────────────────────────────────────────────────────────────

    pub fn expr(&mut self) -> R<Expr> {
        self.or()
    }

    fn or(&mut self) -> R<Expr> {
        let mut left = self.and()?;
        while self.is_name("or") {
            self.bump();
            let right = self.and()?;
            mixed_check(&left, BinOp::Or)?;
            mixed_check(&right, BinOp::Or)?;
            left = Expr { span: left.span, kind: ExprKind::Binary { op: BinOp::Or, left: Box::new(left), right: Box::new(right) } };
        }
        Ok(left)
    }

    fn and(&mut self) -> R<Expr> {
        let mut left = self.not()?;
        while self.is_name("and") {
            self.bump();
            let right = self.not()?;
            left = Expr { span: left.span, kind: ExprKind::Binary { op: BinOp::And, left: Box::new(left), right: Box::new(right) } };
        }
        Ok(left)
    }

    fn not(&mut self) -> R<Expr> {
        if self.is_name("not") && !self.is_name_at(1, "in") {
            let span = self.span();
            self.bump();
            let e = self.not()?;
            return Ok(Expr { span, kind: ExprKind::Not { expr: Box::new(e) } });
        }
        self.cmp()
    }

    fn cmp(&mut self) -> R<Expr> {
        let left = self.sum()?;
        let op = match self.peek() {
            Tok::Sym("=") => Some((BinOp::Eq, 1)),
            Tok::Sym("!=") => Some((BinOp::Ne, 1)),
            Tok::Sym("<") => Some((BinOp::Lt, 1)),
            Tok::Sym("<=") => Some((BinOp::Le, 1)),
            Tok::Sym(">") => Some((BinOp::Gt, 1)),
            Tok::Sym(">=") => Some((BinOp::Ge, 1)),
            Tok::Name(n) => match n.as_str() {
                "contains" => Some((BinOp::Contains, 1)),
                "starts_with" => Some((BinOp::StartsWith, 1)),
                "ends_with" => Some((BinOp::EndsWith, 1)),
                "matches" => Some((BinOp::Matches, 1)),
                "in" => Some((BinOp::In, 1)),
                "not" if self.is_name_at(1, "in") => Some((BinOp::NotIn, 2)),
                "any" if self.is_name_at(1, "in") => Some((BinOp::AnyIn, 2)),
                _ => None,
            },
            _ => None,
        };
        let Some((op, n)) = op else { return Ok(left) };
        for _ in 0..n {
            self.bump();
        }
        let right = self.sum()?;
        Ok(Expr { span: left.span, kind: ExprKind::Binary { op, left: Box::new(left), right: Box::new(right) } })
    }

    fn sum(&mut self) -> R<Expr> {
        let mut left = self.prod()?;
        loop {
            let op = if self.is_sym("+") {
                BinOp::Add
            } else if self.is_sym("-") {
                BinOp::Sub
            } else {
                break;
            };
            self.bump();
            let right = self.prod()?;
            left = Expr { span: left.span, kind: ExprKind::Binary { op, left: Box::new(left), right: Box::new(right) } };
        }
        Ok(left)
    }

    fn prod(&mut self) -> R<Expr> {
        let mut left = self.unary()?;
        loop {
            let op = if self.is_sym("*") {
                BinOp::Mul
            } else if self.is_sym("/") {
                BinOp::Div
            } else {
                break;
            };
            self.bump();
            let right = self.unary()?;
            left = Expr { span: left.span, kind: ExprKind::Binary { op, left: Box::new(left), right: Box::new(right) } };
        }
        Ok(left)
    }

    fn unary(&mut self) -> R<Expr> {
        if self.is_sym("-") {
            let span = self.span();
            self.bump();
            let e = self.unary()?;
            return Ok(Expr { span, kind: ExprKind::Neg { expr: Box::new(e) } });
        }
        self.postfix()
    }

    fn postfix(&mut self) -> R<Expr> {
        let mut e = self.primary()?;
        loop {
            if self.is_sym(".") {
                self.bump();
                let name = self.ident("a field name after the dot")?;
                e = Expr { span: e.span, kind: ExprKind::Field { base: Box::new(e), name } };
            } else if self.is_sym("(") {
                self.bump();
                let mut args = vec![];
                while !self.is_sym(")") {
                    args.push(self.expr()?);
                    if !self.eat_sym(",") {
                        break;
                    }
                }
                self.expect_sym(")", "to close the brackets")?;
                e = Expr { span: e.span, kind: ExprKind::Call { func: Box::new(e), args } };
            } else {
                break;
            }
        }
        if self.is_name("as") {
            let is_top = matches!(&e.kind, ExprKind::Call { func, .. } if matches!(&func.kind, ExprKind::Name { name } if name == "top"));
            if !is_top {
                // `send … to input.channel as row.post`: the `as` belongs to the action, not to this value.
                if !matches!(self.peek_at(1), Tok::Text(_)) {
                    return Ok(e);
                }
                return self.err("`as` only follows `top(…)`: `top(member.streak, 5) as \"{rank}. {name}\"`.");
            }
            self.bump();
            let tspan = self.span();
            let line = match self.peek().clone() {
                Tok::Text(s) => {
                    self.bump();
                    text_parts(&s, tspan, self.in_test)?
                }
                _ => return self.err("Expected the line format in quotes after `as`."),
            };
            if let ExprKind::Call { mut args, .. } = e.kind {
                if args.len() != 2 {
                    return Err(Diagnostic::error(e.span.line, e.span.col, "`top` takes the stored value and how many: `top(member.streak, 5)`."));
                }
                let count = args.pop().unwrap();
                let field = args.pop().unwrap();
                e = Expr { span: e.span, kind: ExprKind::Top { field: Box::new(field), count: Box::new(count), line } };
            }
        }
        Ok(e)
    }

    /// Text in quotes or a bilingual pair.
    fn text(&mut self) -> R<Expr> {
        if !self.starts_text() {
            return self.err("Expected text in quotes (or `en \"…\" ar \"…\"`).");
        }
        self.primary()
    }

    fn primary(&mut self) -> R<Expr> {
        let span = self.span();
        let k = match self.peek().clone() {
            Tok::Number(v) => ExprKind::Number { v },
            Tok::Percent(v) => ExprKind::Percent { v },
            Tok::Duration(v) => ExprKind::Duration { v },
            Tok::Color(v) => ExprKind::Color { v },
            Tok::Emoji(v) => ExprKind::Emoji { v },
            Tok::Text(s) => {
                self.bump();
                return Ok(Expr { span, kind: ExprKind::Text { parts: text_parts(&s, span, self.in_test)? } });
            }
            Tok::Sym("(") => {
                self.bump();
                let e = self.expr()?;
                self.expect_sym(")", "to close the brackets")?;
                return Ok(Expr { span, kind: ExprKind::Group { expr: Box::new(e) } });
            }
            Tok::Sym("[") => {
                self.bump();
                let mut items = vec![];
                while !self.is_sym("]") {
                    items.push(self.expr()?);
                    if !self.eat_sym(",") {
                        break;
                    }
                }
                self.expect_sym("]", "to close the list")?;
                return Ok(Expr { span, kind: ExprKind::List { items } });
            }
            Tok::Name(n) => match n.as_str() {
                "if" => {
                    self.bump();
                    let cond = self.expr()?;
                    self.expect_name("then", "in `if … then … else …`")?;
                    let then = self.expr()?;
                    self.expect_name("else", "in `if … then … else …` (a value always needs both)")?;
                    let otherwise = self.expr()?;
                    return Ok(Expr { span, kind: ExprKind::IfElse { cond: Box::new(cond), then: Box::new(then), otherwise: Box::new(otherwise) } });
                }
                "en" | "ar" if matches!(self.peek_at(1), Tok::Text(_)) => {
                    let first = n.clone();
                    self.bump();
                    let a = self.primary()?;
                    let other = if first == "en" { "ar" } else { "en" };
                    if !self.is_name(other) {
                        return self.err(format!("Expected `{other} \"…\"` after the {} text.", if first == "en" { "English" } else { "Arabic" }));
                    }
                    self.bump();
                    if !matches!(self.peek(), Tok::Text(_)) {
                        return self.err("Expected text in quotes.");
                    }
                    let b = self.primary()?;
                    let (en, ar) = if first == "en" { (a, b) } else { (b, a) };
                    return Ok(Expr { span, kind: ExprKind::Bilingual { en: Box::new(en), ar: Box::new(ar) } });
                }
                "member" | "channel" | "role" if self.in_test && matches!(self.peek_at(1), Tok::Text(_)) => {
                    self.bump();
                    let name = self.quoted("")?;
                    return Ok(Expr { span, kind: ExprKind::Entity { kind: n, name } });
                }
                "now" => ExprKind::Now,
                "today" => ExprKind::Today,
                "yesterday" => ExprKind::Yesterday,
                "here" => ExprKind::Here,
                "on" | "yes" | "true" => ExprKind::Bool { v: true },
                "off" | "no" | "false" => ExprKind::Bool { v: false },
                "then" | "else" | "and" | "or" | "to" | "for" | "private" | "with" => {
                    return self.err(format!("Expected a value before `{n}`."));
                }
                _ => ExprKind::Name { name: n },
            },
            Tok::Newline | Tok::Eof | Tok::Dedent => return self.err("Expected a value, but the line ended."),
            _ => return self.err("Expected a value here."),
        };
        self.bump();
        Ok(Expr { span, kind: k })
    }
}

/// `and` inside `or` (or the other way round) without brackets is ambiguous for people, so it's an error.
fn mixed_check(e: &Expr, op: BinOp) -> R<()> {
    if let ExprKind::Binary { op: inner, .. } = &e.kind {
        let other = if op == BinOp::And { BinOp::Or } else { BinOp::And };
        if *inner == other {
            return Err(Diagnostic::error(e.span.line, e.span.col, "`and` and `or` are mixed here. Add brackets to show which goes first: `(a and b) or c`."));
        }
    }
    Ok(())
}

fn attach_else(out: &mut [Stmt], branch: Vec<Stmt>, else_if: bool, span: Span) -> R<()> {
    let Some(mut node) = out.last_mut() else {
        return Err(Diagnostic::error(span.line, span.col, "This `else` has no `if` above it."));
    };
    loop {
        match node {
            Stmt::If { has_else, else_if: is_elif, otherwise, .. } => {
                if !*has_else {
                    *has_else = true;
                    *is_elif = else_if;
                    *otherwise = branch;
                    return Ok(());
                }
                if *is_elif {
                    node = otherwise.last_mut().expect("else if holds one if");
                    continue;
                }
                return Err(Diagnostic::error(span.line, span.col, "This `if` already has an `else`."));
            }
            _ => return Err(Diagnostic::error(span.line, span.col, "This `else` has no `if` above it. It must line up with its `if`.")),
        }
    }
}

/// Splits text into literal parts and `{expression}` parts. `{{` and `}}` are literal braces.
pub fn text_parts(s: &str, span: Span, in_test: bool) -> R<Vec<TextPart>> {
    let c: Vec<char> = s.chars().collect();
    let mut parts = vec![];
    let mut lit = String::new();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '{' if i + 1 < c.len() && c[i + 1] == '{' => {
                lit.push('{');
                i += 2;
            }
            '}' if i + 1 < c.len() && c[i + 1] == '}' => {
                lit.push('}');
                i += 2;
            }
            '{' => {
                let mut j = i + 1;
                let mut quoted = false;
                while j < c.len() && (quoted || c[j] != '}') {
                    if c[j] == '"' {
                        quoted = !quoted;
                    }
                    j += 1;
                }
                if j >= c.len() {
                    return Err(Diagnostic::error(span.line, span.col, "A `{` in this text is never closed. Write `{{` for a real brace."));
                }
                let inner: String = c[i + 1..j].iter().collect();
                if inner.trim().is_empty() {
                    return Err(Diagnostic::error(span.line, span.col, "Empty `{}` in text. Put a value inside, like `{member.name}`."));
                }
                let toks = lex(&inner).map_err(|d| Diagnostic::error(span.line, span.col, format!("Inside `{{{inner}}}`: {}", d.message)))?;
                let mut p = Parser { t: toks, pos: 0, in_test };
                let mut e = p.expr().map_err(|d| Diagnostic::error(span.line, span.col, format!("Inside `{{{inner}}}`: {}", d.message)))?;
                if !matches!(p.peek(), Tok::Newline | Tok::Eof) {
                    return Err(Diagnostic::error(span.line, span.col, format!("Inside `{{{inner}}}`: expected one value.")));
                }
                relocate(&mut e, span);
                if !lit.is_empty() {
                    parts.push(TextPart::Lit { v: std::mem::take(&mut lit) });
                }
                parts.push(TextPart::Expr { e });
                i = j + 1;
            }
            ch => {
                lit.push(ch);
                i += 1;
            }
        }
    }
    if !lit.is_empty() || parts.is_empty() {
        parts.push(TextPart::Lit { v: lit });
    }
    Ok(parts)
}

/// Expressions inside text report the text's position.
fn relocate(e: &mut Expr, span: Span) {
    e.span = span;
    match &mut e.kind {
        ExprKind::Field { base, .. } => relocate(base, span),
        ExprKind::Call { func, args } => {
            relocate(func, span);
            args.iter_mut().for_each(|a| relocate(a, span));
        }
        ExprKind::List { items } => items.iter_mut().for_each(|a| relocate(a, span)),
        ExprKind::Neg { expr } | ExprKind::Not { expr } | ExprKind::Group { expr } => relocate(expr, span),
        ExprKind::Binary { left, right, .. } => {
            relocate(left, span);
            relocate(right, span);
        }
        ExprKind::IfElse { cond, then, otherwise } => {
            relocate(cond, span);
            relocate(then, span);
            relocate(otherwise, span);
        }
        ExprKind::Bilingual { en, ar } => {
            relocate(en, span);
            relocate(ar, span);
        }
        _ => {}
    }
}
