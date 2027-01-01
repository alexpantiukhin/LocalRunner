use crate::common::TempDir;
use lr_cli::speed_store::{read, set, FILE};

#[test]
fn an_own_speed_is_written_replaced_and_removed_beside_the_measured_ones() {
    let dir = TempDir::new("speed-store");
    std::fs::write(
        dir.path().join(FILE),
        "[measured]\n\"far:r1\" = { speed = 0.5, bench = 1, loaded = true }\n",
    )
    .unwrap();
    let own = || {
        read(dir.path())
            .unwrap()
            .own
            .into_iter()
            .collect::<Vec<_>>()
    };
    set(dir.path(), "far:r1", Some(2.0)).unwrap();
    set(dir.path(), "far:r1", Some(0.25)).unwrap();
    assert_eq!(own(), [("far:r1".to_string(), 250)]);
    set(dir.path(), "far:r1", None).unwrap();
    assert!(own().is_empty());
    let measured = read(dir.path()).unwrap().measured;
    assert!(measured["far:r1"].loaded);
    assert_eq!(measured["far:r1"].milli, 500);
    assert!(set(dir.path(), "far:r1", Some(1000.0)).is_err());
}
