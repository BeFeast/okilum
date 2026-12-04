//! Minimal KQL subset parser and evaluator for the synthetic `FakeKibana` server.
//!
//! Supported subset: `field:value`, `field:"phrase"`, `and`, `or`, `not`, and
//! parentheses. Anything outside this subset returns a syntax error so the fake
//! server responds with Kibana's HTTP 400 envelope. No general KQL parity is claimed.
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Expr {
    Term { field: String, value: TermValue },
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TermValue {
    Word(String),
    Phrase(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    LParen,
    RParen,
    Colon,
    Word(String),
    Quoted(String),
}

pub(super) fn parse(input: &str) -> Result<Option<Expr>, String> {
    if input.trim().is_empty() {
        return Ok(None);
    }
    let tokens = tokenize(input)?;
    let mut parser = Parser { tokens, pos: 0 };
    let expr = parser.parse_or()?;
    if let Some(extra) = parser.peek() {
        return Err(format!("unexpected token `{}`", describe(extra)));
    }
    Ok(Some(expr))
}

pub(super) fn eval(expr: &Expr, source: &Value) -> bool {
    match expr {
        Expr::Term { field, value } => {
            super::lookup(source, field).is_some_and(|actual| matches_value(&actual, value))
        }
        Expr::Not(inner) => !eval(inner, source),
        Expr::And(left, right) => eval(left, source) && eval(right, source),
        Expr::Or(left, right) => eval(left, source) || eval(right, source),
    }
}

fn tokenize(input: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let mut chars = input.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        match ch {
            '(' => {
                chars.next();
                tokens.push(Token::LParen);
            }
            ')' => {
                chars.next();
                tokens.push(Token::RParen);
            }
            ':' => {
                chars.next();
                tokens.push(Token::Colon);
            }
            '"' => {
                chars.next();
                let mut phrase = String::new();
                let mut closed = false;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '\\' => match chars.next() {
                            Some('"') => phrase.push('"'),
                            Some('\\') => phrase.push('\\'),
                            Some(other) => {
                                return Err(format!("unsupported escape `\\{other}` in phrase"));
                            }
                            None => return Err("unterminated escape in quoted phrase".into()),
                        },
                        other => phrase.push(other),
                    }
                }
                if !closed {
                    return Err("unterminated quoted phrase".into());
                }
                tokens.push(Token::Quoted(phrase));
            }
            c if is_word_char(c) => {
                let mut word = String::new();
                while let Some(&c) = chars.peek() {
                    if is_word_char(c) {
                        word.push(c);
                        chars.next();
                    } else {
                        break;
                    }
                }
                tokens.push(Token::Word(word));
            }
            other => {
                return Err(format!("unsupported character `{other}`"));
            }
        }
    }
    Ok(tokens)
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '@')
}

fn is_keyword(word: &str) -> bool {
    word.eq_ignore_ascii_case("and")
        || word.eq_ignore_ascii_case("or")
        || word.eq_ignore_ascii_case("not")
}

fn describe(token: &Token) -> String {
    match token {
        Token::LParen => "(".into(),
        Token::RParen => ")".into(),
        Token::Colon => ":".into(),
        Token::Word(w) => w.clone(),
        Token::Quoted(s) => format!("\"{s}\""),
    }
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.pos).cloned();
        if token.is_some() {
            self.pos += 1;
        }
        token
    }

    fn eat_keyword(&mut self, keyword: &str) -> bool {
        if let Some(Token::Word(word)) = self.peek() {
            if word.eq_ignore_ascii_case(keyword) {
                self.pos += 1;
                return true;
            }
        }
        false
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_and()?;
        while self.eat_keyword("or") {
            let right = self.parse_and()?;
            left = Expr::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_not()?;
        while self.eat_keyword("and") {
            let right = self.parse_not()?;
            left = Expr::And(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<Expr, String> {
        if self.eat_keyword("not") {
            let inner = self.parse_not()?;
            return Ok(Expr::Not(Box::new(inner)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.next() {
            Some(Token::LParen) => {
                let inner = self.parse_or()?;
                match self.next() {
                    Some(Token::RParen) => Ok(inner),
                    Some(other) => Err(format!("expected `)`, found `{}`", describe(&other))),
                    None => Err("expected `)`, found end of input".into()),
                }
            }
            Some(Token::Word(field)) => {
                if is_keyword(&field) {
                    return Err(format!("unexpected keyword `{field}`"));
                }
                match self.next() {
                    Some(Token::Colon) => {}
                    Some(other) => {
                        return Err(format!(
                            "expected `:` after `{field}`, found `{}`",
                            describe(&other)
                        ));
                    }
                    None => return Err(format!("expected `:` after `{field}`")),
                }
                let value = match self.next() {
                    Some(Token::Word(word)) if !is_keyword(&word) => TermValue::Word(word),
                    Some(Token::Quoted(phrase)) => TermValue::Phrase(phrase),
                    Some(other) => {
                        return Err(format!(
                            "expected value after `{field}:`, found `{}`",
                            describe(&other)
                        ));
                    }
                    None => return Err(format!("expected value after `{field}:`")),
                };
                Ok(Expr::Term { field, value })
            }
            Some(other) => Err(format!("unexpected `{}`", describe(&other))),
            None => Err("unexpected end of input".into()),
        }
    }
}

fn matches_value(actual: &Value, expected: &TermValue) -> bool {
    match actual {
        Value::Array(items) => items.iter().any(|item| matches_value(item, expected)),
        Value::Bool(b) => {
            let needle = match expected {
                TermValue::Word(s) | TermValue::Phrase(s) => s.as_str(),
            };
            (*b && needle.eq_ignore_ascii_case("true"))
                || (!*b && needle.eq_ignore_ascii_case("false"))
        }
        Value::Number(n) => {
            let needle = match expected {
                TermValue::Word(s) | TermValue::Phrase(s) => s.as_str(),
            };
            n.to_string() == needle
        }
        Value::String(s) => match expected {
            TermValue::Word(word) => {
                s.eq_ignore_ascii_case(word)
                    || (s.chars().any(char::is_whitespace)
                        && s.split(|c: char| !is_word_char(c))
                            .any(|token| token.eq_ignore_ascii_case(word)))
            }
            TermValue::Phrase(phrase) => {
                s.eq_ignore_ascii_case(phrase)
                    || (!phrase.is_empty() && contains_phrase_case_insensitive(s, phrase))
            }
        },
        Value::Null | Value::Object(_) => false,
    }
}

fn contains_phrase_case_insensitive(haystack: &str, needle: &str) -> bool {
    let hay = haystack.to_lowercase();
    let ned = needle.to_lowercase();
    let starts_alnum = ned.chars().next().is_some_and(char::is_alphanumeric);
    let ends_alnum = ned.chars().next_back().is_some_and(char::is_alphanumeric);
    let mut start = 0;
    while let Some(offset) = hay[start..].find(&ned) {
        let begin = start + offset;
        let end = begin + ned.len();
        let left_ok = !starts_alnum
            || hay[..begin]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric());
        let right_ok = !ends_alnum
            || hay[end..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric());
        if left_ok && right_ok {
            return true;
        }
        let Some(step) = hay[begin..].chars().next().map(char::len_utf8) else {
            break;
        };
        start = begin + step;
    }
    false
}
