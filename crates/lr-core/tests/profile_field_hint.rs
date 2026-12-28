#[test]
fn an_unknown_field_says_it_may_come_from_a_newer_release() {
    let f = lr_core::parse_profile_file(
        "[profile.a]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"x\"\ntimeout_s = 1\nfuture_key = 1\n",
    )
    .unwrap();
    let e = f.broken[0].error.to_string();
    assert!(
        e.contains("future_key")
            && e.contains("newer than this one")
            && e.contains("upgrade localrunner"),
        "{e}"
    );
}

#[test]
fn the_table_names_the_release_of_a_known_field() {
    assert_eq!(lr_core::field_since("variant"), Some("0.12.0"));
    assert_eq!(lr_core::field_since("retry_on_disk"), Some("0.34.0"));
    assert_eq!(lr_core::field_since("exclusive_dir"), Some("0.39.0"));
    assert_eq!(lr_core::field_since("nothing"), None);
}
