use std::{collections::HashMap, future::Future, net::IpAddr};

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::Html,
    Form, Json,
};
use serde::Deserialize;
use serde_json::json;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use lv_api_types::auth::{
    AuthResponse, ChangePasswordRequest, CreateTokenRequest, CreateTokenResponse, LoginRequest,
    RegisterRequest, ResetPasswordRequest,
};
use lv_auth::{error::AuthError, jwt, provider::NewUser, token as api_token};

use lv_core::models::User;

use crate::{
    error::{ApiError, Result},
    extractors::{AdminUser, AuthenticatedUser, SignedInUser},
    login_limit::ClientAddress,
    state::AppState,
};

// ── Register ──────────────────────────────────────────────────────────────────

pub async fn register(
    State(state): State<AppState>,
    admin: Option<AdminUser>,
    Json(req): Json<RegisterRequest>,
) -> Result<Json<AuthResponse>> {
    if !state.config.admin.open_user_creation && admin.is_none() {
        return Err(ApiError::Forbidden);
    }

    let user_id = state
        .auth
        .register(
            NewUser {
                username: req.username.clone(),
                email: req.email,
            },
            json!({ "password": req.password }),
        )
        .await
        .map_err(ApiError::from)?;

    let token = issue_jwt(&state, user_id, &req.username, 0)?;
    Ok(Json(AuthResponse {
        token,
        user_id,
        must_change_password: false,
    }))
}

// ── Change Password ───────────────────────────────────────────────────────────

/// Signs the user out everywhere, and returns a new token so that the device
/// making the change can stay signed in.
pub async fn change_password(
    State(state): State<AppState>,
    ClientAddress(address): ClientAddress,
    SignedInUser { user, .. }: SignedInUser,
    Json(req): Json<ChangePasswordRequest>,
) -> Result<Json<AuthResponse>> {
    let change = state
        .auth
        .change_password(user.id, &req.current_password, &req.new_password);
    let user = limited(&state, address, &user.username, change).await?;

    login_response(&state, &user)
}

/// Signs the user out everywhere and deletes their API tokens.
pub async fn reset_password(
    State(state): State<AppState>,
    _admin: AdminUser,
    Json(req): Json<ResetPasswordRequest>,
) -> Result<StatusCode> {
    let target = state
        .storage
        .get_user_by_username(&req.username)
        .await?
        .ok_or(ApiError::NotFound)?;

    state
        .auth
        .reset_password(target.id, &req.new_password)
        .await
        .map_err(ApiError::from)?;

    Ok(StatusCode::NO_CONTENT)
}

// ── Login ─────────────────────────────────────────────────────────────────────

pub async fn login(
    State(state): State<AppState>,
    ClientAddress(address): ClientAddress,
    Json(req): Json<LoginRequest>,
) -> Result<Json<AuthResponse>> {
    let user = authenticate(&state, address, &req.login, &req.password).await?;

    login_response(&state, &user)
}

// ── API tokens ────────────────────────────────────────────────────────────────

const MAX_TOKEN_DAYS: u32 = 3650;

pub async fn create_token(
    State(state): State<AppState>,
    user: AuthenticatedUser,
    Json(req): Json<CreateTokenRequest>,
) -> Result<Json<CreateTokenResponse>> {
    // Otherwise a leaked token could make itself a replacement before it's
    // revoked or expires.
    if user.via_api_key {
        return Err(ApiError::Forbidden);
    }
    let expires_at = match req.expires_in_days {
        None => None,
        Some(days @ 1..=MAX_TOKEN_DAYS) => {
            Some(OffsetDateTime::now_utc() + Duration::days(days.into()))
        }
        Some(_) => {
            return Err(ApiError::BadRequest(format!(
                "expires_in_days must be between 1 and {MAX_TOKEN_DAYS}"
            )))
        }
    };

    let (raw, hash) = api_token::generate_api_token();

    state
        .storage
        .insert_api_token(Uuid::new_v4(), user.user_id, &req.name, &hash, expires_at)
        .await?;

    Ok(Json(CreateTokenResponse {
        token: raw,
        name: req.name,
        expires_at,
    }))
}

