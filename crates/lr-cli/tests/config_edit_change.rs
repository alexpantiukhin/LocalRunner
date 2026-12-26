use lr_abstractions::fakes::ManualClock;
use lr_cli::config_edit::{
    add_local_user, backup_failure, needs_rights, plan, write, write_with_counter, Change, Target,
};
use lr_cli::paths::Layout;
use lr_core::Timestamp;
use std::path::PathBuf;

fn scratch(name: &str) -> (Layout, PathBuf) {
    let dir = std::env::temp_dir().join(format!("lr-cfg-change-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    (Layout::new(dir.clone(), dir.clone()), dir)
}

fn change(path: PathBuf, before: &str, after: &str) -> Change {
    Change {
        path,
        copied_from: None,
        before: before.into(),
        after: after.into(),
        warnings: Vec::new(),
        widens: Vec::new(),
    }
}

#[test]
fn diff_names_the_path_and_the_changed_line() {
    let c = change(
        PathBuf::from("cfg/x.toml"),
        "a = 1\nb = 2\nc = 3\n",
        "a = 1\nb = 5\nc = 3\n",
    );
    let diff = c.diff();
    assert!(
        diff.starts_with("--- cfg/x.toml\n+++ cfg/x.toml\n"),
        "{diff}"
    );
    assert!(diff.contains("-b = 2\n+b = 5\n"), "{diff}");
    assert!(diff.contains(" a = 1\n"), "{diff}");
    assert!(diff.contains("@@ -1,3 +1,3 @@"), "{diff}");
}

#[test]
fn noop_when_value_equal() {
    let c = change(PathBuf::from("x"), "a = 1\n", "a = 1\n");
    assert!(c.is_noop());
    assert!(!change(PathBuf::from("x"), "a = 1\n", "a = 2\n").is_noop());
}

#[test]
fn write_makes_backup_then_replaces() {
    let (_, dir) = scratch("backup");
    let path = dir.join("hub-policy.toml");
    std::fs::write(&path, "old\n").unwrap();
    let clock = ManualClock::new(Timestamp(1_795_459_151_000));
    let backup = write(&change(path.clone(), "old\n", "new\n"), &clock).unwrap();
    assert_eq!(backup, dir.join("hub-policy.toml.bak-20261123T183911"));
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), "old\n");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "new\n");
    let temps = std::fs::read_dir(&dir)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".tmp-")
        })
        .count();
    assert_eq!(temps, 0);
}

#[test]
fn write_without_existing_file_makes_no_backup() {
    let (_, dir) = scratch("fresh");
    let path = dir.join("logging.toml");
    let clock = ManualClock::new(Timestamp(1_795_459_151_000));
    let back = write(&change(path.clone(), "", "a = 1\n"), &clock).unwrap();
    assert_eq!(back, path);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "a = 1\n");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
}

#[test]
fn write_leaves_original_when_rename_fails() {
    let (_, dir) = scratch("renamefail");
    let path = dir.join("target");
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("keep"), "x").unwrap();
    let clock = ManualClock::new(Timestamp(1_795_459_151_000));
    assert!(write(&change(path.clone(), "", "new\n"), &clock).is_err());
    assert!(path.join("keep").exists());
    let names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["target".to_string()]);
}

#[test]
fn widens_lists_allow_elevated() {
    let (layout, dir) = scratch("widens");
    std::fs::write(
        dir.join("runner.toml"),
        "name = \"ci\"\n[env]\npath = \"/bin\"\n\n[limits]\nmax_job_timeout_s = 3600\n",
    )
    .unwrap();
    let c = plan(&layout, &Target::Runner("ci".into()), |d| {
        d.set("allow_elevated", "true", false)
    })
    .unwrap();
    assert_eq!(c.widens, vec!["allow_elevated".to_string()]);
    assert!(c.after.contains("allow_elevated = true"));
    let again = plan(&layout, &Target::Runner("ci".into()), |d| {
        d.set("allow_elevated", "false", false)
    })
    .unwrap();
    assert!(again.widens.is_empty());
}

