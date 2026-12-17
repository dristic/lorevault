use config::{Config, ConfigError, Environment, File};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct Settings {
    pub admin: AdminConfig,
    pub server: ServerConfig,
    pub database: DatabaseConfig,
    pub auth: AuthConfig,
    /// Without this, LoreVault runs but can't browse repository contents.
    pub lore_server: Option<LoreServerConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AdminConfig {
    /// If user creation is locked to only admins or open to anyone.
    pub open_user_creation: bool,
    /// Default admin account username.
    pub admin_user: String,
    /// Default admin account email.
    pub admin_email: String,
    /// Default admin password. Change using the admin CLI after initialization.
    pub admin_password: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ServerConfig {
    pub bind: String,
    pub grpc_bind: String,
    /// Public URL announced to Lore CLI clients (gRPC endpoint for the auth service).
    pub public_url: String,
    /// Base HTTP URL for the web UI, used to build browser-login redirect URLs.
    pub web_url: String,
    /// Path to the TLS certificate PEM file.
    pub tls_cert: Option<String>,
    /// Path to the TLS private key PEM file.
    pub tls_key: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DatabaseConfig {
    /// SQLite database URL, e.g. `sqlite:./data/lorevault.db`
    pub url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AuthConfig {
    pub jwt_issuer: String,
    pub jwt_private_key_pem: String,
    /// How long a login lasts.
    pub jwt_ttl_secs: i64,
    /// How long a Lore client can use a repo before LoreVault checks its access
    /// again. Clients renew this themselves while the login is valid.
    #[serde(default = "default_repo_ttl_secs")]
    pub jwt_repo_ttl_secs: i64,
    #[serde(default)]
    pub jwt_extra_audience: Vec<String>,
}

/// The lore-server whose repositories this instance manages.
#[derive(Debug, Clone, Deserialize)]
pub struct LoreServerConfig {
    /// gRPC endpoint, e.g. `https://vcs.example.com:41337`.
    pub grpc_url: String,
    /// HTTP endpoint, e.g. `https://vcs.example.com:41339`. Needs
    /// `server.http.presigned_url_hmac_key` set in lore-server's config.
    pub http_url: String,
    /// The HTTP endpoint as users reach it, if that isn't `http_url`. They
    /// download files from it directly.
    pub public_http_url: Option<String>,
    /// Path to a PEM certificate to trust, if lore-server's isn't publicly signed.
    pub ca_cert: Option<String>,
}

fn default_repo_ttl_secs() -> i64 {
    86400
}

impl Settings {
    pub fn load() -> Result<Self, ConfigError> {
        Config::builder()
            .add_source(File::with_name("config/default"))
            .add_source(File::with_name("config/local").required(false))
            .add_source(Environment::with_prefix("LV").separator("__"))
            .build()?
            .try_deserialize()
    }
}
