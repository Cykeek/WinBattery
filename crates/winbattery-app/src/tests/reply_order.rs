use super::*;

#[test]
fn poll_started_before_action_cannot_overwrite_its_result() {
    let mut replies = ReplyOrder::default();
    let poll = replies.begin();
    let action = replies.begin();
    assert!(replies.finish_action(action, Some("Write rejected".into())));
    assert!(!replies.accepts(poll));
    assert_eq!(replies.action_error.as_deref(), Some("Write rejected"));
}

#[test]
fn newer_request_rejects_older_action_success_and_error() {
    let mut replies = ReplyOrder::default();
    let older = replies.begin();
    let newer = replies.begin();
    assert!(replies.finish_action(newer, Some("Outcome unknown".into())));
    assert!(!replies.finish_action(older, None));
    assert!(!replies.finish_action(older, Some("Old failure".into())));
    assert_eq!(replies.action_error.as_deref(), Some("Outcome unknown"));
}

#[test]
fn polls_preserve_action_error_until_successful_action() {
    let mut replies = ReplyOrder::default();
    let action = replies.begin();
    replies.finish_action(action, Some("Write rejected".into()));
    let poll = replies.begin();
    assert!(replies.accepts(poll));
    assert_eq!(replies.action_error.as_deref(), Some("Write rejected"));
    let action = replies.begin();
    assert!(replies.finish_action(action, None));
    assert_eq!(replies.action_error, None);
}
