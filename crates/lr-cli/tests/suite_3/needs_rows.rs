use lr_cli::needs_rows::{mask_needs, needs_rows};
use lr_core::{Program, Requirements, VariantWhen, Zone};
use lr_obs::Redactor;
use lr_proto::{CardRow, JobNeeds};
use std::collections::{BTreeMap, BTreeSet};

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn needs() -> JobNeeds {
    JobNeeds {
        requirements: Requirements {
            platform: Some("windows".into()),
            timeout_s: 1800,
            mem_mb: 8192,
            cpu: 4,
            disk_mb: 20480,
            programs: ["cargo", "git", "android-emulator"]
                .iter()
                .map(|n| Program {
                    name: n.to_string(),
                    check: None,
                })
                .collect(),
            tags: set(&["android", "gradle"]),
            exclusive: set(&["gradle"]),
            services: vec!["postgres".into()],
            secrets: set(&["ANDROID_KEYSTORE_PASSWORD"]),
            cache: vec!["cargo-registry".into()],
            zones: Some([Zone::Local, Zone::Shared].into_iter().collect()),
            commands: set(&["test"]),
            variant_gate: BTreeMap::from([(
                Zone::Shared,
                vec![VariantWhen {
                    platforms: vec!["windows".into(), "linux".into()],
                    ..VariantWhen::default()
                }],
            )]),
            env: Default::default(),
            variant_programs: Vec::new(),
            exclusive_dir: Some("/work/repo".into()),
            hub_values: Vec::new(),
            scaling: None,
        },
        args: BTreeMap::from([("ref".to_string(), "feat/android".to_string())]),
        bound_args: Vec::new(),
        zones_default: false,
        ran_with: None,
    }
}

fn row<'a>(rows: &'a [CardRow], label: &str) -> &'a CardRow {
    rows.iter()
        .find(|r| r.label == label)
        .unwrap_or_else(|| panic!("no row {label}: {rows:?}"))
}

#[test]
fn rows_are_the_profile_keys() {
    let rows = needs_rows(&needs());
    let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "platform",
            "timeout_s",
            "mem_mb",
            "cpu",
            "disk_mb",
            "programs",
            "tags",
            "exclusive",
            "exclusive_dir",
            "services",
            "cache",
            "commands",
            "zones",
            "variants",
            "args",
            "secrets"
        ]
    );
    assert_eq!(row(&rows, "mem_mb").value, "8192");
    assert_eq!(row(&rows, "disk_mb").value, "20480");
    assert_eq!(row(&rows, "programs").value, "cargo, git, android-emulator");
    assert_eq!(row(&rows, "exclusive_dir").value, "/work/repo");
    assert_eq!(row(&rows, "zones").value, "local, shared");
    assert_eq!(
        row(&rows, "variants").value,
        "zone shared: platform windows or linux"
    );
    assert_eq!(
        row(&rows, "secrets").value,
        "ANDROID_KEYSTORE_PASSWORD (names only)"
    );
}

#[test]
fn exclusive_tags_have_their_own_row_and_an_empty_row_is_skipped() {
    let mut n = needs();
    n.requirements.services.clear();
    n.requirements.exclusive.clear();
    n.requirements.variant_gate.clear();
    n.requirements.secrets.clear();
    n.args.clear();
    let rows = needs_rows(&n);
    for gone in ["services", "exclusive", "variants", "secrets", "args"] {
        assert!(rows.iter().all(|r| r.label != gone), "{gone}: {rows:?}");
    }
    assert_eq!(row(&rows, "tags").value, "android, gradle");
}

#[test]
fn args_are_shown_as_they_are() {
    let mut n = needs();
    n.args = BTreeMap::from([
        ("ref".to_string(), "feat/android".to_string()),
        (
            "token".to_string(),
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789".to_string(),
        ),
    ]);
    let rows = needs_rows(&n);
    assert_eq!(
        row(&rows, "args").value,
        "ref=feat/android, token=ghp_abcdefghijklmnopqrstuvwxyz0123456789"
    );
}

#[test]
fn arguments_with_a_sensitive_name_are_masked_before_they_are_shown() {
    let mut n = needs();
    n.args
        .insert("token".to_string(), "very secret 123".to_string());
    n.bound_args = vec![("token".to_string(), "very secret 123".to_string())];
    mask_needs(&mut n, &Redactor::new(&[]));
    assert_eq!(n.args["token"], "***");
    assert_eq!(n.args["ref"], "feat/android");
    assert_eq!(n.bound_args, [("token".to_string(), "***".to_string())]);
    let rows = needs_rows(&n);
    assert_eq!(row(&rows, "args").value, "ref=feat/android, token=***");
}

#[test]
fn a_program_requirement_is_shown_as_written() {
    let mut n = needs();
    n.requirements.programs = vec![Program {
        name: "tool>=1.2".into(),
        check: None,
    }];
    assert_eq!(row(&needs_rows(&n), "programs").value, "tool>=1.2");
}

#[test]
fn the_own_programs_of_a_variant_follow_the_programs_of_the_profile() {
    let mut n = needs();
    n.requirements.variant_programs = vec![lr_core::VariantPrograms {
        when: VariantWhen {
            platforms: vec!["macos".into()],
            ..VariantWhen::default()
        },
        programs: Some(vec![Program {
            name: "python3".into(),
            check: None,
        }]),
    }];
    let shown = |n: &JobNeeds| {
        let rows = needs_rows(n);
        let i = rows.iter().position(|r| r.label == "programs").unwrap();
        (rows[i].value.clone(), rows[i + 1].clone())
    };
    let (own, next) = shown(&n);
    assert_eq!(own, "cargo, git, android-emulator");
    assert_eq!(
        (next.label.as_str(), next.value.as_str()),
        ("", "on platform macos: python3")
    );
    n.requirements.programs.clear();
    assert_eq!(shown(&n).0, "on platform macos: python3");
}

#[test]
fn a_run_with_formulas_names_the_values_it_ran_with() {
    let mut n = needs();
    n.ran_with = Some(lr_core::RanWith {
        timeout_s: 3600,
        cpu: 2,
        speed_milli: 500,
    });
    let rows = needs_rows(&n);
    let ran = rows.iter().find(|r| r.label == "ran with").expect("a row");
    assert_eq!(ran.value, "timeout 3600 s, cpu 2, speed 0.50");
}