/// Deletes one of the caller's own API tokens, and signs out anything that
/// signed in with it. lore-server may keep accepting repo tokens it already has
/// until they expire, after `jwt_repo_ttl_secs`.
pub async fn revoke_token(
    State(state): State<AppState>,
    user: AuthenticatedUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode> {
    state.storage.delete_api_token(user.user_id, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ── Browser-based login (Lore CLI device flow) ────────────────────────────────

/// `GET /login?session=<code>` — serve the HTML login form.
pub async fn browser_login_form(Query(params): Query<HashMap<String, String>>) -> Html<String> {
    let session = params.get("session").cloned().unwrap_or_default();
    Html(login_form_html(&session, None))
}

#[derive(Deserialize)]
pub struct BrowserLoginForm {
    pub login: String,
    pub password: String,
    pub session: String,
    /// Set when the user was asked to change their password.
    pub new_password: Option<String>,
    pub confirm_password: Option<String>,
}

/// `POST /login` — authenticate and complete the session so the CLI can poll it.
/// Users who must change their password are asked to do that first.
pub async fn browser_login_submit(
    State(state): State<AppState>,
    ClientAddress(address): ClientAddress,
    Form(form): Form<BrowserLoginForm>,
) -> Html<String> {
    let mut user = match authenticate(&state, address, &form.login, &form.password).await {
        Ok(user) => user,
        Err(e) => {
            let message = match e {
                ApiError::Unauthorized => "Invalid credentials.".to_string(),
                ApiError::TooManyAttempts(_) => format!("{e}."),
                _ => "Internal error.".to_string(),
            };
            return Html(login_form_html(&form.session, Some(&message)));
        }
    };

    if user.must_change_password {
        let ask_again = |error| Html(change_password_form_html(&form.session, &form.login, error));
        let Some(new_password) = &form.new_password else {
            return ask_again(None);
        };
        if form.confirm_password.as_ref() != Some(new_password) {
            return ask_again(Some("The new passwords don't match."));
        }
        user = match state
            .auth
            .change_password(user.id, &form.password, new_password)
            .await
        {
            Ok(user) => user,
            Err(AuthError::Validation(message)) => return ask_again(Some(&message)),
            Err(_) => return ask_again(Some("Internal error.")),
        };
    }

    let token = match issue_jwt(&state, user.id, &user.username, user.session_version) {
        Ok(t) => t,
        Err(_) => return Html(login_form_html(&form.session, Some("Internal error."))),
    };

    // Keep the completed session alive long enough for the CLI to poll it.
    let expires_at = OffsetDateTime::now_utc() + Duration::seconds(120);
    let _ = state
        .storage
        .complete_auth_session(&form.session, &token, user.id, &user.username, expires_at)
        .await;

    Html(login_success_html())
}

// ── Helpers ───────────────────────────────────────────────────────────────────

async fn authenticate(
    state: &AppState,
    address: IpAddr,
    login: &str,
    password: &str,
) -> Result<User> {
    let check = state
        .auth
        .authenticate(json!({ "login": login, "password": password }));
    limited(state, address, login, check).await
}

/// Runs `check`, which tests a password for `account`, unless there have been
/// too many wrong ones.
async fn limited<T>(
    state: &AppState,
    address: IpAddr,
    account: &str,
    check: impl Future<Output = lv_auth::error::Result<T>>,
) -> Result<T> {
    let attempt = state
        .login_limiter
        .start(address, account)
        .map_err(|wait| {
            tracing::warn!(%address, "too many wrong passwords");
            ApiError::TooManyAttempts(wait)
        })?;
    let result = check.await;
    match &result {
        Ok(_) => attempt.succeeded(),
        Err(AuthError::InvalidCredentials) => {}
        Err(_) => attempt.cancel(),
    }
    result.map_err(ApiError::from)
}

fn login_response(state: &AppState, user: &User) -> Result<Json<AuthResponse>> {
    Ok(Json(AuthResponse {
        token: issue_jwt(state, user.id, &user.username, user.session_version)?,
        user_id: user.id,
        must_change_password: user.must_change_password,
    }))
}

fn issue_jwt(
    state: &AppState,
    user_id: Uuid,
    username: &str,
    session_version: i64,
) -> Result<String> {
    jwt::encode(&state.jwt, user_id, username, session_version)
        .map_err(|e| ApiError::Internal(anyhow::anyhow!(e.to_string())))
}

fn login_form_html(session: &str, error: Option<&str>) -> String {
    form_html(
        "Sign in to authorise the Lore CLI.",
        "Sign in",
        &[("session", session)],
        r#"<label>Username or email
      <input type="text" name="login" autocomplete="username" autofocus>
    </label>
    <label>Password
      <input type="password" name="password" autocomplete="current-password">
    </label>"#,
        error,
    )
}

fn change_password_form_html(session: &str, login: &str, error: Option<&str>) -> String {
    form_html(
        "Your password must be changed before you can continue.",
        "Change password and sign in",
        &[("session", session), ("login", login)],
        r#"<label>Current password
      <input type="password" name="password" autocomplete="current-password" autofocus>
    </label>
    <label>New password
      <input type="password" name="new_password" autocomplete="new-password">
    </label>
    <label>Confirm new password
      <input type="password" name="confirm_password" autocomplete="new-password">
    </label>"#,
        error,
    )
}

/// `hidden` values and `error` are escaped here. The rest must be trusted HTML.
fn form_html(
    intro: &str,
    button: &str,
    hidden: &[(&str, &str)],
    fields: &str,
    error: Option<&str>,
) -> String {
    let error_html = error.map_or(String::new(), |message| {
        format!(r#"<p style="color:red">{}</p>"#, escape_html(message))
    });
    let hidden_html: String = hidden
        .iter()
        .map(|(name, value)| {
            let value = escape_html(value);
            format!(r#"<input type="hidden" name="{name}" value="{value}">"#)
        })
        .collect();
    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>LoreVault — Sign in</title>
  <style>
    body {{ font-family: sans-serif; max-width: 400px; margin: 80px auto; padding: 0 1rem; }}
    input {{ display: block; width: 100%; margin: .4rem 0 1rem; padding: .5rem; box-sizing: border-box; }}
    button {{ padding: .5rem 1.5rem; }}
  </style>
</head>
<body>
  <h2>LoreVault</h2>
  <p>{intro}</p>
  {error_html}
  <form method="POST" action="/login">
    {hidden_html}
    {fields}
    <button type="submit">{button}</button>
  </form>
</body>
</html>"#
    )
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn login_success_html() -> String {
    r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>LoreVault — Authorised</title>
  <style>body { font-family: sans-serif; max-width: 400px; margin: 80px auto; padding: 0 1rem; }</style>
</head>
<body>
  <h2>Authorisation successful</h2>
  <p>You can close this window and return to the terminal.</p>
</body>
</html>"#
    .to_string()
}
