//! What the printers and the parsers share: how a name is written, and a cursor that reads a text and
//! says where in it an error is.

use std::fmt;

use crate::types::Name;

/// What is wrong with a text, and where.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("line {line}, column {column}: {problem}")]
pub struct ParseError {
    /// From 1, as is the column, which counts characters.
    pub line: usize,
    pub column: usize,
    pub problem: String,
}

/// Words that end an expression or start one, so a name that is one of them is quoted.
const RESERVED: [&str; 13] = [
    "if", "then", "else", "in", "over", "for", "where", "weight", "NA", "True", "False", "nan",
    "inf",
];

/// A name as it is written: in backquotes if it is reserved or not an identifier.
pub(crate) struct Written<'a>(pub &'a str);

impl fmt::Display for Written<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = self.0;
        if word(name).len() == name.len() && !name.is_empty() && !RESERVED.contains(&name) {
            return f.write_str(name);
        }
        write!(f, "`{}`", name.replace('\\', r"\\").replace('`', r"\`"))
    }
}

/// Some names with commas between them.
pub(crate) fn listed<'a>(names: impl IntoIterator<Item = &'a Name>) -> String {
    let names = names.into_iter().map(|name| Written(name).to_string());
    names.collect::<Vec<_>>().join(", ")
}

pub(crate) fn in_identifier(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The identifier that a text starts with, which may be empty.
fn word(text: &str) -> &str {
    if text.starts_with(char::is_numeric) {
        return "";
    }
    let end = text.find(|c| !in_identifier(c)).unwrap_or(text.len());
    &text[..end]
}

/// A place in a text. Reading passes over space, line ends and comments, which mean nothing.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Cursor<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Cursor<'a> {
    pub fn new(text: &'a str) -> Cursor<'a> {
        Cursor { text, at: 0 }
    }

    /// What is left, from the next thing that means something.
    pub fn rest(&mut self) -> &'a str {
        loop {
            let left = &self.text[self.at..];
            let left = left.trim_start();
            self.at = self.text.len() - left.len();
            if !left.starts_with('#') {
                return left;
            }
            self.at += left.find('\n').unwrap_or(left.len());
        }
    }

    /// Pass over the next `bytes`, without looking for comments in them.
    pub fn pass(&mut self, bytes: usize) {
        self.at += bytes;
    }

    /// Whether the name that was just read is the first thing in parentheses.
    pub fn is_opened_before(self, name: &str) -> bool {
        let before = self.text[..self.at].trim_end();
        let before = before.strip_suffix(&*Written(name).to_string());
        before.is_some_and(|before| before.trim_end().ends_with('('))
    }

    pub fn error<T>(mut self, problem: impl Into<String>) -> Result<T, ParseError> {
        self.rest();
        let before = &self.text[..self.at];
        let line = before.rfind('\n').map_or(0, |end| end + 1);
        Err(ParseError {
            line: before.matches('\n').count() + 1,
            column: before[line..].chars().count() + 1,
            problem: problem.into(),
        })
    }

    pub fn expected<T>(mut self, what: &str) -> Result<T, ParseError> {
        let rest = self.rest();
        let found = match (word(rest), rest.chars().next()) {
            (_, None) => "the end".to_string(),
            ("", Some(c)) => format!("`{c}`"),
            (word, _) => format!("`{word}`"),
        };
        self.error(format!("expected {what}, and found {found}"))
    }

    pub fn next_is(mut self, symbol: &str) -> bool {
        self.rest().starts_with(symbol)
    }

    /// Whether this is next, and is not the start of a longer word.
    pub fn next_is_all(mut self, symbol: &str) -> bool {
        let rest = self.rest().strip_prefix(symbol);
        rest.is_some_and(|rest| !rest.starts_with(in_identifier))
    }

    pub fn eat(&mut self, symbol: &str) -> bool {
        let is_next = self.next_is(symbol);
        if is_next {
            self.rest();
            self.pass(symbol.len());
        }
        is_next
    }

    pub fn expect(&mut self, symbol: &str) -> Result<(), ParseError> {
        match self.eat(symbol) {
            true => Ok(()),
            false => self.expected(&format!("`{symbol}`")),
        }
    }

    /// The next word, if it is one and has no quotes.
    pub fn word(mut self) -> &'a str {
        word(self.rest())
    }

    pub fn eat_word(&mut self, expected: &str) -> bool {
        let is_next = self.word() == expected;
        if is_next {
            self.rest();
            self.pass(expected.len());
        }
        is_next
    }

    /// An identifier that is not reserved, or anything in backquotes.
    pub fn name(&mut self) -> Result<Name, ParseError> {
        let rest = self.rest();
        let name = word(rest);
        if !name.is_empty() && !RESERVED.contains(&name) {
            self.pass(name.len());
            return Ok(name.into());
        }
        match rest.starts_with('`') {
            true => self.quoted('`').map(Name::from),
            false => self.expected("a name"),
        }
    }

    /// Whether a name is next, and then this symbol.
    pub fn is_name_before(mut self, symbol: &str) -> bool {
        self.name().is_ok() && self.next_is(symbol)
    }

    /// What is between two of these quotes. A backslash is before one that is inside, before another
    /// backslash, and in `\n`, `\r`, `\t`, `\0` and `\u{…}`.
    pub fn quoted(&mut self, quote: char) -> Result<String, ParseError> {
        let start = *self;
        let mut chars = self.rest().char_indices();
        chars.next();
        let mut read = String::new();
        while let Some((_, c)) = chars.next() {
            if c == quote {
                self.pass(chars.offset());
                return Ok(read);
            }
            read.push(match c {
                '\\' => match chars.next().map(|(_, c)| c) {
                    Some('n') => '\n',
                    Some('r') => '\r',
                    Some('t') => '\t',
                    Some('0') => '\0',
                    Some('u') => {
                        let digits: String = chars
                            .by_ref()
                            .map(|(_, c)| c)
                            .take_while(|c| *c != '}')
                            .collect();
                        let code = u32::from_str_radix(digits.trim_start_matches('{'), 16);
                        match code.ok().and_then(char::from_u32) {
                            Some(c) => c,
                            None => return start.error(format!("`{digits}` is not a character")),
                        }
                    }
                    Some(c) => c,
                    None => break,
                },
                c => c,
            });
        }
        start.error(format!("no {quote} ends this"))
    }
}
