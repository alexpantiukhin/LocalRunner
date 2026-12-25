use lr_core::{parse_profiles, ArgSpec, Profile, ProfileError};

const BASE: &str = "[profile.t]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"cargo test {target}\"\ntimeout_s = 60\n";

fn one(text: &str) -> Profile {
    parse_profiles(text).unwrap().remove(0)
}

fn invalid(text: &str) -> (String, String) {
    match parse_profiles(text).unwrap_err() {
        ProfileError::Invalid { profile, field, .. } => (profile, field),
        other => panic!("expected Invalid, got {other:?}"),
    }
}

fn with_arg(body: &str) -> String {
    format!("{BASE}[profile.t.args.target]\n{body}\n")
}

#[test]
fn args_table_parses() {
    let p = one(&with_arg("one_of = [\"all\", \"a\"]\ndefault = \"all\""));
    assert_eq!(
        p.args,
        vec![ArgSpec {
            name: "target".into(),
            one_of: Some(vec!["all".into(), "a".into()]),
            pattern: None,
            default: Some("all".into()),
            many: false,
            join: " ".into(),
        }]
    );
}

fn names(p: &Profile) -> Vec<&str> {
    p.args.iter().map(|a| a.name.as_str()).collect()
}

#[test]
fn args_keep_the_order_the_profile_declares_them_in() {
    let tables = format!(
        "[defaults]\nprelude = \"set -e\"\n{BASE}[profile.t.args.zeta]\n[profile.other]\nzones = [\"local\"]\ncommand = \"x\"\n[profile.other.args.beta]\n[profile.other.args.alpha]\n[profile.t.args.alpha]\ndefault = \"a\"\n[profile.t.args.mid]\nmany = true\n"
    );
    let all = parse_profiles(&tables).unwrap();
    assert_eq!(names(&all[0]), ["beta", "alpha"]);
    assert_eq!(names(&all[1]), ["zeta", "alpha", "mid"]);
    for args in [
        "args = { zeta = {}, alpha = { default = \"a\" }, mid = {} }\n",
        "args.zeta.many = true\nargs.alpha.default = \"a\"\nargs.zeta.default = \"z\"\nargs.mid = {}\n",
        "[profile.t.args]\nzeta = {}\nalpha = {}\nmid = {}\n",
    ] {
        assert_eq!(names(&one(&format!("{BASE}{args}"))), ["zeta", "alpha", "mid"], "{args}");
    }
}

#[test]
fn many_and_join_parse() {
    let p = one(&with_arg("many = true\njoin = \",\""));
    assert!(p.args[0].many);
    assert_eq!(p.args[0].join, ",");
}

#[test]
fn profile_without_args_has_none() {
    assert!(one(BASE).args.is_empty());
}

#[test]
fn one_of_and_pattern_together_rejected() {
    let text = with_arg("one_of = [\"a\"]\npattern = \"a\"");
    assert_eq!(invalid(&text), ("t".into(), "args.target".into()));
}

#[test]
fn bad_regex_rejected() {
    let text = with_arg("pattern = \"(\"");
    assert_eq!(invalid(&text), ("t".into(), "args.target.pattern".into()));
}

#[test]
fn default_outside_one_of_rejected() {
    let text = with_arg("one_of = [\"a\"]\ndefault = \"b\"");
    assert_eq!(invalid(&text), ("t".into(), "args.target.default".into()));
}

#[test]
fn default_not_matching_pattern_rejected() {
    let text = with_arg("pattern = \"[a-z]+\"\ndefault = \"A1\"");
    assert_eq!(invalid(&text), ("t".into(), "args.target.default".into()));
}

#[test]
fn unknown_key_in_arg_rejected() {
    let (profile, _) = invalid(&with_arg("colour = \"red\""));
    assert_eq!(profile, "t");
}

#[test]
fn join_without_many_rejected() {
    let text = with_arg("join = \",\"");
    assert_eq!(invalid(&text), ("t".into(), "args.target.join".into()));
}

#[test]
fn branch_commit_and_repo_url_are_ordinary_argument_names() {
    for name in ["branch", "commit", "repo_url"] {
        let text = format!("{BASE}[profile.t.args.{name}]\ndefault = \"x\"\n");
        assert!(parse_profiles(&text).is_ok(), "{name}");
    }
}
