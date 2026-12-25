use super::*;

#[test]
fn power_settings_uses_a_fixed_non_web_uri() {
    assert_eq!(POWER_SETTINGS_URI, "ms-settings:powersleep");
    assert!(check_web_url(POWER_SETTINGS_URI).is_err());
}