#[test]
fn plan_reads_a_missing_file_as_empty() {
    let (layout, dir) = scratch("missing");
    let c = plan(&layout, &Target::Hub, |d| {
        d.set("brokers.order", "[\"office\"]", false)
    })
    .unwrap();
    assert_eq!(c.before, "");
    assert_eq!(c.path, dir.join("hub-policy.toml"));
    assert!(c.after.contains("office"));
}

#[test]
fn plan_refuses_invalid_policy_and_writes_nothing() {
    let (layout, dir) = scratch("invalid");
    assert!(plan(&layout, &Target::Hub, |d| d.set("bogus.key", "1", false)).is_err());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
}

#[test]
fn needs_rights_is_false_for_a_writable_directory() {
    let (_, dir) = scratch("rights");
    assert!(!needs_rights(&dir.join("sub").join("f.toml")));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
}

#[test]
fn needs_rights_keeps_a_foreign_probe_file() {
    let (_, dir) = scratch("probe");
    let foreign = dir.join(format!(".probe-{}", std::process::id()));
    std::fs::write(&foreign, "mine").unwrap();
    assert!(!needs_rights(&dir.join("f.toml")));
    assert_eq!(std::fs::read_to_string(&foreign).unwrap(), "mine");
}

#[test]
fn second_write_in_the_same_second_keeps_the_older_backup() {
    let (_, dir) = scratch("twice");
    let path = dir.join("hub-policy.toml");
    std::fs::write(&path, "one\n").unwrap();
    let clock = ManualClock::new(Timestamp(1_795_459_151_000));
    let first = write(&change(path.clone(), "one\n", "two\n"), &clock).unwrap();
    let second = write(&change(path.clone(), "two\n", "three\n"), &clock).unwrap();
    assert_ne!(first, second);
    assert_eq!(second, dir.join("hub-policy.toml.bak-20261123T183911-2"));
    assert_eq!(std::fs::read_to_string(&first).unwrap(), "one\n");
    assert_eq!(std::fs::read_to_string(&second).unwrap(), "two\n");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "three\n");
}

#[test]
fn a_foreign_file_with_the_old_temp_name_is_not_truncated() {
    let (_, dir) = scratch("foreigntemp");
    let path = dir.join("logging.toml");
    std::fs::write(&path, "old\n").unwrap();
    let foreign = dir.join(format!("logging.toml.tmp-{}", std::process::id()));
    std::fs::write(&foreign, "mine").unwrap();
    let clock = ManualClock::new(Timestamp(1_795_459_151_000));
    write(&change(path.clone(), "old\n", "new\n"), &clock).unwrap();
    assert_eq!(std::fs::read_to_string(&foreign).unwrap(), "mine");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "new\n");
}

#[test]
fn diff_shows_a_missing_trailing_newline() {
    let c = change(PathBuf::from("x"), "a = 1\n", "a = 1");
    assert!(!c.is_noop());
    let diff = c.diff();
    assert!(
        diff.contains("-a = 1\n+a = 1\n\\ No newline at end of file\n"),
        "{diff}"
    );
}

#[test]
fn diff_shows_line_ending_changes() {
    let c = change(PathBuf::from("x"), "a = 1\r\nb = 2\r\n", "a = 1\nb = 2\n");
    assert!(!c.is_noop());
    let diff = c.diff();
    assert!(diff.contains("-a = 1\r\n"), "{diff}");
    assert!(diff.contains("+a = 1\n"), "{diff}");
}

