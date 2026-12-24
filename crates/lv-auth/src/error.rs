use lv_storage::StorageError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("invalid credentials")]
    InvalidCredentials,

    #[error("password must be changed first")]
    PasswordChangeRequired,

    #[error("token expired")]
    TokenExpired,

    #[error("token invalid")]
    TokenInvalid,

    #[error("insufficient scope")]
    InsufficientScope,

    #[error("validation error: {0}")]
    Validation(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("operation not supported by this provider")]
    NotSupported,

    #[error("internal error: {0}")]
    Internal(String),
}

pub type Result<T> = std::result::Result<T, AuthError>;

impl From<StorageError> for AuthError {
    fn from(e: StorageError) -> Self {
        match e {
            StorageError::NotFound => AuthError::InvalidCredentials,
            StorageError::UniqueViolation { field: "username" } => {
                AuthError::Conflict("username already taken".into())
            }
            StorageError::UniqueViolation { field: "email" } => {
                AuthError::Conflict("email already registered".into())
            }
            StorageError::UniqueViolation { field } => {
                AuthError::Conflict(format!("{field} already exists"))
            }
            other => AuthError::Internal(other.to_string()),
        }
    }
}
