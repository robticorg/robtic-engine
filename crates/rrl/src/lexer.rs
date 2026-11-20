//! Characters → tokens. Indentation becomes `Indent` / `Dedent` (like Python), except inside brackets where lines can
//! break freely. Durations (`2d`), percents (`70%`), colours (`#f97316`) and emoji (`:fire:`) are read here.

use crate::Diagnostic;

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Name(String),
    /// Text in quotes, escapes already applied. `{…}` is kept as written: the parser reads it.
    Text(String),
    Number(f64),
    Percent(f64),
    /// Seconds.
    Duration(f64),
    Color(String),
    Emoji(String),
    /// `## help text` above an input.
    Doc(String),
    Sym(&'static str),
    Newline,
    Indent,
    Dedent,
    Eof,
}

#[derive(Debug, Clone)]
pub struct Token {
    pub tok: Tok,
    pub line: usize,
    pub col: usize,
}

const SYMS: [&str; 19] = ["<=", ">=", "!=", ":", "=", ",", ".", "(", ")", "[", "]", "{", "}", "+", "-", "*", "/", "<", ">"];

pub fn lex(src: &str) -> Result<Vec<Token>, Diagnostic> {
    let c: Vec<char> = src.chars().collect();
    let mut out: Vec<Token> = Vec::new();
    let mut i = 0;
    let mut line = 1;
    let mut col = 1;
    let mut indents = vec![0usize];
    let mut depth = 0usize;
    let mut line_start = true;

    let push = |out: &mut Vec<Token>, tok: Tok, line: usize, col: usize| out.push(Token { tok, line, col });

    while i < c.len() {
        if line_start && depth == 0 {
            let mut j = i;
            let mut width = 0;
            while j < c.len() && matches!(c[j], ' ' | '\t' | '\r') {
                if c[j] == '\t' {
                    return Err(Diagnostic::error(line, width + 1, "Tabs aren't allowed for indentation. Use spaces."));
                }
                if c[j] == ' ' {
                    width += 1;
                }
                j += 1;
            }
            let blank = j >= c.len() || c[j] == '\n';
            let comment = j < c.len() && c[j] == '#' && !is_color(&c, j) && !(j + 1 < c.len() && c[j + 1] == '#');
            if blank || comment {
                while j < c.len() && c[j] != '\n' {
                    j += 1;
                }
                if j < c.len() {
                    j += 1;
                }
                i = j;
                line += 1;
                col = 1;
                continue;
            }
            let cur = *indents.last().unwrap();
            if width > cur {
                indents.push(width);
                push(&mut out, Tok::Indent, line, width + 1);
            } else if width < cur {
                while width < *indents.last().unwrap() {
                    indents.pop();
                    push(&mut out, Tok::Dedent, line, width + 1);
                }
                if width != *indents.last().unwrap() {
                    return Err(Diagnostic::error(line, width + 1, "This line's indentation doesn't match any block above it."));
                }
            }
            col = width + 1;
            i = j;
            line_start = false;
            continue;
        }

        let ch = c[i];
        let (sl, sc) = (line, col);
        match ch {
            '\n' => {
                if depth == 0 {
                    if !matches!(out.last().map(|t| &t.tok), Some(Tok::Newline) | None) {
                        push(&mut out, Tok::Newline, sl, sc);
                    }
                    line_start = true;
                }
                i += 1;
                line += 1;
                col = 1;
            }
            ' ' | '\r' => {
                i += 1;
                col += 1;
            }
            '\t' => {
                i += 1;
                col += 1;
            }
            '#' => {
                if is_color(&c, i) {
                    let mut j = i + 1;
                    while j < c.len() && c[j].is_ascii_hexdigit() {
                        j += 1;
                    }
                    let s: String = c[i..j].iter().collect();
                    push(&mut out, Tok::Color(s.to_lowercase()), sl, sc);
                    col += j - i;
                    i = j;
                } else if i + 1 < c.len() && c[i + 1] == '#' {
                    let mut j = i + 2;
                    while j < c.len() && c[j] != '\n' {
                        j += 1;
                    }
                    let s: String = c[i + 2..j].iter().collect();
                    push(&mut out, Tok::Doc(s.trim().to_string()), sl, sc);
                    col += j - i;
                    i = j;
                } else {
                    while i < c.len() && c[i] != '\n' {
                        i += 1;
                        col += 1;
                    }
                }
            }
            '"' => {
                let mut j = i + 1;
                let mut s = String::new();
                loop {
                    if j >= c.len() || c[j] == '\n' {
                        return Err(Diagnostic::error(sl, sc, "This text has no closing quote. Text must end on the same line."));
                    }
                    match c[j] {
                        '"' => break,
                        '\\' if j + 1 < c.len() => {
                            match c[j + 1] {
                                '"' => s.push('"'),
                                '\\' => s.push('\\'),
                                'n' => s.push('\n'),
                                other => {
                                    s.push('\\');
                                    s.push(other);
                                }
                            }
                            j += 2;
                        }
                        other => {
                            s.push(other);
                            j += 1;
                        }
                    }
                }
                push(&mut out, Tok::Text(s), sl, sc);
                col += j + 1 - i;
                i = j + 1;
            }
            d if d.is_ascii_digit() => {
                let mut j = i;
                while j < c.len() && c[j].is_ascii_digit() {
                    j += 1;
                }
                if j + 1 < c.len() && c[j] == '.' && c[j + 1].is_ascii_digit() {
                    j += 1;
                    while j < c.len() && c[j].is_ascii_digit() {
                        j += 1;
                    }
                }
                let v: f64 = c[i..j].iter().collect::<String>().parse().unwrap_or(0.0);
                let word_after = |k: usize| k < c.len() && (c[k].is_ascii_alphanumeric() || c[k] == '_');
                let tok = if j < c.len() && c[j] == '%' {
                    j += 1;
                    Tok::Percent(v)
                } else if j < c.len() && matches!(c[j], 's' | 'm' | 'h' | 'd' | 'w') && !word_after(j + 1) {
                    let mult = match c[j] {
                        's' => 1.0,
                        'm' => 60.0,
                        'h' => 3600.0,
                        'd' => 86400.0,
                        _ => 604800.0,
                    };
                    j += 1;
                    Tok::Duration(v * mult)
                } else if word_after(j) {
                    return Err(Diagnostic::error(sl, sc, "Unknown unit. Durations use s, m, h, d or w, like 10s, 5m, 2h, 1d, 1w."));
                } else {
                    Tok::Number(v)
                };
                push(&mut out, tok, sl, sc);
                col += j - i;
                i = j;
            }
            ':' if is_emoji(&c, i) => {
                let mut j = i + 1;
                while c[j] != ':' {
                    j += 1;
                }
                let s: String = c[i + 1..j].iter().collect();
                push(&mut out, Tok::Emoji(s), sl, sc);
                col += j + 1 - i;
                i = j + 1;
            }
            a if a.is_ascii_alphabetic() || a == '_' => {
                let mut j = i;
                while j < c.len() && (c[j].is_ascii_alphanumeric() || c[j] == '_') {
                    j += 1;
                }
                let s: String = c[i..j].iter().collect();
                push(&mut out, Tok::Name(s), sl, sc);
                col += j - i;
                i = j;
            }
            _ => {
                let two: String = c[i..(i + 2).min(c.len())].iter().collect();
                let sym = SYMS.iter().find(|s| s.len() == 2 && **s == two).or_else(|| SYMS.iter().find(|s| s.len() == 1 && s.starts_with(ch)));
                match sym {
                    Some(s) => {
                        match *s {
                            "(" | "[" | "{" => depth += 1,
                            ")" | "]" | "}" => depth = depth.saturating_sub(1),
                            _ => {}
                        }
                        push(&mut out, Tok::Sym(s), sl, sc);
                        col += s.len();
                        i += s.len();
                    }
                    None if !ch.is_ascii() => {
                        return Err(Diagnostic::error(sl, sc, format!("`{ch}` can only be used inside text in quotes (or write an emoji as :name:).")));
                    }
                    None => return Err(Diagnostic::error(sl, sc, format!("`{ch}` isn't part of Robtic Rules."))),
                }
            }
        }
    }
    if depth > 0 {
        return Err(Diagnostic::error(line, col, "A bracket was opened but never closed."));
    }
    if !matches!(out.last().map(|t| &t.tok), Some(Tok::Newline) | None) {
        push(&mut out, Tok::Newline, line, col);
    }
    while indents.len() > 1 {
        indents.pop();
        push(&mut out, Tok::Dedent, line, 1);
    }
    push(&mut out, Tok::Eof, line, col);
    Ok(out)
}

