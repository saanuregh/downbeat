use super::*;

#[test]
fn the_return_address_stays_on_this_console() {
    assert_eq!(safe_return(Some("/runs?status=failed")), "/runs?status=failed");
    assert_eq!(safe_return(Some("/authors")), "/authors");
    assert_eq!(safe_return(Some("https://evil.example")), "/");
    assert_eq!(safe_return(Some("//evil.example")), "/");
    assert_eq!(safe_return(Some("/\t/evil.example")), "/");
    assert_eq!(safe_return(Some("/\n/evil.example")), "/");
    assert_eq!(safe_return(Some("/\\evil.example")), "/");
    assert_eq!(safe_return(Some("/runs/café")), "/", "non-ASCII bytes stay out of Location");
    assert_eq!(safe_return(Some("/runs with space")), "/");
    assert_eq!(safe_return(Some("/auth/start")), "/", "no auth redirect loop");
    assert_eq!(safe_return(Some("/auth/sign-in?return=/")), "/");
    assert_eq!(safe_return(Some("/auth")), "/");
    assert_eq!(safe_return(None), "/");
    let long = format!("/runs?input={}", "x".repeat(MAX_RETURN_PATH));
    assert_eq!(safe_return(Some(&long)), "/", "a return path longer than the cap");
}

#[test]
fn sign_in_cookie_name_validation_rejects_arbitrary_names() {
    assert!(valid_sign_in_cookie("downbeat_sign_in_abcDEF0123_-"));
    assert!(!valid_sign_in_cookie("downbeat_sign_in_"));
    assert!(!valid_sign_in_cookie("downbeat_sign_in_bad;value"));
    assert!(!valid_sign_in_cookie("downbeat_sign_in_bad space"));
    assert!(!valid_sign_in_cookie(&format!("downbeat_sign_in_{}", "a".repeat(MAX_STATE_LEN + 1))));
}
