use super::*;

#[test]
fn bios_password_is_redacted_and_validated() {
    let password = BiosPassword::new("hunter2".into());
    assert_eq!(format!("{password:?}"), "[redacted]");
    assert!(password.valid());
    assert!(!BiosPassword::new(String::new()).valid());
    assert!(!BiosPassword::new("a\nb".into()).valid());
    assert!(!BiosPassword::new("x".repeat(1025)).valid());
}

#[test]
fn authenticate_request_serializes_password_but_never_logs_it() {
    let request = Request::AuthenticateBios {
        password: BiosPassword::new("hunter2".into()),
    };
    let json = serde_json::to_string(&request).unwrap();
    assert!(json.contains("authenticate_bios"));
    let back: Request = serde_json::from_str(&json).unwrap();
    assert!(matches!(back, Request::AuthenticateBios { .. }));
    assert!(!format!("{request:?}").contains("hunter2"));
}
