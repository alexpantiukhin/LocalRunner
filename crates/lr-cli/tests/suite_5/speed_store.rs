use crate::common::TempDir;
use lr_cli::speed_store::{set, FILE};

#[test]
fn a_manual_speed_is_written_replaced_and_removed() {
    let dir = TempDir::new("speed-store");
    let path = dir.path().join(FILE);
    let read = || lr_hub::parse_speeds(&std::fs::read_to_string(&path).unwrap()).unwrap();
    set(dir.path(), "local:r1", Some(0.5)).unwrap();
    set(dir.path(), "far:r1", Some(2.0)).unwrap();
    set(dir.path(), "local:r1", Some(0.25)).unwrap();
    assert_eq!(
        read().into_iter().collect::<Vec<_>>(),
        [("far:r1".to_string(), 2000), ("local:r1".to_string(), 250)]
    );
    set(dir.path(), "far:r1", None).unwrap();
    assert_eq!(
        read().into_iter().collect::<Vec<_>>(),
        [("local:r1".to_string(), 250)]
    );
    assert!(set(dir.path(), "local:r1", Some(1000.0)).is_err());
}