/// `#` followed by exactly 3 or 6 hex digits, then not a letter or digit.
fn is_color(c: &[char], i: usize) -> bool {
    let mut j = i + 1;
    while j < c.len() && c[j].is_ascii_hexdigit() {
        j += 1;
    }
    let n = j - i - 1;
    (n == 3 || n == 6) && !(j < c.len() && (c[j].is_ascii_alphanumeric() || c[j] == '_'))
}

/// `:name:` with no spaces: `:fire:`, `:thumbs_up:`.
fn is_emoji(c: &[char], i: usize) -> bool {
    let mut j = i + 1;
    while j < c.len() && (c[j].is_ascii_alphanumeric() || c[j] == '_' || c[j] == '-' || c[j] == '+') {
        j += 1;
    }
    j > i + 1 && j < c.len() && c[j] == ':'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(s: &str) -> Vec<Tok> {
        lex(s).unwrap().into_iter().map(|t| t.tok).collect()
    }

    #[test]
    fn units_and_literals() {
        assert_eq!(
            toks("2d 70% #f97316 :fire: 1.5h"),
            vec![Tok::Duration(172800.0), Tok::Percent(70.0), Tok::Color("#f97316".into()), Tok::Emoji("fire".into()), Tok::Duration(5400.0), Tok::Newline, Tok::Eof]
        );
    }

    #[test]
    fn comments_and_blocks() {
        let t = toks("rule \"x\"\n# note\nthen\n  delete\n\n  # inside\n  warn \"a\"\n");
        assert!(t.contains(&Tok::Indent) && t.contains(&Tok::Dedent));
        assert!(!t.iter().any(|x| matches!(x, Tok::Name(n) if n == "note")));
    }

    #[test]
    fn brackets_ignore_lines() {
        let t = toks("send embed {\n    text: \"a\"\n  color: #fff\n} to here\n");
        assert!(!t.contains(&Tok::Indent));
    }

    #[test]
    fn tabs_refused() {
        assert!(lex("rule \"x\"\n\tdelete\n").is_err());
    }
}
