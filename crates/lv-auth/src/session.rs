//! Whether tokens still work, going by what's stored now.

use lv_core::models::User;
use lv_storage::Storage;
use time::OffsetDateTime;

use crate::{
    error::{AuthError, Result},
    jwt::{self, Claims, JwtConfig},
    token::hash_api_token,
};

/// The user a token belongs to, unless they've been signed out or the API token
/// it came from is gone. `jwt::decode` only checks the signature and expiry.
///
/// Callers must also refuse users with `must_change_password` set, except to
/// let them change it.
#[tracing::instrument(skip_all)]
pub async fn current_user(storage: &dyn Storage, claims: &Claims) -> Result<Option<User>> {
    let Some(user) = storage.get_user_by_id(claims.sub).await? else {
        return Ok(None);
    };
    if !claims.is_current_for(&user) {
        return Ok(None);
    }
    if let Some(key_id) = claims.api_key_id {
        let key = storage.get_api_key(user.id, key_id).await?;
        if key.is_none_or(|key| key.is_expired(OffsetDateTime::now_utc())) {
            return Ok(None);
        }
    }
    Ok(Some(user))
}

/// Signs in with an API token, returning the login token and its claims.
#[tracing::instrument(skip_all)]
pub async fn sign_in_with_api_key(
    storage: &dyn Storage,
    config: &JwtConfig,
    raw: &str,
) -> Result<(String, Claims)> {
    let now = OffsetDateTime::now_utc();
    let (user, key) = storage
        .find_api_key_by_hash(&hash_api_token(raw))
        .await?
        .filter(|(_, key)| !key.is_expired(now))
        .ok_or(AuthError::InvalidCredentials)?;
    if user.must_change_password {
        return Err(AuthError::PasswordChangeRequired);
    }
    storage.touch_api_token(user.id, key.id, now).await?;

    let token = jwt::encode_for_api_key(config, &user, &key)?;
    let claims = jwt::decode(config, &token)?;
    Ok((token, claims))
}
