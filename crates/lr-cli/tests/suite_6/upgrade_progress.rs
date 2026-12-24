use lr_cli::commands::progress::{erase, rewrite};
use lr_cli::commands::service_cmd::jobs_line;
use lr_cli::commands::upgrade_fetch::{compose_note, Progress};
use std::time::Duration;

const MB: u64 = 1024 * 1024;

fn at(secs: u64) -> Duration {
    Duration::from_secs(secs)
}

#[test]
fn a_small_first_chunk_prints_nothing() {
    let mut p = Progress::default();
    assert_eq!(p.observe("a.zip", 64 * 1024, Some(40 * MB), at(0)), None);
}

#[test]
fn a_line_is_printed_for_every_eight_megabytes_with_percent_rate_and_time_left() {
    let mut p = Progress::default();
    assert_eq!(p.observe("a.zip", 7 * MB, Some(40 * MB), at(0)), None);
    assert_eq!(
        p.observe("a.zip", 8 * MB, Some(40 * MB), at(2)).as_deref(),
        Some("  a.zip: 8 of 40 MB (20%), 4.0 MB/s, about 8 s left")
    );
    assert_eq!(p.observe("a.zip", 12 * MB, Some(40 * MB), at(3)), None);
    assert_eq!(
        p.observe("a.zip", 16 * MB, Some(40 * MB), at(4)).as_deref(),
        Some("  a.zip: 16 of 40 MB (40%), 4.0 MB/s, about 6 s left")
    );
}

#[test]
fn a_slow_download_prints_a_line_every_two_seconds() {
    let mut p = Progress::default();
    assert_eq!(p.observe("a.zip", MB, Some(40 * MB), at(0)), None);
    assert_eq!(p.observe("a.zip", MB + 1, Some(40 * MB), at(1)), None);
    assert_eq!(
        p.observe("a.zip", 2 * MB, Some(40 * MB), at(2)).as_deref(),
        Some("  a.zip: 2 of 40 MB (5%), 1.0 MB/s, about 38 s left")
    );
    assert_eq!(p.observe("a.zip", 2 * MB, Some(40 * MB), at(4)), None);
}

#[test]
fn the_end_of_the_file_is_always_reported() {
    let mut p = Progress::default();
    assert_eq!(
        p.observe("a.zip", 3 * MB, Some(3 * MB), at(1)).as_deref(),
        Some("  a.zip: 3 of 3 MB (100%)")
    );
}

#[test]
fn an_unknown_total_prints_only_the_size_so_far() {
    let mut p = Progress::default();
    assert_eq!(
        p.observe("a.zip", 9 * MB, None, at(3)).as_deref(),
        Some("  a.zip: 9 MB")
    );
}

#[test]
fn a_second_file_starts_counting_again() {
    let mut p = Progress::default();
    p.observe("a.zip", 20 * MB, Some(20 * MB), at(1));
    assert_eq!(p.observe("b.zip", MB, Some(30 * MB), at(1)), None);
}

#[test]
fn compose_files_are_named_as_edited_in_place_and_without_them_nothing_is_said() {
    assert_eq!(compose_note(&[]), "");
    let note = compose_note(&["a/compose.yml".into(), "b.yml".into()]);
    assert!(
        note.contains("a/compose.yml, b.yml") && note.contains("in place"),
        "{note}"
    );
    assert!(note.contains("downloaded and verified first"), "{note}");
}

#[test]
fn the_update_service_line_names_the_running_jobs() {
    assert_eq!(jobs_line(0), "no job runs now");
    assert!(jobs_line(1).starts_with("1 job runs now"));
    assert!(jobs_line(3).starts_with("3 jobs run now"));
}

#[test]
fn on_a_terminal_the_line_is_due_every_200_ms_and_has_percent_rate_and_time_left() {
    let ms = Duration::from_millis;
    let mut p = Progress::in_place();
    assert_eq!(p.observe("a.zip", 64 * 1024, Some(40 * MB), ms(0)), None);
    assert_eq!(
        p.observe("a.zip", MB, Some(40 * MB), ms(200)).as_deref(),
        Some("  downloading: 1 of 40 MB (2%), 5.0 MB/s, about 8 s left")
    );
    assert_eq!(p.observe("a.zip", MB + 1, Some(40 * MB), ms(300)), None);
    assert_eq!(
        p.observe("a.zip", 2 * MB, Some(40 * MB), ms(400))
            .as_deref(),
        Some("  downloading: 2 of 40 MB (5%), 5.0 MB/s, about 8 s left")
    );
}

#[test]
fn a_rewritten_line_covers_the_longer_one_before_it() {
    assert_eq!(rewrite("ab"), format!("\r{:<79}", "ab"));
    assert_eq!(rewrite(&"x".repeat(100)), format!("\r{}", "x".repeat(79)));
    assert_eq!(erase(), format!("\r{:79}\r", ""));
}

#[test]
fn the_progress_line_fits_80_columns() {
    let name = "localrunner-0.34.0-x86_64-unknown-linux-gnu-with-a-very-long-suffix.tar.gz";
    let total = 8 * 1024 * MB;
    let mut p = Progress::in_place();
    p.observe(name, MB, Some(total), Duration::ZERO);
    let line = p
        .observe(name, 3 * 1024 * MB, Some(total), Duration::from_secs(3600))
        .expect("a line is due");
    assert!(line.chars().count() <= 79, "{line}");
}
