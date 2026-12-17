use super::{BiosAuthState, Request, WinBattery};

#[test]
fn rejected_authentication_skips_post_action_refresh() {
    let auth = Request::AuthenticateBios {
        password: Default::default(),
    };
    assert!(!WinBattery::refresh_after_action(
        &auth,
        BiosAuthState::Rejected
    ));
    assert!(!WinBattery::refresh_after_action(
        &auth,
        BiosAuthState::Unconfirmed
    ));
    assert!(WinBattery::refresh_after_action(
        &auth,
        BiosAuthState::Success
    ));
    assert!(WinBattery::refresh_after_action(
        &Request::GetStatus,
        BiosAuthState::Rejected
    ));
}
