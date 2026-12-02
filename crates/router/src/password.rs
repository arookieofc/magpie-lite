//! Password hashing, shared by the configuration layer and the gateway.
//!
//! It lives here rather than in `magpie-gateway` because a hand-edited TOML
//! may carry a plaintext `password`; `Config::load_merged` hashes it on load,
//! which the gateway crate cannot do for the configuration layer.

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};

/// Minimum number of characters accepted for a new password.
pub const MIN_PASSWORD_CHARS: usize = 10;
/// Upper bound that keeps login requests cheap enough to verify.
pub const MAX_PASSWORD_CHARS: usize = 256;

/// Hash a password with Argon2id and a random salt.
pub fn hash(password: &str) -> anyhow::Result<String> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
        .map_err(|error| anyhow::anyhow!("cannot hash password: {error}"))
}

/// Verify a password against a stored Argon2id PHC hash.
pub fn verify(hash: &str, password: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// Validate a password before hashing it.
pub fn validate(password: &str) -> Result<(), String> {
    let length = password.chars().count();
    if length < MIN_PASSWORD_CHARS {
        return Err(format!(
            "password must be at least {MIN_PASSWORD_CHARS} characters"
        ));
    }
    if length > MAX_PASSWORD_CHARS {
        return Err(format!(
            "password must be at most {MAX_PASSWORD_CHARS} characters"
        ));
    }
    if password.chars().any(char::is_control) {
        return Err("password cannot contain control characters".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_verify_without_keeping_the_password() {
        let hash = hash("correct horse battery staple").unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert!(!hash.contains("correct horse battery staple"));
        assert!(verify(&hash, "correct horse battery staple"));
        assert!(!verify(&hash, "wrong password"));
        assert!(!verify("not a phc hash", "correct horse battery staple"));
    }

    #[test]
    fn validates_length_and_control_characters() {
        assert!(validate("short").is_err());
        assert!(validate("1234567890").is_ok());
        assert!(validate(&"x".repeat(MAX_PASSWORD_CHARS + 1)).is_err());
        assert!(validate("long enough\u{7}").is_err());
    }
}
