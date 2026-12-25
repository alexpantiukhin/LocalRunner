use lr_cli::commands::log_cmd::{grep_lines, no_log_error, regex_lines};
use lr_core::JobId;
use regex::Regex;

const LOG: &str = "a\nb\nERROR one\nc\nd\ne\nf\nERROR two\ng\n";

#[test]
fn only_the_matching_lines_without_context() {
    assert_eq!(grep_lines(LOG, "ERROR", 0), "ERROR one\nERROR two\n");
}

#[test]
fn context_lines_surround_each_match_and_distant_groups_are_told_apart() {
    assert_eq!(
        grep_lines(LOG, "ERROR", 1),
        "b\nERROR one\nc\n--\nf\nERROR two\ng\n"
    );
}

#[test]
fn overlapping_context_is_not_printed_twice_and_nothing_matching_is_empty() {
    assert_eq!(
        grep_lines(LOG, "ERROR", 3),
        "a\nb\nERROR one\nc\nd\ne\nf\nERROR two\ng\n"
    );
    assert_eq!(grep_lines(LOG, "absent", 2), "");
}

#[test]
fn log_takes_full_and_grep_but_not_both_with_tail_or_follow() {
    use clap::Parser;
    let parse = |args: &[&str]| {
        let mut v = vec!["localrunner", "log", "j1"];
        v.extend(args);
        lr_cli::commands::Cli::try_parse_from(v)
    };
    assert!(parse(&["--full"]).is_ok());
    assert!(parse(&["--grep", "x", "--around", "2"]).is_ok());
    assert!(parse(&["--full", "--tail", "5"]).is_err());
    assert!(parse(&["--grep", "x", "-f"]).is_err());
    assert!(parse(&["--around", "2"]).is_err());
}

#[test]
fn a_regular_expression_finds_alternatives_and_line_anchors() {
    let log = "error: a\r\ntest x ... FAILED\r\nok FAILED later\r\nlast FAILED";
    let re = |p: &str| Regex::new(p).unwrap();
    assert_eq!(
        regex_lines(log, &re("^error|^test .* FAILED$"), 0),
        "error: a\r\ntest x ... FAILED\r\n"
    );
    assert_eq!(regex_lines(log, &re("FAILED$"), 0).lines().count(), 2);
    assert_eq!(
        regex_lines(LOG, &re("^ERROR (one|two)$"), 1),
        grep_lines(LOG, "ERROR", 1)
    );
    assert_eq!(regex_lines(log, &re("absent"), 2), "");
}

#[test]
fn a_carriage_return_that_ends_no_line_is_part_of_the_line() {
    let end = Regex::new("a$").unwrap();
    assert_eq!(regex_lines("a\r", &end, 0), "");
    assert_eq!(regex_lines("a\r\n", &end, 0), "a\r\n");
}

#[test]
fn log_takes_regex_like_grep() {
    use clap::Parser;
    let parse = |args: &[&str]| {
        let mut v = vec!["localrunner", "log", "j1"];
        v.extend(args);
        lr_cli::commands::Cli::try_parse_from(v)
    };
    assert!(parse(&["--regex", "a|b"]).is_ok());
    assert!(parse(&["--regex", "a", "--around", "2", "--tail", "5"]).is_ok());
    assert!(parse(&["--regex", "a", "--grep", "b"]).is_err());
    assert!(parse(&["--regex", "a", "--full"]).is_err());
    assert!(parse(&["--regex", "a", "-f"]).is_err());
    let said = parse(&["--regex", "("]).unwrap_err().to_string();
    assert!(
        said.contains("--regex") && said.contains("unclosed group"),
        "{said}"
    );
}

#[test]
fn a_recorded_order_without_a_log_is_not_reported_as_missing() {
    let job = JobId("j7".into());
    let said = no_log_error(
        &job,
        "job j7\nbroker local\nwaits rejected: no matching runner (rejected_no_matching_runner)",
    );
    assert!(said.starts_with("job j7 has no log"), "{said}");
    assert!(said.contains("rejected: no matching runner"), "{said}");
    assert!(!said.contains("not found"), "{said}");
}

#[test]
fn no_log_error_takes_its_reason_from_above_the_routing_block() {
    let said = no_log_error(
        &lr_core::JobId("j1".into()),
        "finished: cancelled\nrouting: default preference\n  1. local: configured order\n",
    );
    assert_eq!(said, "job j1 has no log: finished: cancelled");
}
