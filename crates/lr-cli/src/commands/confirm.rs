//! Every question the CLI asks: a yes or no ([`confirm`]) or a choice ([`pick`]). A command that
//! destroys something (`uninstall --purge`, `down --cancel`, `runner remove`, `runner delete`,
//! `client remove`, `cancel --mine`, `upgrade --cancel`, `profile forget`) takes only `yes`; without a terminal only `--yes`
//! confirms.

use std::io::{BufRead, IsTerminal, Write};

/// Where the prompt goes and where the answer comes from.
pub struct Console<'a> {
    /// Whether a person can answer.
    pub terminal: bool,
    /// The answer is read from here.
    pub input: &'a mut dyn BufRead,
    /// The prompt is written here.
    pub out: &'a mut dyn Write,
}

/// How much the answer is allowed to destroy, which decides what says yes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strength {
    /// Nothing is lost: the prompt reads `[y/N]` and `y` or `yes` says yes.
    Normal,
    /// Something is destroyed: the prompt reads `type yes` and only `yes` says yes.
    Destructive,
}

/// Whether the action may go on: `yes`, or the answer `strength` accepts (any case) typed after
/// `question`. Without a terminal nothing is read and the result is an error
/// `"{action}; confirm with --yes"`.
pub fn confirm(
    action: &str,
    question: &str,
    strength: Strength,
    yes: bool,
    console: &mut Console<'_>,
) -> Result<bool, String> {
    if yes {
        return Ok(true);
    }
    if !console.terminal {
        return Err(format!("{action}; confirm with --yes"));
    }
    let hint = match strength {
        Strength::Normal => "[y/N]",
        Strength::Destructive => "type yes",
    };
    let answer = ask(&format!("{question} {hint}: "), console)?;
    Ok(answer == "yes" || (strength == Strength::Normal && answer == "y"))
}

/// [`confirm`] that also prints `aborted` when the answer is no.
pub fn proceed(
    action: &str,
    question: &str,
    strength: Strength,
    yes: bool,
    console: &mut Console<'_>,
) -> Result<bool, String> {
    let ok = confirm(action, question, strength, yes, console)?;
    if !ok {
        let _ = writeln!(console.out, "aborted");
    }
    Ok(ok)
}

/// The index of the choice typed after `question`: its key or its whole word, in any case.
/// Anything else prints `aborted` and gives `None`. Without a terminal nothing is read and the
/// result is the error `refusal`.
pub fn pick(
    refusal: &str,
    question: &str,
    choices: &[(char, &str)],
    console: &mut Console<'_>,
) -> Result<Option<usize>, String> {
    if !console.terminal {
        return Err(refusal.to_string());
    }
    let keys: String = choices.iter().map(|(key, _)| format!("{key}/")).collect();
    let answer = ask(&format!("{question} [{keys}N]: "), console)?;
    let found = choices.iter().position(|(key, word)| {
        answer == key.to_ascii_lowercase().to_string() || answer.eq_ignore_ascii_case(word)
    });
    if found.is_none() {
        let _ = writeln!(console.out, "aborted");
    }
    Ok(found)
}

fn ask(prompt: &str, console: &mut Console<'_>) -> Result<String, String> {
    let _pause = super::slow::pause();
    let _ = write!(console.out, "{prompt}");
    let _ = console.out.flush();
    let mut line = String::new();
    console
        .input
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(line.trim().to_ascii_lowercase())
}

/// The standard input and output of the process, for building a [`Console`].
pub struct Stdio {
    input: std::io::BufReader<std::io::Stdin>,
    out: super::slow::Aside<std::io::Stdout>,
}

impl Stdio {
    /// Takes standard input without holding its lock: a second `Stdio` made in another thread
    /// while this one lives (the rights prompt of a step that `upgrade` runs on a worker
    /// thread) does not wait for this one.
    pub fn new() -> Stdio {
        Stdio {
            input: std::io::BufReader::new(std::io::stdin()),
            out: super::slow::stdout(),
        }
    }

    /// A console on them; a terminal when standard input is one.
    pub fn console(&mut self) -> Console<'_> {
        Console {
            terminal: std::io::stdin().is_terminal(),
            input: &mut self.input,
            out: &mut self.out,
        }
    }
}

impl Default for Stdio {
    fn default() -> Stdio {
        Stdio::new()
    }
}
