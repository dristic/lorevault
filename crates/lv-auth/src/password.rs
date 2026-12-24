use std::sync::LazyLock;

use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use tokio::sync::Semaphore;

use crate::error::{AuthError, Result};

/// Hashing is slow and takes about 19 MB each time, so a flood of logins must
/// neither hold up other requests nor run all at once.
static HASHING: LazyLock<Semaphore> =
    LazyLock::new(|| Semaphore::new(std::thread::available_parallelism().map_or(1, |n| n.get())));

async fn run<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    let internal = |e: String| AuthError::Internal(e);
    let permit = HASHING
        .acquire()
        .await
        .map_err(|e| internal(e.to_string()))?;
    tokio::task::spawn_blocking(move || {
        // Held here so that it lasts as long as the work does, even if the
        // request is dropped.
        let _permit = permit;
        work()
    })
    .await
    .map_err(|e| internal(e.to_string()))?
}

pub async fn hash(password: &str) -> Result<String> {
    let password = password.to_string();
    run(move || hash_blocking(&password)).await
}

pub async fn verify(password: &str, hash: &str) -> Result<()> {
    let (password, hash) = (password.to_string(), hash.to_string());
    run(move || verify_blocking(&password, &hash)).await
}

fn hash_blocking(password: &str) -> Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| AuthError::Internal(e.to_string()))
}

fn verify_blocking(password: &str, hash: &str) -> Result<()> {
    let parsed = PasswordHash::new(hash).map_err(|e| AuthError::Internal(e.to_string()))?;
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .map_err(|_| AuthError::InvalidCredentials)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_then_verify_succeeds() {
        let hash = hash_blocking("correct-horse-battery-staple").unwrap();
        assert!(verify_blocking("correct-horse-battery-staple", &hash).is_ok());
    }

    #[test]
    fn verify_rejects_wrong_password() {
        let hash = hash_blocking("correct-horse-battery-staple").unwrap();
        assert!(matches!(
            verify_blocking("wrong-password", &hash),
            Err(AuthError::InvalidCredentials)
        ));
    }

    #[test]
    fn hashes_are_salted_differently() {
        let a = hash_blocking("same-password").unwrap();
        let b = hash_blocking("same-password").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn verify_rejects_malformed_hash() {
        assert!(verify_blocking("anything", "not-a-real-hash").is_err());
    }
}
