use lv_core::models::{AuthSessionState, RepoRole};
use lv_core::pagination::{clamp_limit, MAX_LIMIT};
use time::{Duration, OffsetDateTime};
use tonic::{Request, Response, Status};
use uuid::Uuid;

use crate::error::map_storage_err;
use crate::proto::auth_api::{target_user, ResourcePermission};
use crate::proto::auth_api::{
    urc_auth_api_server::UrcAuthApi, CheckUserPermissionRequest, CheckUserPermissionResponse,
    ExchangeApiKeyForUserTokenRequest, ExchangeApiKeyForUserTokenResponse,
    ExchangeExternalTokenForUserTokenRequest, ExchangeExternalTokenForUserTokenResponse,
    ExchangeUserTokenForMultiresourceTokenRequest, ExchangeUserTokenForMultiresourceTokenResponse,
    GetAuthSessionRequest, GetAuthSessionResponse, GetProviderUserIdRequest,
    GetProviderUserIdResponse, GetUserIdRequest, GetUserIdResponse, GetUserInfoRequest,
    GetUserInfoResponse, HealthCheckRequest, HealthCheckResponse, LookupUserPermissionsRequest,
    LookupUserPermissionsResponse, RefreshAuthSessionRequest, RefreshAuthSessionResponse,
    StartAuthSessionRequest, StartAuthSessionResponse, UserToken, VerifyUserRequest,
    VerifyUserResponse,
};
use crate::state::GatewayState;

pub struct AuthApiImpl {
    pub state: GatewayState,
}

fn make_user_token(claims: &lv_auth::jwt::Claims, token_str: String) -> UserToken {
    UserToken {
        user_token: token_str,
        expires_at: claims.exp,
        user_id: claims.sub.to_string(),
        user_name: claims.preferred_username.clone(),
    }
}

fn extract_claims(
    meta: &tonic::metadata::MetadataMap,
    config: &lv_auth::jwt::JwtConfig,
) -> Result<lv_auth::jwt::Claims, Status> {
    let token = meta
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(|| Status::unauthenticated("missing authorization header"))?;

    lv_auth::jwt::decode(config, token).map_err(|e| match e {
        lv_auth::error::AuthError::TokenExpired => Status::unauthenticated("token expired"),
        _ => Status::unauthenticated("invalid token"),
    })
}

/// The claims of the token a request was made with, as long as its user hasn't
/// been signed out since. Accepts repo tokens as well as logins, because
/// lore-server passes on whichever one its client sent.
pub(crate) async fn authenticate(
    state: &GatewayState,
    meta: &tonic::metadata::MetadataMap,
) -> Result<lv_auth::jwt::Claims, Status> {
    let claims = extract_claims(meta, &state.jwt)?;
    require_current(state, &claims).await?;
    Ok(claims)
}

async fn require_current(
    state: &GatewayState,
    claims: &lv_auth::jwt::Claims,
) -> Result<(), Status> {
    let user = lv_auth::session::current_user(&*state.storage, claims)
        .await
        .map_err(|e| Status::internal(e.to_string()))?
        .ok_or_else(|| Status::unauthenticated("signed out, log in again"))?;
    if user.must_change_password {
        // Logging in again is how to change it: the login page asks for it.
        return Err(Status::unauthenticated(
            "your password must be changed, log in again",
        ));
    }
    Ok(())
}

async fn sign_in_with_api_key(state: &GatewayState, api_key: &str) -> Result<UserToken, Status> {
    let (token, claims) =
        lv_auth::session::sign_in_with_api_key(&*state.storage, &state.jwt, api_key)
            .await
            .map_err(|e| match e {
                lv_auth::error::AuthError::InvalidCredentials => {
                    Status::unauthenticated("invalid api key")
                }
                e @ lv_auth::error::AuthError::PasswordChangeRequired => {
                    Status::unauthenticated(e.to_string())
                }
                e => Status::internal(e.to_string()),
            })?;
    Ok(make_user_token(&claims, token))
}

pub(crate) async fn resolve_repo_permission(
    state: &GatewayState,
    repo_id: Uuid,
    user_id: Uuid,
) -> Result<Vec<String>, Status> {
    let role = state
        .storage
        .get_repo_permission(repo_id, user_id)
        .await
        .map_err(map_storage_err)?;

    Ok(role.map(role_permissions).unwrap_or_default())
}

