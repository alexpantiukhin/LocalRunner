//! A value of a hub layer written as a formula of the speed of a runner.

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

impl Formula {
    /// Parses `text`; a formula whose result at speed 1 is not a finite number is refused.
    pub fn parse(text: &str) -> Result<Formula, FormulaError> {
        let _ = (text, Node::Speed, Node::Number(0.0));
        let _ = Node::Negate(Box::new(Node::Speed));
        let _ = Node::Binary(Box::new(Node::Speed), b'+', Box::new(Node::Speed));
        Err(FormulaError("not implemented".into()))
    }

    /// The value at a speed given in thousandths, rounded up and at least 1; `None` when it is
    /// not a finite number there.
    pub fn eval(&self, speed_milli: u32) -> Option<u64> {
        let _ = (&self.root, speed_milli);
        None
    }
}
