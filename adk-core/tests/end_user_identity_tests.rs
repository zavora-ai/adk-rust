//! `EndUser` hashing and the `EndUserIdentity` opt-in (spec 3.8 §7.2).
//!
//! Kept out of `src/` because code scanning skips `tests/` and reports each fixture salt in a
//! unit test as a hard-coded cryptographic value.

use adk_core::{Content, EffortLevel, EndUser, EndUserIdentity, LlmRequest, RequestOptions};

fn hello() -> LlmRequest {
    LlmRequest::new("m", vec![Content::new("user").with_text("Hi")])
}

#[test]
fn a_hashed_end_user_is_salted_sha256_and_never_the_raw_id() {
    let user = EndUser::hashed(b"app-salt", "user-42");
    assert_eq!(user.id, "e68abb0c59e5a6479cfa50da7793a72ebad84126958c9b9baff0f24e2364d4eb");
    assert!(!user.id.contains("user-42"));
    assert_ne!(user, EndUser::hashed(b"other-salt", "user-42"));
    assert_ne!(user, EndUser::hashed(b"app-salt", "user-43"));
    assert_ne!(EndUser::hashed(b"ab", "c"), EndUser::hashed(b"a", "bc"));
    assert_eq!(EndUser::opaque("4f1c").id, "4f1c");
}

#[test]
fn a_hashed_session_user_identity_fills_the_salted_hash_of_the_user() {
    let mut request = hello();
    RequestOptions::new().with_effort(EffortLevel::High).apply_to_request(&mut request);
    EndUserIdentity::hashed_session_user(b"salt").fill(&mut request, "ana").unwrap();
    assert_eq!(
        RequestOptions::from_request(&request).unwrap(),
        RequestOptions::new()
            .with_effort(EffortLevel::High)
            .with_end_user(EndUser::hashed(b"salt", "ana"))
    );
}

#[test]
fn an_end_user_identity_keeps_the_end_user_a_request_names() {
    let mut request = hello();
    RequestOptions::new()
        .with_end_user(EndUser::opaque("app-chosen"))
        .apply_to_request(&mut request);
    EndUserIdentity::hashed_session_user(b"salt").fill(&mut request, "ana").unwrap();
    assert_eq!(
        RequestOptions::from_request(&request).unwrap().end_user,
        Some(EndUser::opaque("app-chosen"))
    );
}

#[test]
fn the_default_end_user_identity_fills_nothing() {
    let mut request = hello();
    EndUserIdentity::default().fill(&mut request, "ana").unwrap();
    assert!(request.config.is_none());
}

#[test]
fn an_end_user_identity_never_prints_its_salt() {
    let identity = EndUserIdentity::hashed_session_user(b"s3cret-salt");
    assert_eq!(format!("{identity:?}"), r#"HashedSessionUser { salt: "[REDACTED]" }"#);
}
