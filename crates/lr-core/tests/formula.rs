use lr_core::Formula;

fn value(text: &str, speed_milli: u32) -> u64 {
    Formula::parse(text).unwrap().eval(speed_milli).unwrap()
}

#[test]
fn multiplication_and_division_come_before_addition_and_subtraction() {
    assert_eq!(value("200 + 400 / speed", 500), 1000);
    assert_eq!(value("200 + 400 / speed", 1000), 600);
    assert_eq!(value("10 - 2 * 3", 1000), 4);
    assert_eq!(value("(10 - 2) * 3", 1000), 24);
    assert_eq!(value("-2 * -3", 1000), 6);
    assert_eq!(value("12 / 3 / 2", 1000), 2);
    assert_eq!(value(" 1.5*speed ", 2000), 3);
}

#[test]
fn a_result_is_rounded_up_and_is_at_least_one() {
    assert_eq!(value("10 / 3", 1000), 4);
    assert_eq!(value("speed * 2", 2000), 4);
    assert_eq!(value("speed - 5", 1000), 1);
    assert_eq!(value("speed / 10", 1000), 1);
    assert_eq!(value("100 / speed", 3000), 34);
}

#[test]
fn a_value_that_is_not_finite_at_another_speed_has_no_value() {
    let formula = Formula::parse("10 / (speed - 2)").unwrap();
    assert_eq!(formula.eval(2000), None);
}

#[test]
fn a_text_that_is_not_a_formula_is_refused_with_the_reason() {
    for (text, part) in [
        ("200 + cores", "cores"),
        ("1 / 0", "finite"),
        ("1 / (speed - 1)", "finite"),
        ("", "empty"),
        ("1 +", "end"),
        ("(1 + 2", ")"),
        ("1 2", "2"),
        ("2 ^ 3", "^"),
        ("1..2", "1..2"),
    ] {
        let why = Formula::parse(text).unwrap_err().to_string();
        assert!(why.contains(part), "{text}: {why}");
    }
    let long = format!("1{}", " + 1".repeat(60));
    assert!(Formula::parse(&long)
        .unwrap_err()
        .to_string()
        .contains("200"));
}
