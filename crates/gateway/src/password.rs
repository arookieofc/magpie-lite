//! Password hashing for account logins.
//!
//! The implementation lives in `magpie-router` so the configuration layer can
//! hash a plaintext TOML `password` while loading; this module keeps the
//! gateway's public path unchanged.

pub use magpie_router::password::{MAX_PASSWORD_CHARS, MIN_PASSWORD_CHARS, hash, validate, verify};