#[test]
fn widens_lists_same_user_and_skips_already_true() {
    let (layout, dir) = scratch("widens2");
    std::fs::write(
        dir.join("runner.toml"),
        "name = \"ci\"\nallow_elevated = true\n[env]\npath = \"/bin\"\n\n[limits]\nmax_job_timeout_s = 3600\n",
    )
    .unwrap();
    let c = plan(&layout, &Target::Runner("ci".into()), |d| {
        d.set("allow_elevated", "true", false)?;
        d.set("allow_same_user_as_broker", "true", false)
    })
    .unwrap();
    assert_eq!(c.widens, vec!["allow_same_user_as_broker".to_string()]);
}

#[cfg(unix)]
#[test]
fn write_keeps_the_permissions_of_the_file_and_its_backup() {
    use std::os::unix::fs::PermissionsExt;
    let (_, dir) = scratch("mode");
    let path = dir.join("logging.toml");
    std::fs::write(&path, "old\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let clock = ManualClock::new(Timestamp(1_795_459_151_000));
    let backup = write(&change(path.clone(), "old\n", "new\n"), &clock).unwrap();
    assert_ne!(backup, path);
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(&backup), 0o600);
}

#[test]
fn a_taken_first_temp_name_is_skipped_and_left_alone() {
    let (_, dir) = scratch("candidates");
    let path = dir.join("logging.toml");
    std::fs::write(&path, "old\n").unwrap();
    let first = dir.join(format!("logging.toml.tmp-{}-7", std::process::id()));
    std::fs::write(&first, [0u8, 1, 2, 255]).unwrap();
    let clock = ManualClock::new(Timestamp(1_795_459_151_000));
    write_with_counter(&change(path.clone(), "old\n", "new\n"), &clock, 7).unwrap();
    assert_eq!(std::fs::read(&first).unwrap(), vec![0u8, 1, 2, 255]);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "new\n");
    assert!(!dir
        .join(format!("logging.toml.tmp-{}-8", std::process::id()))
        .exists());
}

#[test]
fn backup_failure_names_the_partial_file_that_stayed() {
    let partial = PathBuf::from("x.toml.bak-1");
    let kept = backup_failure(
        &PathBuf::from("x.toml"),
        "disk full",
        &partial,
        Some("access denied"),
    );
    assert!(kept.contains("cannot back up x.toml: disk full"), "{kept}");
    assert!(
        kept.contains("partial backup x.toml.bak-1 could not be removed: access denied"),
        "{kept}"
    );
    let clean = backup_failure(&PathBuf::from("x.toml"), "disk full", &partial, None);
    assert!(!clean.contains("partial"), "{clean}");
}

#[test]
fn accepted_risks_is_set_as_a_top_level_array_and_an_unknown_risk_is_refused() {
    let (layout, _dir) = scratch("risks");
    let c = plan(&layout, &Target::Broker, |d| {
        d.set("accepted_risks", "[\"same-os-user\"]", false)
    })
    .unwrap();
    assert!(c.after.contains("accepted_risks"), "{}", c.after);
    assert!(c.after.contains("same-os-user"), "{}", c.after);
    assert!(plan(&layout, &Target::Broker, |d| {
        d.set("accepted_risks", "[\"anything\"]", false)
    })
    .is_err());
}

const RUNNER: &str =
    "# ci\nname = 'ci'\n\n[env]\npath = \"/bin\" # tools\n\n[limits]\nmax_job_timeout_s = 3600\n";

fn planned(name: &str, text: &str, edit: &[(&str, &str)]) -> Change {
    let (layout, dir) = scratch(name);
    std::fs::write(dir.join("runner.toml"), text).unwrap();
    plan(&layout, &Target::Runner("ci".into()), |d| {
        edit.iter()
            .try_for_each(|(key, value)| d.set(key, value, false))
    })
    .unwrap()
}

#[test]
fn a_crlf_file_with_nothing_to_change_stays_byte_for_byte() {
    let text = RUNNER.replace('\n', "\r\n");
    let c = planned("crlfnoop", &text, &[]);
    assert_eq!(c.after, text);
    let c = planned("crlfsame", &text, &[("limits.max_job_timeout_s", "3600")]);
    assert_eq!(c.after, text);
}

