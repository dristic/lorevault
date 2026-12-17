use std::sync::Arc;

use lv_auth::{jwt::JwtConfig, provider::AuthProvider};
use lv_lore_client::LoreClient;
use lv_storage::Storage;

use crate::config::Settings;

#[derive(Clone)]
pub struct AppState {
    pub config: Settings,
    pub storage: Arc<dyn Storage>,
    pub auth: Arc<dyn AuthProvider>,
    pub jwt: Arc<JwtConfig>,
    /// `None` when no lore-server is configured.
    pub lore: Option<LoreClient>,
}

impl AppState {
    pub fn new(
        config: Settings,
        storage: Arc<dyn Storage>,
        auth: Arc<dyn AuthProvider>,
        jwt: Arc<JwtConfig>,
    ) -> anyhow::Result<Self> {
        let lore = match &config.lore_server {
            Some(lore) => {
                let ca_cert = lore.ca_cert.as_ref().map(std::fs::read).transpose()?;
                Some(LoreClient::new(
                    &lore.grpc_url,
                    &lore.http_url,
                    lore.public_http_url.as_deref(),
                    ca_cert.as_deref(),
                )?)
            }
            None => None,
        };
        Ok(Self {
            config,
            storage,
            auth,
            jwt,
            lore,
        })
    }
}
