//! A value of a hub layer written as a formula of the speed of a runner.

use crate::scaling::SPEED_ONE;
use std::fmt;

/// Why a text is not a formula.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormulaError(pub String);

impl fmt::Display for FormulaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FormulaError {}

/// A parsed formula of numbers, `+ - * /`, parentheses, unary minus and `speed`.
#[derive(Debug, Clone, PartialEq)]
pub struct Formula {
    root: Node,
}

#[derive(Debug, Clone, PartialEq)]
enum Node {
    Number(f64),
    Speed,
    Negate(Box<Node>),
    Binary(Box<Node>, u8, Box<Node>),
}

/// The longest text of a formula.
const MAX_LEN: usize = 200;

impl Formula {
    /// Parses `text`; a formula whose result at speed 1 is not a finite number is refused.
    pub fn parse(text: &str) -> Result<Formula, FormulaError> {
        if text.len() > MAX_LEN {
            return Err(FormulaError(format!(
                "a formula has at most {MAX_LEN} characters"
            )));
        }
        let tokens = tokens(text)?;
        if tokens.is_empty() {
            return Err(FormulaError("the formula is empty".into()));
        }
        let mut parser = Parser {
            tokens: &tokens,
            at: 0,
        };
        let root = parser.sum()?;
        if let Some(extra) = parser.peek() {
            return Err(FormulaError(format!("unexpected `{extra}`")));
        }
        let formula = Formula { root };
        if formula.eval(SPEED_ONE).is_none() {
            return Err(FormulaError(
                "the result at speed 1 is not a finite number".into(),
            ));
        }
        Ok(formula)
    }

    /// The value at a speed given in thousandths, rounded up and at least 1; `None` when it is
    /// not a finite number there.
    pub fn eval(&self, speed_milli: u32) -> Option<u64> {
        let value = self
            .root
            .value(f64::from(speed_milli) / f64::from(SPEED_ONE));
        value
            .is_finite()
            .then(|| (value - ROUNDING).ceil().max(1.0) as u64)
    }
}

/// The error of floating point arithmetic that does not round a whole result up.
const ROUNDING: f64 = 1e-9;

impl Node {
    fn value(&self, speed: f64) -> f64 {
        match self {
            Node::Number(n) => *n,
            Node::Speed => speed,
            Node::Negate(inner) => -inner.value(speed),
            Node::Binary(left, op, right) => {
                let (left, right) = (left.value(speed), right.value(speed));
                match op {
                    b'+' => left + right,
                    b'-' => left - right,
                    b'*' => left * right,
                    _ => left / right,
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Token<'a> {
    Number(f64, &'a str),
    Speed,
    Operator(u8),
    Open,
    Close,
}

impl fmt::Display for Token<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Token::Number(_, text) => f.write_str(text),
            Token::Speed => f.write_str("speed"),
            Token::Operator(op) => write!(f, "{}", char::from(*op)),
            Token::Open => f.write_str("("),
            Token::Close => f.write_str(")"),
        }
    }
}

fn tokens(text: &str) -> Result<Vec<Token<'_>>, FormulaError> {
    let mut out = Vec::new();
    let mut rest = text.trim_start();
    while let Some(first) = rest.chars().next() {
        let run = |accept: fn(char) -> bool| rest.find(|c| !accept(c)).unwrap_or(rest.len());
        let (token, len) = match first {
            '+' | '-' | '*' | '/' => (Token::Operator(first as u8), 1),
            '(' => (Token::Open, 1),
            ')' => (Token::Close, 1),
            c if c.is_ascii_digit() || c == '.' => {
                let len = run(|c| c.is_ascii_digit() || c == '.');
                let word = &rest[..len];
                let number = word
                    .parse()
                    .map_err(|_| FormulaError(format!("`{word}` is not a number")))?;
                (Token::Number(number, word), len)
            }
            c if c.is_alphabetic() || c == '_' => {
                let len = run(|c| c.is_alphanumeric() || c == '_');
                let word = &rest[..len];
                if word != "speed" {
                    return Err(FormulaError(format!(
                        "unknown name `{word}`: the only name is `speed`"
                    )));
                }
                (Token::Speed, len)
            }
            other => {
                return Err(FormulaError(format!("unexpected `{other}`")));
            }
        };
        out.push(token);
        rest = rest[len..].trim_start();
    }
    Ok(out)
}

struct Parser<'a> {
    tokens: &'a [Token<'a>],
    at: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<Token<'a>> {
        self.tokens.get(self.at).copied()
    }

    fn next(&mut self) -> Option<Token<'a>> {
        let token = self.peek();
        self.at += 1;
        token
    }

    fn operator(&mut self, of: &[u8]) -> Option<u8> {
        match self.peek() {
            Some(Token::Operator(op)) if of.contains(&op) => {
                self.at += 1;
                Some(op)
            }
            _ => None,
        }
    }

    fn sum(&mut self) -> Result<Node, FormulaError> {
        let mut node = self.product()?;
        while let Some(op) = self.operator(b"+-") {
            node = Node::Binary(Box::new(node), op, Box::new(self.product()?));
        }
        Ok(node)
    }

    fn product(&mut self) -> Result<Node, FormulaError> {
        let mut node = self.unary()?;
        while let Some(op) = self.operator(b"*/") {
            node = Node::Binary(Box::new(node), op, Box::new(self.unary()?));
        }
        Ok(node)
    }

    fn unary(&mut self) -> Result<Node, FormulaError> {
        if self.operator(b"-").is_some() {
            return Ok(Node::Negate(Box::new(self.unary()?)));
        }
        match self.next() {
            Some(Token::Number(n, _)) => Ok(Node::Number(n)),
            Some(Token::Speed) => Ok(Node::Speed),
            Some(Token::Open) => {
                let inner = self.sum()?;
                match self.next() {
                    Some(Token::Close) => Ok(inner),
                    _ => Err(FormulaError("a `)` is missing".into())),
                }
            }
            Some(other) => Err(FormulaError(format!("unexpected `{other}`"))),
            None => Err(FormulaError("unexpected end of the formula".into())),
        }
    }
}
