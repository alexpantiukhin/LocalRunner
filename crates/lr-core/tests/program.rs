mod common;

use common::{caps, req, set};
use lr_core::{
    choose, parse_profiles, satisfies, Capabilities, Constraint, MismatchReason, ProgramReq,
    Requirements, VariantWhen, Version, Zone,
};
use std::collections::BTreeMap;

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn r(text: &str) -> ProgramReq {
    ProgramReq::parse(text).unwrap()
}

fn pick(wanted: &[&str], have: &[&str]) -> Option<usize> {
    let reqs: Vec<ProgramReq> = wanted.iter().map(|w| r(w)).collect();
    let versions: Vec<Version> = have.iter().map(|h| v(h)).collect();
    choose(&reqs, &versions)
}

#[test]
fn requirements_parse_into_name_and_constraint() {
    for (text, name, constraint) in [
        ("git", "git", Constraint::Any),
        (
            "test-budget@0.6",
            "test-budget",
            Constraint::Prefix(v("0.6")),
        ),
        (
            "test-budget>=0.6.1",
            "test-budget",
            Constraint::AtLeast(v("0.6.1")),
        ),
        ("a@1.2.3.4", "a", Constraint::Prefix(v("1.2.3.4"))),
    ] {
        let parsed = r(text);
        assert_eq!(
            (parsed.name.as_str(), parsed.constraint),
            (name, constraint),
            "{text}"
        );
    }
}

#[test]
fn invalid_requirements_are_refused() {
    for text in [
        "",
        "@1",
        ">=1",
        "a@",
        "a>=",
        "a@1.",
        "a@.1",
        "a@1.2.3.4.5",
        "a@1.x",
        "a@+1",
        "a>1",
        "a=1",
        "a<=1",
        "a@1@2",
        "a >=1",
        "a@ 1",
        "a@99999999999999999999",
    ] {
        assert!(ProgramReq::parse(text).is_err(), "{text:?}");
    }
}

#[test]
fn versions_compare_by_numbers_with_missing_parts_zero() {
    assert_eq!(v("0.6"), v("0.6.0.0"));
    assert!(v("0.10") > v("0.9.9"));
    assert!(v("2") > v("1.99"));
    for text in ["", "a", "1..2", "-1", "1.2.3.4.5"] {
        assert_eq!(Version::parse(text), None, "{text:?}");
    }
}

#[test]
fn a_prefix_matches_whole_parts_only() {
    assert_eq!(pick(&["a@0.6"], &["0.6.2"]), Some(0));
    assert_eq!(pick(&["a@0.6"], &["0.6"]), Some(0));
    assert_eq!(pick(&["a@0.6.0"], &["0.6"]), Some(0));
    assert_eq!(pick(&["a@0.6"], &["0.60.0"]), None);
    assert_eq!(pick(&["a@0.6.1"], &["0.6.2"]), None);
}

#[test]
fn at_least_takes_the_newest_version() {
    assert_eq!(pick(&["a>=0.6"], &["0.5.0", "0.7.0", "0.6.0"]), Some(1));
    assert_eq!(pick(&["a>=0.8"], &["0.5.0", "0.7.0"]), None);
    assert_eq!(pick(&["a@0.6"], &["0.6.1", "0.6.9", "0.7.0"]), Some(1));
}

#[test]
fn no_constraint_takes_the_first_entry_even_without_versions() {
    assert_eq!(pick(&["a"], &["0.5.0", "0.6.0"]), Some(0));
    assert_eq!(pick(&["a"], &[]), Some(0));
    assert_eq!(pick(&["a@1"], &[]), None);
    assert_eq!(pick(&["a>=1"], &[]), None);
}

#[test]
fn two_requirements_on_one_program_need_one_version() {
    assert_eq!(pick(&["a@0.5", "a>=0.6"], &["0.5.0", "0.6.0"]), None);
    assert_eq!(pick(&["a", "a>=0.6"], &["0.5.0", "0.6.0"]), Some(1));
    assert_eq!(pick(&["a>=0.5", "a@0.5"], &["0.5.1", "0.6.0"]), Some(0));
}

fn runner_with(versions: &[&str]) -> Capabilities {
    let mut c = caps();
    c.zone = Zone::Local;
    c.programs = set(&["tool", "git"]);
    if !versions.is_empty() {
        c.program_versions = BTreeMap::from([(
            "tool".into(),
            versions.iter().map(|s| s.to_string()).collect(),
        )]);
    }
    c
}

