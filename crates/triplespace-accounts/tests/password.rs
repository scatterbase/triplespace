//! What a password has to be before anything is written for it (0018 A46; 07 §2.2).

use triplespace_accounts::password::acceptable;

#[test]
fn a_password_has_at_least_eight_characters() {
    assert!(acceptable("").is_err());
    assert!(acceptable("seven77").is_err());
    assert!(acceptable("eight888").is_ok());
    // Characters, not bytes.
    assert!(acceptable("ééééééé").is_err());
    assert!(acceptable("éééééééé").is_ok());
}
