use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation};
use rand::rngs::OsRng;
use rsa::{
    pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding},
    traits::PublicKeyParts,
    RsaPrivateKey,
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use lv_core::models::{ApiKey, User};

use crate::error::{AuthError, Result};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct LoreResourcePermission {
    pub resource_id: String,
    pub permission: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Claims {
    pub iss: String,
    pub sub: Uuid,
    pub exp: i64,
    pub iat: i64,
    /// Audience — hostnames this token is valid for (used by Lore CLI domain check).
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub aud: Vec<String>,
    /// Display name (Lore CLI reads `name` from the JWT).
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub preferred_username: String,
    /// Required by lore-server's JWTUserInfo deserializer; identifies the auth environment.
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub env: String,
    /// Resources that this token has access to.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub resources: Vec<LoreResourcePermission>,
    /// Identity provider — required by lore-server's AuthorizationToken deserializer.
    /// Always emitted (even as empty string) so decode::<AuthorizationToken> succeeds
    /// and the resources field is read rather than falling back to JWTUserInfo.
    pub idp: String,
    /// Lets the bearer have lore-server issue download URLs, and attribute
    /// pushes to other people. Only for tokens LoreVault keeps to itself.
    #[serde(skip_serializing_if = "std::ops::Not::not", default)]
    pub is_service_account: bool,
    /// Marks a token from `encode_scoped`. `resources` can't tell on its own:
    /// it's empty when the user had no access to any repo they asked for.
    #[serde(skip_serializing_if = "std::ops::Not::not", default)]
    pub repo_scoped: bool,
    /// The API token this came from, if any. Deleting that token ends this one.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub api_key_id: Option<Uuid>,
    /// The user's `session_version` when this was issued. Absent from older
    /// tokens, which count as version 0.
    #[serde(default)]
    pub session_version: i64,
}

impl Claims {
    /// Whether this was issued since `user` was last signed out. Use
    /// [`crate::session::current_user`] to check that a token still works.
    pub(crate) fn is_current_for(&self, user: &User) -> bool {
        self.sub == user.id && self.session_version == user.session_version
    }

    /// Whether this is a login, which can do anything its user can, rather than
    /// a token that's only for using certain repos on lore-server.
    pub fn is_login(&self) -> bool {
        !self.repo_scoped && !self.is_service_account && self.resources.is_empty()
    }
}

pub struct JwtConfig {
    pub issuer: String,
    /// Hostnames this server serves; written into `aud` so Lore's domain check passes.
    pub audience: Vec<String>,
    pub encoding_key: EncodingKey,
    pub decoding_key: DecodingKey,
    /// Lifetime of a login, in seconds.
    pub ttl_seconds: i64,
    /// Lifetime of a token for specific repos, in seconds. lore-server honors
    /// its grants until it expires, even if the user loses access meanwhile.
    pub repo_ttl_seconds: i64,
    /// Precomputed JWKS
    pub jwks: serde_json::Value,
}

impl JwtConfig {
    pub fn from_rsa_pem(
        issuer: String,
        audience: Vec<String>,
        private_pem: &[u8],
        ttl_seconds: i64,
        repo_ttl_seconds: i64,
    ) -> Result<Self> {
        let pem_str =
            std::str::from_utf8(private_pem).map_err(|e| AuthError::Internal(e.to_string()))?;

        let rsa_key = RsaPrivateKey::from_pkcs8_pem(pem_str)
            .map_err(|e| AuthError::Internal(e.to_string()))?;

        let encoding_key = EncodingKey::from_rsa_pem(private_pem)
            .map_err(|e| AuthError::Internal(e.to_string()))?;
        let decoding_key = DecodingKey::from_rsa_raw_components(
            &rsa_key.n().to_bytes_be(),
            &rsa_key.e().to_bytes_be(),
        );

        let n = URL_SAFE_NO_PAD.encode(rsa_key.n().to_bytes_be());
        let e = URL_SAFE_NO_PAD.encode(rsa_key.e().to_bytes_be());

        let jwks = serde_json::json!({
            "keys": [{ "kty": "RSA", "use": "sig", "alg": "RS256", "kid": "1", "n": n, "e": e }]
        });

        Ok(Self {
            issuer,
            audience,
            encoding_key,
            decoding_key,
            ttl_seconds,
            repo_ttl_seconds,
            jwks,
        })
    }
}

/// Generates a signing key, as PKCS#8 PEM.
pub fn generate_private_key_pem() -> Result<String> {
    let key =
        RsaPrivateKey::new(&mut OsRng, 2048).map_err(|e| AuthError::Internal(e.to_string()))?;
    let pem = key
        .to_pkcs8_pem(LineEnding::LF)
        .map_err(|e| AuthError::Internal(e.to_string()))?;
    Ok(pem.to_string())
}

/// Encode a login token, good until it expires or `session_version` moves on.
pub fn encode(
    config: &JwtConfig,
    user_id: Uuid,
    username: &str,
    session_version: i64,
) -> Result<String> {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let claims = Claims {
        iss: config.issuer.clone(),
        aud: config.audience.clone(),
        sub: user_id,
        name: username.to_string(),
        preferred_username: username.to_string(),
        env: config.issuer.clone(),
        iat: now,
        exp: now + config.ttl_seconds,
        resources: vec![],
        idp: String::new(),
        is_service_account: false,
        repo_scoped: false,
        api_key_id: None,
        session_version,
    };

    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("1".to_string());
    jsonwebtoken::encode(&header, &claims, &config.encoding_key)
        .map_err(|e| AuthError::Internal(e.to_string()))
}

/// Encode a login made with an API token. It ends when the API token does.
pub fn encode_for_api_key(config: &JwtConfig, user: &User, key: &ApiKey) -> Result<String> {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let ttl_end = now + config.ttl_seconds;
    let claims = Claims {
        iss: config.issuer.clone(),
        aud: config.audience.clone(),
        sub: user.id,
        name: user.username.clone(),
        preferred_username: user.username.clone(),
        env: config.issuer.clone(),
        iat: now,
        exp: key
            .expires_at
            .map_or(ttl_end, |at| at.unix_timestamp().min(ttl_end)),
        resources: vec![],
        idp: String::new(),
        is_service_account: false,
        repo_scoped: false,
        api_key_id: Some(key.id),
        session_version: user.session_version,
    };

    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("1".to_string());
    jsonwebtoken::encode(&header, &claims, &config.encoding_key)
        .map_err(|e| AuthError::Internal(e.to_string()))
}

/// Encode a token carrying per-repository grants as `(repo_id, permissions)`,
/// for the user signed in with `login`.
///
/// lore-server trusts the `resources` claim as the final answer and does not
/// call back to check it, so callers must pass only grants the user really
/// holds. With no grants the claim is omitted, which lore-server treats as an
/// identity token and checks online.
pub fn encode_scoped(
    config: &JwtConfig,
    login: &Claims,
    grants: Vec<(Uuid, Vec<String>)>,
) -> Result<String> {
    let now = OffsetDateTime::now_utc().unix_timestamp();

    let resources = grants
        .into_iter()
        .map(|(repo_id, permission)| LoreResourcePermission {
            resource_id: format!("urc-{}", repo_id.as_simple()),
            permission,
        })
        .collect::<Vec<LoreResourcePermission>>();

    let mut exp = now + config.repo_ttl_seconds;
    if login.api_key_id.is_some() {
        // Don't outlive the API token, which might expire before then.
        exp = exp.min(login.exp);
    }

    let claims = Claims {
        iss: config.issuer.clone(),
        aud: config.audience.clone(),
        sub: login.sub,
        name: login.name.clone(),
        preferred_username: login.name.clone(),
        env: config.issuer.clone(),
        iat: now,
        exp,
        resources,
        idp: String::new(),
        is_service_account: false,
        repo_scoped: true,
        api_key_id: login.api_key_id,
        session_version: login.session_version,
    };

    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("1".to_string());
    jsonwebtoken::encode(&header, &claims, &config.encoding_key)
        .map_err(|e| AuthError::Internal(e.to_string()))
}

/// Encode a token for LoreVault's own calls to lore-server about one repo, on
/// behalf of `user_id`. Never hand it to a client: see `is_service_account`.
pub fn encode_service(
    config: &JwtConfig,
    user_id: Uuid,
    repo_id: Uuid,
    ttl_seconds: i64,
) -> Result<String> {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let claims = Claims {
        iss: config.issuer.clone(),
        aud: config.audience.clone(),
        sub: user_id,
        name: "lorevault".to_string(),
        preferred_username: "lorevault".to_string(),
        env: config.issuer.clone(),
        iat: now,
        exp: now + ttl_seconds,
        resources: vec![LoreResourcePermission {
            resource_id: format!("urc-{}", repo_id.as_simple()),
            permission: vec!["read".to_string()],
        }],
        idp: String::new(),
        is_service_account: true,
        repo_scoped: true,
        api_key_id: None,
        // Only lore-server sees these, and it doesn't check the version.
        session_version: 0,
    };

    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("1".to_string());
    jsonwebtoken::encode(&header, &claims, &config.encoding_key)
        .map_err(|e| AuthError::Internal(e.to_string()))
}

pub fn decode(config: &JwtConfig, token: &str) -> Result<Claims> {
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&[&config.issuer]);
    validation.validate_aud = false;
    jsonwebtoken::decode::<Claims>(token, &config.decoding_key, &validation)
        .map(|d| d.claims)
        .map_err(|e| {
            tracing::warn!(error = %e, "JWT decode failed");
            match e.kind() {
                jsonwebtoken::errors::ErrorKind::ExpiredSignature => AuthError::TokenExpired,
                _ => AuthError::TokenInvalid,
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Test-only fixture key — never used outside the test binary.
    const TEST_PRIVATE_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----
MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC0pTr0Js+PZbmN
apNhLY/sLZlxQo4SXkVw+F64TE+uws3lRM9NOOcPIH5zkkgyZOlN/708RzMHEggT
Z6qrYQarjkZTCaIN9WYlpfDR7l3dQp2OJBw+PoYU/CQdBK01hsOtUwS7ocX/awdP
rkYdx+OpqlbkHQH16VzQJlMo4EnEtxo07uLU2FmNeJEKtfmL32kg1mQvvP3XT/6R
LpAxyuHQ2Xf+nxY2HsPdms3pU3OnIuKP5YhNFuurrFAjZfX05z+HCNPHiDIEEbVo
ulroj/tQjryxB/8g8xqA8YbpepHtXJcYFqvurSrKXPWQjfQHi9jJN4xlRsR1kWsE
34AmdTqVAgMBAAECggEADyWkqBjCAjDiKmazlWwr236mVV4iig1ADt0wmg0CCHIa
sB0BMeUx0K2llLzBE4KtImZtgGqq726WYUQpxiWEWOm84VUXMsrvJfyAUSYG1ljx
25uRB7IX7ZYH1CwSdwDGExg5Nx91OfnIOujuxav/XbhkAUwiYDORXf28rtqBrP4W
DOty7b/6Wq8AVyNs4qW0BlfwxYbZ7FLj6h+yo5oTDRlIDRaiVbvJsJaYhl3pAdBW
BAl6CzGDKkqSPTk43gKGUuzEk+N8ZoVIIsZZp4AfpqkX1ZF5R9D6tFWiN/E5vp0V
m2tUCWld1SpOIw/9nhBSUFh1MaxX2TafLBJSqJADMQKBgQD2dxwSVYRwj1xB3O/I
rmtpHbuB7G1eLY1Tk5IaKMcnsBb8oMQ3wTLZNPAzPeLJv0f4ca0bqQ6kuizp3RMR
kNRjJLQOsqF1+gMypegz9WUCm1pMHCHXRnOsXhxLTwnXOJ3A/SezpZ5jjI1GLT41
Rz1caUkRnOmbENTAc8OlBZmcZQKBgQC7okShXd84QyVJnfCtCStvUJccYU52HLgj
3kPymmAQfWE9K00E5WWgFLhjZcM4Kv4PSaZ3uGBCwoFF7jVyHfedsZqi+T/uwldX
GJAA91j9udEtdK6t3fTQRA5bJl/tLW8DXO/Peg8I5wn8EvrtcG02/T0gRbB3sJRx
4ubgmIpKcQKBgGiKQRftug1cYY92PSbsBJdDi0Mim4k03Rs0HuaFoWPOJxHkxxW3
FvBWqgOyHj3gqpBQ91IiNRnd9isEIJB01AFxkgYh8qZt82lKQeG4Fq4yYuyhiiEb
uvjDulCfJ9doJlGzj2F9wF8NQOchTZ+fpgFKjzmvSs8BJpyy/atDYtKZAoGAHA97
ZgqM3HQmOmk1WhtZ9I6/2o2u1zkaTLrrvHdb0Ht/tE8qeIX5+cO/g5XvaRH85rpj
+9mGA9Xk0Vl7grJ6mom6D49pAULtHuhceNiE5YUJhFvD19quxwq2fukxRV4bEQyw
DH47i2BJ/Pm1rxa2LpgWsSHa7ztoJ9QAJSyK2fECgYEA48jVkXCbL8YB2RVCa4pn
NJEAG0gHin2mXm5jguZDiTiKkR3oWpcvI+5tqf1hPOz/0zSTsircJzy+yn1fV6cP
555euvrYUa9d9xiHHYJCk5zon0l0CraTxiEyOnimda5a7aFkPPm91uxaLDPvHbHa
u8tgI2zyRqyWT4Jf9qqqFVw=
-----END PRIVATE KEY-----
";

    fn test_config(ttl_seconds: i64) -> JwtConfig {
        JwtConfig::from_rsa_pem(
            "https://lorevault.test".into(),
            vec!["lorevault.test".into()],
            TEST_PRIVATE_KEY_PEM.as_bytes(),
            ttl_seconds,
            ttl_seconds / 2,
        )
        .unwrap()
    }

    fn login(config: &JwtConfig, user_id: Uuid) -> Claims {
        decode(config, &encode(config, user_id, "bob", 0).unwrap()).unwrap()
    }

    #[test]
    fn tokens_from_an_api_key_expire_with_it() {
        let config = test_config(3600);
        let now = OffsetDateTime::now_utc();
        let user = User {
            id: Uuid::new_v4(),
            username: "bob".into(),
            email: "bob@example.com".into(),
            is_admin: false,
            must_change_password: false,
            session_version: 3,
            created_at: now,
        };
        for (expires_in, login_ttl, scoped_ttl) in [
            (None, 3600, 1800),
            (Some(600), 600, 600),
            (Some(99_999), 3600, 1800),
        ] {
            let key = ApiKey {
                id: Uuid::new_v4(),
                expires_at: expires_in.map(|s| now + time::Duration::seconds(s)),
            };
            let login = encode_for_api_key(&config, &user, &key).unwrap();
            let login = decode(&config, &login).unwrap();
            assert!(login.is_login());
            let scoped = encode_scoped(&config, &login, vec![]).unwrap();
            let scoped = decode(&config, &scoped).unwrap();
            for (claims, ttl) in [(login, login_ttl), (scoped, scoped_ttl)] {
                assert_eq!(claims.api_key_id, Some(key.id));
                assert_eq!(claims.session_version, 3);
                // The clock may tick over between the two readings of it.
                assert!((claims.exp - now.unix_timestamp() - ttl).abs() <= 1);
            }
        }
    }

    #[test]
    fn encode_then_decode_roundtrips_claims() {
        let config = test_config(3600);
        let user_id = Uuid::new_v4();
        let token = encode(&config, user_id, "alice", 0).unwrap();

        let claims = decode(&config, &token).unwrap();
        assert_eq!(claims.sub, user_id);
        assert_eq!(claims.preferred_username, "alice");
        assert_eq!(claims.iss, "https://lorevault.test");
        assert!(claims.resources.is_empty());
        assert_eq!(claims.exp - claims.iat, config.ttl_seconds);
    }

    #[test]
    fn only_logins_count_as_logins() {
        let config = test_config(3600);
        let (user, repo) = (Uuid::new_v4(), Uuid::new_v4());
        let read = vec!["read".to_string()];
        for (token, is_login) in [
            (encode(&config, user, "bob", 0), true),
            (
                encode_scoped(&config, &login(&config, user), vec![(repo, read)]),
                false,
            ),
            (encode_scoped(&config, &login(&config, user), vec![]), false),
            (encode_service(&config, user, repo, 60), false),
        ] {
            let claims = decode(&config, &token.unwrap()).unwrap();
            assert_eq!(claims.is_login(), is_login);
        }
    }

    #[test]
    fn encode_scoped_includes_repo_permissions() {
        let config = test_config(3600);
        let repo_id = Uuid::new_v4();
        let grants = vec![(repo_id, vec!["read".to_string()])];
        let token = encode_scoped(&config, &login(&config, Uuid::new_v4()), grants).unwrap();

        let claims = decode(&config, &token).unwrap();
        assert_eq!(claims.resources.len(), 1);
        assert_eq!(
            claims.resources[0].resource_id,
            format!("urc-{}", repo_id.as_simple())
        );
        assert_eq!(claims.resources[0].permission, vec!["read"]);
        assert_eq!(claims.exp - claims.iat, config.repo_ttl_seconds);
    }

    #[test]
    fn only_service_tokens_carry_the_service_claim() {
        let config = test_config(3600);
        let (user, repo) = (Uuid::new_v4(), Uuid::new_v4());
        let service = encode_service(&config, user, repo, 60).unwrap();
        assert!(decode(&config, &service).unwrap().is_service_account);

        let scoped = encode_scoped(&config, &login(&config, user), vec![(repo, vec![])]).unwrap();
        for token in [encode(&config, user, "bob", 0).unwrap(), scoped] {
            assert!(!decode(&config, &token).unwrap().is_service_account);
        }
    }

    #[test]
    fn decode_rejects_expired_token() {
        // jsonwebtoken applies a default 60s leeway around `exp`, so the
        // token must be expired by more than that to be rejected.
        let config = test_config(-120);
        let token = encode(&config, Uuid::new_v4(), "alice", 0).unwrap();

        assert!(matches!(
            decode(&config, &token),
            Err(AuthError::TokenExpired)
        ));
    }

    #[test]
    fn decode_rejects_token_from_different_issuer() {
        let issuer_a = test_config(3600);
        let mut issuer_b = test_config(3600);
        issuer_b.issuer = "https://other.test".into();

        let token = encode(&issuer_a, Uuid::new_v4(), "alice", 0).unwrap();
        assert!(matches!(
            decode(&issuer_b, &token),
            Err(AuthError::TokenInvalid)
        ));
    }

    #[test]
    fn decode_rejects_tampered_token() {
        let config = test_config(3600);
        let mut token = encode(&config, Uuid::new_v4(), "alice", 0).unwrap();
        token.push('x');

        assert!(decode(&config, &token).is_err());
    }
}