fn needing(programs: &[&str]) -> Requirements {
    let list: Vec<String> = programs.iter().map(|p| format!("\"{p}\"")).collect();
    let text = format!(
        "[profile.p]\nzones = [\"local\"]\ncommand = \"x\"\ntimeout_s = 9\nprograms = [{}]\n",
        list.join(", ")
    );
    let profile = parse_profiles(&text).unwrap().remove(0);
    Requirements::from_profile(&profile, Some("linux")).unwrap()
}

fn refusal(runner: &Capabilities, programs: &[&str]) -> String {
    satisfies(runner, &needing(programs), "box")
        .unwrap_err()
        .to_string()
}

#[test]
fn a_runner_is_matched_by_the_versions_it_declares() {
    let runner = runner_with(&["0.5.0", "0.6.0"]);
    for wanted in [vec!["tool"], vec!["tool@0.6"], vec!["tool>=0.5.1", "git"]] {
        assert!(
            satisfies(&runner, &needing(&wanted), "box").is_ok(),
            "{wanted:?}"
        );
    }
}

#[test]
fn the_mismatch_names_the_requirement_and_the_versions_of_the_runner() {
    assert_eq!(
        refusal(&runner_with(&["0.5.0"]), &["tool@0.6"]),
        "needs tool@0.6, runner has 0.5.0"
    );
    assert_eq!(
        refusal(
            &runner_with(&["0.5.0", "0.6.0"]),
            &["tool@0.5", "tool>=0.6"]
        ),
        "needs tool@0.5, tool>=0.6, runner has 0.5.0, 0.6.0"
    );
    assert_eq!(
        refusal(&runner_with(&[]), &["tool>=1"]),
        "needs tool>=1, runner has no version"
    );
    assert_eq!(refusal(&runner_with(&[]), &["adb"]), "adb not found");
    assert_eq!(refusal(&runner_with(&[]), &["adb@1"]), "adb@1 not found");
}

#[test]
fn requirements_on_one_program_are_one_reason() {
    let runner = runner_with(&["0.5.0"]);
    let reasons = satisfies(&runner, &needing(&["tool@0.6", "tool>=0.7"]), "box")
        .unwrap_err()
        .reasons;
    assert_eq!(
        reasons,
        [MismatchReason::Program {
            name: "tool@0.6, tool>=0.7".into(),
            versions: Some(vec!["0.5.0".into()]),
        }]
    );
}

#[test]
fn a_variant_filter_matches_by_version() {
    let runner = runner_with(&["0.5.0"]);
    let fits = |wanted: &[&str]| {
        let when = VariantWhen {
            programs: wanted.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        let args = (
            &runner.platforms,
            &runner.tags,
            &runner.programs,
            &runner.program_versions,
        );
        let fits = when.fits(Zone::Remote, args.0, args.1, args.2, args.3);
        assert_eq!(
            when.matches(Zone::Remote, args.0, args.1, args.2, args.3, "r"),
            fits
        );
        fits
    };
    assert!(fits(&["tool@0.5"]));
    assert!(fits(&["tool@0.6", "git"]));
    assert!(fits(&["tool>=0.4"]));
    assert!(!fits(&["tool@0.6"]));
    assert!(!fits(&["git@1"]));
}

#[test]
fn a_variant_gate_refuses_a_runner_without_the_version() {
    let mut order = req(1, 1, 1);
    order.variant_gate.insert(
        Zone::Local,
        vec![VariantWhen {
            programs: vec!["tool@0.6".into()],
            ..Default::default()
        }],
    );
    assert!(satisfies(&runner_with(&["0.6.0"]), &order, "box").is_ok());
    assert!(satisfies(&runner_with(&["0.5.0"]), &order, "box").is_err());
}

#[test]
fn an_invalid_requirement_is_a_profile_error_naming_the_value() {
    let base = "[profile.p]\nzones = [\"local\"]\ncommand = \"x\"\ntimeout_s = 9\n";
    for (extra, field) in [
        ("programs = [\"tool@x\"]\n", "programs"),
        ("programs = [{ name = \"tool@x\" }]\n", "programs"),
        (
            "[profile.p.variant.a]\nwhen = { programs = [\"tool@x\"] }\ncommand = \"y\"\n",
            "variant.a.when.programs",
        ),
    ] {
        let err = parse_profiles(&format!("{base}{extra}"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("tool@x") && err.contains(field), "{err}");
    }
}

#[test]
fn profile_requirements_keep_each_constraint_on_one_program() {
    let r = needing(&["tool@0.5", "tool>=0.5", "tool@0.5"]);
    let names: Vec<&str> = r.programs.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["tool@0.5", "tool>=0.5"]);
}
