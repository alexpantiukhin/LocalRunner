//! The layout of `explain` for a waiting order: why it waits, the queue ahead and the other
//! brokers, with the details behind `--verbose`.

use super::profile_summary::scaled_text;
use super::read_cmd::other_broker_lines;
use super::ExplainArgs;
use crate::dashboard::FitRow;
use crate::render::Card;
use lr_proto::{BlockingJob, WaitDetail, WaitParts};

/// The card of the waiting order that `asked` names, held by `broker`; `rows` are the verdicts
/// of the runners of all brokers, of which those of `broker` are left out.
pub fn waiting_card(
    asked: &ExplainArgs,
    broker: &str,
    parts: &WaitParts,
    detail: Option<&WaitDetail>,
    rows: &[FitRow],
) -> Card {
    let (job, verbose) = (asked.job.as_str(), asked.verbose);
    let mut card = Card::new();
    card.row("why", parts.reason.as_str());
    card.row("job", job);
    card.row("broker", broker);
    let not_moved = parts.not_moved.iter().flat_map(|why| why.lines());
    block(
        &mut card,
        "not moved",
        not_moved.map(str::to_string).collect(),
    );
    if let Some(detail) = detail {
        block(&mut card, "queue ahead", queue_lines(detail));
        if verbose {
            card.row("bound", detail.bound());
        }
    }
    let others = match verbose {
        true => other_broker_lines(broker, rows),
        false => broker_summaries(broker, rows),
    };
    block(&mut card, "other brokers", others);
    if !verbose {
        card.row("details", verbose_command(asked));
        return card;
    }
    block(&mut card, "not suitable", parts.unsuited.clone());
    if !parts.labels.is_empty() {
        card.row("profile labels", parts.labels.join(", "));
    }
    card.row_opt("priority", parts.priority.as_deref());
    card.row_opt("runner order", parts.runner_order.as_deref());
    if let Some(routing) = &parts.routing {
        let routing = routing.strip_prefix("routing: ").unwrap_or(routing);
        block(
            &mut card,
            "routing",
            routing.lines().map(str::to_string).collect(),
        );
    }
    card
}

fn verbose_command(asked: &ExplainArgs) -> String {
    let mut command = format!("localrunner explain {}", asked.job);
    for (flag, value) in [("--broker", &asked.broker), ("--client", &asked.client)] {
        if let Some(value) = value {
            command.push_str(&format!(" {flag} {value}"));
        }
    }
    command.push_str(" --verbose");
    command
}

fn block(card: &mut Card, label: &str, lines: Vec<String>) {
    for (i, line) in lines.into_iter().enumerate() {
        card.row(if i == 0 { label } else { "" }, line);
    }
}

fn padded(text: &str, width: usize) -> String {
    format!("{text}{}", " ".repeat(width.saturating_sub(chars(text))))
}

fn chars(text: &str) -> usize {
    text.chars().count()
}

fn name(job: &BlockingJob) -> String {
    match &job.slot {
        Some(runner) => runner.clone(),
        None => job.job.to_string(),
    }
}

fn state(job: &BlockingJob) -> &'static str {
    match (&job.slot, job.running) {
        (Some(_), _) => "slot",
        (None, true) => "running",
        (None, false) => "queued",
    }
}

fn queue_lines(detail: &WaitDetail) -> Vec<String> {
    let width = |f: &dyn Fn(&BlockingJob) -> String| {
        detail
            .blocking
            .iter()
            .map(|b| chars(&f(b)))
            .max()
            .unwrap_or(0)
    };
    let names = width(&name);
    let states = width(&|b| state(b).to_string());
    let timings = width(&BlockingJob::timing);
    let mut lines: Vec<String> = detail
        .blocking
        .iter()
        .map(|b| {
            let who: Vec<String> = [("profile", &b.profile), ("label", &b.label)]
                .into_iter()
                .filter_map(|(what, v)| v.as_ref().map(|v| format!("{what} {v}")))
                .collect();
            format!(
                "{}  {}  {}  {}",
                padded(&name(b), names),
                padded(state(b), states),
                padded(&b.timing(), timings),
                who.join(", ")
            )
            .trim_end()
            .to_string()
        })
        .collect();
    if detail.unnamed > 0 {
        lines.push(format!(
            "{} more ahead that you may not see",
            detail.unnamed
        ));
    }
    lines.push(detail.short_bound());
    lines
}

fn broker_summaries(holder: &str, rows: &[FitRow]) -> Vec<String> {
    let mut brokers: Vec<(&str, Vec<String>)> = Vec::new();
    for row in rows.iter().filter(|r| r.broker != holder) {
        let at = match brokers.iter().position(|(b, _)| *b == row.broker) {
            Some(at) => at,
            None => {
                brokers.push((&row.broker, Vec::new()));
                brokers.len() - 1
            }
        };
        if row.fit.fits {
            let runner = &row.fit.runner;
            brokers[at].1.push(match scaled_text(&row.fit) {
                Some(values) => format!("{runner} ({values})"),
                None => runner.clone(),
            });
        }
    }
    let width = brokers.iter().map(|(b, _)| chars(b)).max().unwrap_or(0);
    brokers
        .into_iter()
        .map(|(broker, fitting)| {
            let verdict = match fitting.is_empty() {
                true => "does not fit".to_string(),
                false => format!("fits: {}", fitting.join(", ")),
            };
            format!("{}  {verdict}", padded(broker, width))
        })
        .collect()
}
