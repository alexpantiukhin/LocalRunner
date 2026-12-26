//! A status line rewritten in place on a terminal.

/// The columns a status line takes.
pub const WIDTH: usize = 79;

/// `text` written over the current line: cut to 79 columns and padded to them, so it covers a
/// longer line before it without wrapping in a terminal of 80 columns.
pub fn rewrite(text: &str) -> String {
    format!("\r{text:<WIDTH$.WIDTH$}")
}

/// Blanks the current line and returns to its start.
pub fn erase() -> String {
    format!("\r{:WIDTH$}\r", "")
}