fn role_permissions(role: RepoRole) -> Vec<String> {
    match role {
        RepoRole::Admin => vec!["read".into(), "write".into(), "admin".into()],
        RepoRole::Write => vec!["read".into(), "write".into()],
        RepoRole::Read => vec!["read".into()],
    }
}

#[tonic::async_trait]
impl UrcAuthApi for AuthApiImpl {
    #[tracing::instrument(name = "AuthApi::health_check", skip_all, level = "debug")]
    async fn health_check(
        &self,
        _request: Request<HealthCheckRequest>,
    ) -> Result<Response<HealthCheckResponse>, Status> {
        Ok(Response::new(HealthCheckResponse {
            status: "ok".into(),
        }))
    }

    #[tracing::instrument(
        name = "AuthApi::exchange_api_key_for_user_token",
        skip_all,
        level = "debug"
    )]
    async fn exchange_api_key_for_user_token(
        &self,
        request: Request<ExchangeApiKeyForUserTokenRequest>,
    ) -> Result<Response<ExchangeApiKeyForUserTokenResponse>, Status> {
        let api_key = request.into_inner().api_key;
        let user_token = sign_in_with_api_key(&self.state, &api_key).await?;
        Ok(Response::new(ExchangeApiKeyForUserTokenResponse {
            user_token: Some(user_token),
        }))
    }

    #[tracing::instrument(
        name = "AuthApi::exchange_user_token_for_multiresource_token",
        skip_all,
        level = "debug"
    )]
    async fn exchange_user_token_for_multiresource_token(
        &self,
        request: Request<ExchangeUserTokenForMultiresourceTokenRequest>,
    ) -> Result<Response<ExchangeUserTokenForMultiresourceTokenResponse>, Status> {
        let base_claims = authenticate(&self.state, request.metadata()).await?;
        // Otherwise whoever holds a token for one repo could trade it for all
        // of the user's others.
        if !base_claims.is_login() {
            return Err(Status::permission_denied(
                "a repository token can't be exchanged, use a login token",
            ));
        }
        let resource_ids = request.into_inner().resource_id;

        // Resource IDs arrive as "urc-{hex}" from the Lore CLI; strip the prefix before parsing.
        //
        // lore-server takes this token's grants as final, so each one must come
        // from the caller's actual role. Repos they can't access are left out
        // rather than failing the exchange: lore-server denies those itself.
        let mut grants = Vec::new();
        for resource_id in &resource_ids {
            let hex = resource_id.strip_prefix("urc-").unwrap_or(resource_id);
            let Ok(repo_id) = Uuid::parse_str(hex) else {
                continue;
            };
            let permission = resolve_repo_permission(&self.state, repo_id, base_claims.sub).await?;
            if !permission.is_empty() {
                grants.push((repo_id, permission));
            }
        }

        let token_str = lv_auth::jwt::encode_scoped(&self.state.jwt, &base_claims, grants)
            .map_err(|e| Status::internal(e.to_string()))?;
        let scoped_claims = lv_auth::jwt::decode(&self.state.jwt, &token_str)
            .map_err(|_| Status::internal("failed to decode freshly issued token"))?;

        Ok(Response::new(
            ExchangeUserTokenForMultiresourceTokenResponse {
                token: Some(make_user_token(&scoped_claims, token_str)),
            },
        ))
    }

    #[tracing::instrument(name = "AuthApi::start_auth_session", skip_all, level = "debug")]
    async fn start_auth_session(
        &self,
        _: Request<StartAuthSessionRequest>,
    ) -> Result<Response<StartAuthSessionResponse>, Status> {
        let code_bytes: [u8; 16] = rand::random();
        let session_code = hex::encode(code_bytes);

        let expires_at = OffsetDateTime::now_utc() + Duration::seconds(600);
        self.state
            .storage
            .start_auth_session(&session_code, expires_at)
            .await
            .map_err(map_storage_err)?;

        let login_url = format!("{}/login?session={session_code}", self.state.web_url);

        Ok(Response::new(StartAuthSessionResponse {
            session_code,
            login_url,
        }))
    }

    #[tracing::instrument(name = "AuthApi::get_auth_session", skip_all, level = "debug")]
    async fn get_auth_session(
        &self,
        request: Request<GetAuthSessionRequest>,
    ) -> Result<Response<GetAuthSessionResponse>, Status> {
        let session_code = request.into_inner().session_code;
        let now = OffsetDateTime::now_utc();

        let session = self
            .state
            .storage
            .get_auth_session(&session_code, now)
            .await
            .map_err(map_storage_err)?
            .ok_or_else(|| Status::not_found("session expired or not found"))?;

        let user_token = if session.state == AuthSessionState::Complete {
            let token = session
                .token
                .ok_or_else(|| Status::internal("completed session missing token"))?;
            let username = session
                .username
                .ok_or_else(|| Status::internal("completed session missing username"))?;

            let claims = lv_auth::jwt::decode(&self.state.jwt, &token)
                .map_err(|_| Status::internal("failed to read token expiry"))?;

            // Use username as user_id so the CLI credential store is keyed by
            // the human-readable name and --identity <username> works.
            Some(UserToken {
                user_token: token,
                user_id: username.clone(),
                user_name: username,
                expires_at: claims.exp,
            })
        } else {
            None
        };

        Ok(Response::new(GetAuthSessionResponse { user_token }))
    }

    // ── Stub implementations ──────────────────────────────────────────────────

    async fn refresh_auth_session(
        &self,
        _: Request<RefreshAuthSessionRequest>,
    ) -> Result<Response<RefreshAuthSessionResponse>, Status> {
        Err(Status::unimplemented("not supported"))
    }

    async fn verify_user(
        &self,
        _: Request<VerifyUserRequest>,
    ) -> Result<Response<VerifyUserResponse>, Status> {
        Err(Status::unimplemented("not supported"))
    }

    #[tracing::instrument(
        name = "AuthApi::exchange_external_token_for_user_token",
        skip_all,
        level = "debug"
    )]
    async fn exchange_external_token_for_user_token(
        &self,
        request: Request<ExchangeExternalTokenForUserTokenRequest>,
    ) -> Result<Response<ExchangeExternalTokenForUserTokenResponse>, Status> {
        let req = request.into_inner();
        match req.token_type.as_str() {
            "api-key" => {
                let user_token = sign_in_with_api_key(&self.state, &req.external_token).await?;
                Ok(Response::new(ExchangeExternalTokenForUserTokenResponse {
                    user_token: Some(user_token),
                }))
            }
            other => Err(Status::unimplemented(format!(
                "token type '{other}' is not supported"
            ))),
        }
    }

    #[tracing::instrument(name = "AuthApi::check_user_permission", skip_all, level = "debug")]
    async fn check_user_permission(
        &self,
        request: Request<CheckUserPermissionRequest>,
    ) -> Result<Response<CheckUserPermissionResponse>, Status> {
        let claims = authenticate(&self.state, request.metadata()).await?;
        let req = request.into_inner();

        let user_id = match req.target_user.and_then(|t| t.user) {
            // Asking for permissions for a different token than the claims.
            Some(target_user::User::UserToken(token)) => {
                let target = lv_auth::jwt::decode(&self.state.jwt, &token)
                    .map_err(|_| Status::unauthenticated("invalid user token"))?;
                require_current(&self.state, &target).await?;
                target.sub
            }
            // Asking for permissions on behalf of this request's user.
            None => claims.sub,
        };

        tracing::debug!(%user_id, "target_user");

        let mut allowed_resource_permission = Vec::new();
        let mut denied_resource_permission = Vec::new();

        for resource_id in req.resource_id {
            let hex = resource_id.strip_prefix("urc-").unwrap_or(&resource_id);
            let permission = match Uuid::parse_str(hex) {
                Ok(repo_id) => resolve_repo_permission(&self.state, repo_id, user_id).await?,
                Err(_) => vec![],
            };

            if permission.is_empty() {
                denied_resource_permission.push(ResourcePermission {
                    resource_id,
                    permission,
                })
            } else {
                allowed_resource_permission.push(ResourcePermission {
                    resource_id,
                    permission,
                })
            }
        }

        let response = CheckUserPermissionResponse {
            allowed_resource_permission,
            denied_resource_permission,
        };

        Ok(Response::new(response))
    }

    /// Lists every repository the caller holds a role on. lore-server uses this
    /// to answer `RepositoryList` (`lore repository list`, the desktop client).
    async fn lookup_user_permissions(
        &self,
        request: Request<LookupUserPermissionsRequest>,
    ) -> Result<Response<LookupUserPermissionsResponse>, Status> {
        let claims = authenticate(&self.state, request.metadata()).await?;
        let req = request.into_inner();

        // Repositories ("urc") are the only resource type we have.
        if !matches!(req.resource_filter.as_str(), "" | "urc") {
            return Ok(Response::new(LookupUserPermissionsResponse {
                resource_permission: vec![],
                next_page_token: None,
            }));
        }

        // Unset or zero means "no limit", so serve the largest page we allow;
        // callers follow next_page_token for the rest.
        let limit = match req.page_size.and_then(|size| u32::try_from(size).ok()) {
            None | Some(0) => MAX_LIMIT,
            size => clamp_limit(size),
        };
        let cursor = req.page_token.as_deref().filter(|token| !token.is_empty());
        let page = self
            .state
            .storage
            .list_repo_permissions_for_user(claims.sub, limit, cursor)
            .await
            .map_err(map_storage_err)?;

        Ok(Response::new(LookupUserPermissionsResponse {
            resource_permission: page
                .items
                .into_iter()
                .map(|(repo_id, role)| ResourcePermission {
                    resource_id: format!("urc-{}", repo_id.as_simple()),
                    permission: role_permissions(role),
                })
                .collect(),
            next_page_token: page.next_cursor,
        }))
    }

    async fn get_user_info(
        &self,
        _: Request<GetUserInfoRequest>,
    ) -> Result<Response<GetUserInfoResponse>, Status> {
        Err(Status::unimplemented("not supported"))
    }

    async fn get_user_id(
        &self,
        _: Request<GetUserIdRequest>,
    ) -> Result<Response<GetUserIdResponse>, Status> {
        Err(Status::unimplemented("not supported"))
    }

    async fn get_provider_user_id(
        &self,
        _: Request<GetProviderUserIdRequest>,
    ) -> Result<Response<GetProviderUserIdResponse>, Status> {
        Err(Status::unimplemented("not supported"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{test_jwt_config, test_state};
    use tonic::metadata::MetadataMap;

    #[tokio::test]
    async fn resolve_repo_permission_maps_roles_to_permission_lists() {
        let state = test_state().await;
        let owner_id = Uuid::new_v4();
        let repo_id = Uuid::new_v4();

        let mut tx = state.storage.begin().await.unwrap();
        tx.insert_user(owner_id, "alice", "alice@example.com")
            .await
            .unwrap();
        tx.insert_repository(
            repo_id,
            owner_id,
            "vault",
            lv_core::models::Visibility::Private,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        // No permission row yet.
        assert!(resolve_repo_permission(&state, repo_id, owner_id)
            .await
            .unwrap()
            .is_empty());

        state
            .storage
            .set_repo_permission(repo_id, owner_id, RepoRole::Read)
            .await
            .unwrap();
        assert_eq!(
            resolve_repo_permission(&state, repo_id, owner_id)
                .await
                .unwrap(),
            vec!["read"]
        );

        state
            .storage
            .set_repo_permission(repo_id, owner_id, RepoRole::Write)
            .await
            .unwrap();
        assert_eq!(
            resolve_repo_permission(&state, repo_id, owner_id)
                .await
                .unwrap(),
            vec!["read", "write"]
        );

        state
            .storage
            .set_repo_permission(repo_id, owner_id, RepoRole::Admin)
            .await
            .unwrap();
        assert_eq!(
            resolve_repo_permission(&state, repo_id, owner_id)
                .await
                .unwrap(),
            vec!["read", "write", "admin"]
        );
    }

    #[test]
    fn extract_claims_rejects_missing_authorization_header() {
        let config = test_jwt_config(3600);
        let meta = MetadataMap::new();

        let err = extract_claims(&meta, &config).unwrap_err();
        assert_eq!(err.code(), tonic::Code::Unauthenticated);
    }

    #[test]
    fn extract_claims_accepts_valid_bearer_token() {
        let config = test_jwt_config(3600);
        let user_id = Uuid::new_v4();
        let token = lv_auth::jwt::encode(&config, user_id, "alice", 0).unwrap();

        let mut meta = MetadataMap::new();
        meta.insert("authorization", format!("Bearer {token}").parse().unwrap());

        let claims = extract_claims(&meta, &config).unwrap();
        assert_eq!(claims.sub, user_id);
    }

    #[test]
    fn extract_claims_rejects_expired_token() {
        // jsonwebtoken applies a default 60s leeway around `exp`, so the
        // token must be expired by more than that to be rejected.
        let config = test_jwt_config(-120);
        let token = lv_auth::jwt::encode(&config, Uuid::new_v4(), "alice", 0).unwrap();

        let mut meta = MetadataMap::new();
        meta.insert("authorization", format!("Bearer {token}").parse().unwrap());

        let err = extract_claims(&meta, &config).unwrap_err();
        assert_eq!(err.code(), tonic::Code::Unauthenticated);
        assert_eq!(err.message(), "token expired");
    }

    #[tokio::test]
    async fn revoked_logins_are_refused_but_api_keys_still_work() {
        let state = test_state().await;
        let user = Uuid::new_v4();
        let repo = Uuid::new_v4();
        let mut tx = state.storage.begin().await.unwrap();
        tx.insert_user(user, "alice", "alice@example.com")
            .await
            .unwrap();
        tx.insert_repository(repo, user, "vault", lv_core::models::Visibility::Private)
            .await
            .unwrap();
        tx.insert_repo_permission(repo, user, RepoRole::Admin)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let (key, hash) = lv_auth::token::generate_api_token();
        state
            .storage
            .insert_api_token(Uuid::new_v4(), user, "ci", &hash, None)
            .await
            .unwrap();
        let api = AuthApiImpl {
            state: state.clone(),
        };

        // Trades a token for one scoped to the repo, like the Lore CLI does.
        let exchange = async |token: &str| {
            let mut request = Request::new(ExchangeUserTokenForMultiresourceTokenRequest {
                resource_id: vec![format!("urc-{}", repo.as_simple())],
            });
            request
                .metadata_mut()
                .insert("authorization", format!("Bearer {token}").parse().unwrap());
            api.exchange_user_token_for_multiresource_token(request)
                .await
                .map(|r| r.into_inner().token.unwrap().user_token)
        };

        let login = lv_auth::jwt::encode(&state.jwt, user, "alice", 0).unwrap();
        let scoped = exchange(&login).await.unwrap();

        let mut tx = state.storage.begin().await.unwrap();
        tx.revoke_logins(user).await.unwrap();
        tx.commit().await.unwrap();

        // A repo token mustn't be a way to get fresh ones either.
        for token in [&login, &scoped] {
            let err = exchange(token).await.unwrap_err();
            assert_eq!(err.code(), tonic::Code::Unauthenticated);
        }

        // lore-server asks about a login on the user's behalf.
        let fresh = api
            .exchange_api_key_for_user_token(Request::new(ExchangeApiKeyForUserTokenRequest {
                api_key: key,
            }))
            .await
            .unwrap()
            .into_inner()
            .user_token
            .unwrap()
            .user_token;
        for (target, allowed) in [(&login, false), (&fresh, true)] {
            let mut request = Request::new(CheckUserPermissionRequest {
                target_user: Some(crate::proto::auth_api::TargetUser {
                    user: Some(target_user::User::UserToken(target.clone())),
                }),
                resource_id: vec![format!("urc-{}", repo.as_simple())],
            });
            request
                .metadata_mut()
                .insert("authorization", format!("Bearer {fresh}").parse().unwrap());
            assert_eq!(api.check_user_permission(request).await.is_ok(), allowed);
        }

        // Tokens traded for a current login are current too, but can't be
        // traded again.
        let scoped = exchange(&fresh).await.unwrap();
        let mut request = Request::new(CheckUserPermissionRequest {
            target_user: None,
            resource_id: vec![format!("urc-{}", repo.as_simple())],
        });
        request
            .metadata_mut()
            .insert("authorization", format!("Bearer {scoped}").parse().unwrap());
        assert!(api.check_user_permission(request).await.is_ok());
        let err = exchange(&scoped).await.unwrap_err();
        assert_eq!(err.code(), tonic::Code::PermissionDenied);
    }

    #[tokio::test]
    async fn exchange_api_key_for_user_token_rejects_unknown_key() {
        let state = test_state().await;
        let impl_ = AuthApiImpl { state };

        let request = Request::new(ExchangeApiKeyForUserTokenRequest {
            api_key: "lv_does-not-exist".into(),
        });
        let err = impl_
            .exchange_api_key_for_user_token(request)
            .await
            .unwrap_err();
        assert_eq!(err.code(), tonic::Code::Unauthenticated);
    }

    #[tokio::test]
    async fn exchange_api_key_for_user_token_succeeds_for_known_key() {
        let state = test_state().await;
        let user_id = Uuid::new_v4();
        let mut tx = state.storage.begin().await.unwrap();
        tx.insert_user(user_id, "alice", "alice@example.com")
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let hash = lv_auth::token::hash_api_token("lv_test-token");
        state
            .storage
            .insert_api_token(Uuid::new_v4(), user_id, "ci", &hash, None)
            .await
            .unwrap();

        let impl_ = AuthApiImpl { state };
        let request = Request::new(ExchangeApiKeyForUserTokenRequest {
            api_key: "lv_test-token".into(),
        });
        let response = impl_
            .exchange_api_key_for_user_token(request)
            .await
            .unwrap()
            .into_inner();

        assert_eq!(response.user_token.unwrap().user_id, user_id.to_string());
    }

    #[tokio::test]
    async fn api_keys_and_tokens_from_them_stop_together() {
        let state = test_state().await;
        let user = Uuid::new_v4();
        let mut tx = state.storage.begin().await.unwrap();
        tx.insert_user(user, "alice", "alice@example.com")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let now = OffsetDateTime::now_utc();
        let add = async |raw: &str, expires_at| {
            let id = Uuid::new_v4();
            let hash = lv_auth::token::hash_api_token(raw);
            state
                .storage
                .insert_api_token(id, user, raw, &hash, expires_at)
                .await
                .unwrap();
            id
        };
        add("lv_expired", Some(now - Duration::seconds(1))).await;
        let ci = add("lv_ci", Some(now + Duration::days(1))).await;
        add("lv_other", None).await;

        let err = sign_in_with_api_key(&state, "lv_expired")
            .await
            .unwrap_err();
        assert_eq!(err.code(), tonic::Code::Unauthenticated);

        let ci_login = sign_in_with_api_key(&state, "lv_ci").await.unwrap();
        let other_login = sign_in_with_api_key(&state, "lv_other").await.unwrap();
        let api = AuthApiImpl {
            state: state.clone(),
        };
        let mut request = Request::new(ExchangeUserTokenForMultiresourceTokenRequest {
            resource_id: vec![],
        });
        let bearer = format!("Bearer {}", ci_login.user_token);
        request
            .metadata_mut()
            .insert("authorization", bearer.parse().unwrap());
        let ci_scoped = api
            .exchange_user_token_for_multiresource_token(request)
            .await
            .unwrap()
            .into_inner()
            .token
            .unwrap();

        let works = async |token: &UserToken| {
            let mut meta = tonic::metadata::MetadataMap::new();
            let bearer = format!("Bearer {}", token.user_token);
            meta.insert("authorization", bearer.parse().unwrap());
            authenticate(&state, &meta).await.is_ok()
        };
        assert!(works(&ci_login).await && works(&ci_scoped).await);

        state.storage.delete_api_token(user, ci).await.unwrap();
        assert!(sign_in_with_api_key(&state, "lv_ci").await.is_err());
        assert!(!works(&ci_login).await);
        assert!(!works(&ci_scoped).await);
        assert!(works(&other_login).await);

        // Nothing works while the password has to be changed.
        let mut tx = state.storage.begin().await.unwrap();
        tx.set_admin_flags(user, false, true).await.unwrap();
        tx.commit().await.unwrap();
        assert!(!works(&other_login).await);
        let err = sign_in_with_api_key(&state, "lv_other").await.unwrap_err();
        assert_eq!(err.code(), tonic::Code::Unauthenticated);
    }

    /// Exchanges `user_id`'s identity token for one scoped to `repo_ids` and
    /// returns the `(resource_id, permissions)` pairs the new token grants.
    async fn exchanged_grants(
        state: &GatewayState,
        user_id: Uuid,
        repo_ids: &[Uuid],
    ) -> Vec<(String, Vec<String>)> {
        let token = lv_auth::jwt::encode(&state.jwt, user_id, "someone", 0).unwrap();
        let mut request = Request::new(ExchangeUserTokenForMultiresourceTokenRequest {
            resource_id: repo_ids
                .iter()
                .map(|id| format!("urc-{}", id.as_simple()))
                .collect(),
        });
        request
            .metadata_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());

        let impl_ = AuthApiImpl {
            state: state.clone(),
        };
        let scoped = impl_
            .exchange_user_token_for_multiresource_token(request)
            .await
            .unwrap()
            .into_inner()
            .token
            .unwrap()
            .user_token;
        lv_auth::jwt::decode(&state.jwt, &scoped)
            .unwrap()
            .resources
            .into_iter()
            .map(|r| (r.resource_id, r.permission))
            .collect()
    }

    #[tokio::test]
    async fn multiresource_token_only_grants_what_the_caller_holds() {
        let state = test_state().await;
        let (owner, reader, stranger) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let repo_id = Uuid::new_v4();

        let mut tx = state.storage.begin().await.unwrap();
        for (id, name) in [(owner, "alice"), (reader, "bob"), (stranger, "mallory")] {
            tx.insert_user(id, name, &format!("{name}@example.com"))
                .await
                .unwrap();
        }
        tx.insert_repository(
            repo_id,
            owner,
            "vault",
            lv_core::models::Visibility::Private,
        )
        .await
        .unwrap();
        tx.insert_repo_permission(repo_id, owner, RepoRole::Admin)
            .await
            .unwrap();
        tx.insert_repo_permission(repo_id, reader, RepoRole::Read)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let resource = format!("urc-{}", repo_id.as_simple());
        assert_eq!(
            exchanged_grants(&state, owner, &[repo_id]).await,
            vec![(
                resource.clone(),
                vec!["read".into(), "write".into(), "admin".into()]
            )]
        );
        // A read-only collaborator must not be handed write access.
        assert_eq!(
            exchanged_grants(&state, reader, &[repo_id]).await,
            vec![(resource, vec!["read".to_string()])]
        );
        // Neither strangers nor unknown repos get any grant at all.
        assert!(exchanged_grants(&state, stranger, &[repo_id])
            .await
            .is_empty());
        assert!(exchanged_grants(&state, owner, &[Uuid::new_v4()])
            .await
            .is_empty());
    }

    #[tokio::test]
    async fn lookup_user_permissions_pages_through_only_the_callers_repos() {
        let state = test_state().await;
        let (alice, bob) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = state.storage.begin().await.unwrap();
        for (id, name) in [(alice, "alice"), (bob, "bob")] {
            tx.insert_user(id, name, &format!("{name}@example.com"))
                .await
                .unwrap();
        }
        let mut alices = Vec::new();
        for i in 0..5 {
            let id = Uuid::new_v4();
            tx.insert_repository(
                id,
                alice,
                &format!("repo-{i}"),
                lv_core::models::Visibility::Private,
            )
            .await
            .unwrap();
            tx.insert_repo_permission(id, alice, RepoRole::Admin)
                .await
                .unwrap();
            alices.push(format!("urc-{}", id.as_simple()));
        }
        // One of them is shared with bob, read-only.
        let shared = alices[0].clone();
        let shared_id = Uuid::parse_str(shared.strip_prefix("urc-").unwrap()).unwrap();
        tx.insert_repo_permission(shared_id, bob, RepoRole::Read)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        alices.sort();

        let impl_ = AuthApiImpl {
            state: state.clone(),
        };
        let lookup = |user: Uuid, page_size: Option<i32>, page_token: Option<String>| {
            let token = lv_auth::jwt::encode(&state.jwt, user, "someone", 0).unwrap();
            let mut request = Request::new(LookupUserPermissionsRequest {
                resource_filter: "urc".into(),
                context_filter: None,
                page_size,
                page_token,
            });
            request
                .metadata_mut()
                .insert("authorization", format!("Bearer {token}").parse().unwrap());
            impl_.lookup_user_permissions(request)
        };

        let mut seen = Vec::new();
        let mut page_token = None;
        loop {
            let page = lookup(alice, Some(2), page_token)
                .await
                .unwrap()
                .into_inner();
            assert!(page.resource_permission.len() <= 2);
            seen.extend(page.resource_permission.into_iter().map(|r| r.resource_id));
            page_token = page.next_page_token;
            if page_token.is_none() {
                break;
            }
        }
        assert_eq!(seen, alices);

        let bobs = lookup(bob, None, None).await.unwrap().into_inner();
        assert_eq!(bobs.resource_permission.len(), 1);
        assert_eq!(bobs.resource_permission[0].resource_id, shared);
        assert_eq!(bobs.resource_permission[0].permission, vec!["read"]);
        assert!(bobs.next_page_token.is_none());
    }
}