#[test]
fn an_edit_of_a_crlf_file_leaves_no_bare_lf() {
    let text = RUNNER.replace('\n', "\r\n");
    let c = planned(
        "crlfedit",
        &text,
        &[
            ("limits.max_job_timeout_s", "60"),
            ("allow_elevated", "true"),
        ],
    );
    assert!(
        c.after.contains("max_job_timeout_s = 60\r\n"),
        "{:?}",
        c.after
    );
    assert!(
        c.after.contains("allow_elevated = true\r\n"),
        "{:?}",
        c.after
    );
    assert!(c.after.contains("# tools\r\n"), "{:?}", c.after);
    assert_eq!(
        c.after.matches('\n').count(),
        c.after.matches("\r\n").count(),
        "{:?}",
        c.after
    );
    assert!(!c.after.contains("\r\r"), "{:?}", c.after);
}

#[test]
fn an_edit_of_a_lf_file_stays_lf() {
    let c = planned("lfedit", RUNNER, &[("limits.max_job_timeout_s", "60")]);
    assert_eq!(c.after, RUNNER.replace("3600", "60"));
}

#[test]
fn a_file_without_a_final_newline_stays_with_nothing_to_change() {
    let text = RUNNER.trim_end();
    let c = planned("nonewline", text, &[]);
    assert_eq!(c.after, text);
    assert_eq!(c.before, text);
}

#[test]
fn a_bom_stays_with_and_without_a_change() {
    let text = format!("\u{feff}{RUNNER}");
    let c = planned("bomnoop", &text, &[]);
    assert_eq!(c.after, text);
    let c = planned("bomedit", &text, &[("limits.max_job_timeout_s", "60")]);
    assert_eq!(c.after, text.replace("3600", "60"));
}

#[test]
fn a_value_set_to_itself_keeps_its_spelling() {
    let c = planned("samestring", RUNNER, &[("name", "ci")]);
    assert_eq!(c.after, RUNNER);
}

#[test]
fn a_changed_value_keeps_the_comment_above_its_key() {
    let text = RUNNER.replace("max_job", "# seconds\nmax_job");
    let c = planned("keycomment", &text, &[("limits.max_job_timeout_s", "60")]);
    assert_eq!(c.after, text.replace("3600", "60"));
}

#[test]
fn adding_a_listed_record_to_a_crlf_policy_is_a_noop() {
    let (layout, dir) = scratch("crlfrecord");
    let text = "# policy\r\n[[local_user]]\r\nname = \"bob\"\r\n";
    std::fs::write(dir.join("policy.toml"), text).unwrap();
    let c = plan(&layout, &Target::Broker, |d| {
        add_local_user(d, "bob", None).map(|_| ())
    })
    .unwrap();
    assert_eq!(c.after, text);
    assert!(c.is_noop());
}

#[cfg(unix)]
#[test]
fn a_new_own_copy_takes_the_permissions_of_the_template() {
    use std::os::unix::fs::PermissionsExt;
    let (_, dir) = scratch("copymode");
    let template = dir.join("runner.toml");
    std::fs::write(&template, "old\n").unwrap();
    std::fs::set_permissions(&template, std::fs::Permissions::from_mode(0o600)).unwrap();
    let own = dir.join("runner").join("a").join("runner.toml");
    let mut c = change(own.clone(), "old\n", "new\n");
    c.copied_from = Some(template.clone());
    let clock = ManualClock::new(Timestamp(1_795_459_151_000));
    assert_eq!(write(&c, &clock).unwrap(), own, "nothing to back up");
    let mode = std::fs::metadata(&own).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(std::fs::read_to_string(&own).unwrap(), "new\n");
    assert_eq!(std::fs::read_to_string(&template).unwrap(), "old\n");
}
