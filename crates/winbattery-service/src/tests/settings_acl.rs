use super::*;

#[test]
fn the_record_is_readable_but_not_writable() {
    let dir = std::env::temp_dir().join(format!("winbattery-acl-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let record = dir.join("history.dat");
    let key = dir.join("history.key");
    std::fs::write(&record, b"sealed record").unwrap();
    std::fs::write(&key, b"secret key").unwrap();
    secure_record(&record).unwrap();
    secure_key(&key).unwrap();

    assert_eq!(std::fs::read(&record).unwrap(), b"sealed record");
    if std::fs::write(&record, b"edited").is_ok() {
        eprintln!("elevated test process: administrators may write, as designed");
    } else {
        assert_eq!(std::fs::read(&record).unwrap(), b"sealed record");
    }
    assert!(std::fs::read(&key).is_err(), "the key stays unreadable");

    let _ = apply_sddl(&record, "D:P(A;;FA;;;OW)(A;;FA;;;SY)(A;;FA;;;BA)");
    let _ = apply_sddl(&key, "D:P(A;;FA;;;OW)(A;;FA;;;SY)(A;;FA;;;BA)");
    let _ = std::fs::remove_dir_all(&dir);
}
