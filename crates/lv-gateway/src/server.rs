use std::net::SocketAddr;

use anyhow::{bail, Context, Result};
use tonic::transport::{Identity, Server, ServerTlsConfig};
use tracing::{info, warn};

use crate::proto::auth_api::urc_auth_api_server::UrcAuthApiServer;
use crate::proto::lore_environment_v1::environment_service_server::EnvironmentServiceServer as EnvironmentServiceServerV1;
use crate::proto::rebac::rebac_api_server::RebacApiServer;
use crate::proto::urc::rpc::environment_service_server::EnvironmentServiceServer;
use crate::services::auth::AuthApiImpl;
use crate::services::environment::EnvironmentServiceImpl;
use crate::services::rebac::RebacApiImpl;
use crate::state::GatewayState;

/// Serves over TLS if given a certificate and key, or in plaintext if both are
/// missing or empty.
pub async fn serve(
    addr: SocketAddr,
    state: GatewayState,
    tls_cert: Option<String>,
    tls_key: Option<String>,
) -> Result<()> {
    let mut builder = Server::builder();
    match (
        tls_cert.filter(|s| !s.is_empty()),
        tls_key.filter(|s| !s.is_empty()),
    ) {
        (Some(cert), Some(key)) => {
            let cert_pem =
                std::fs::read(&cert).with_context(|| format!("reading TLS certificate {cert}"))?;
            let key_pem = std::fs::read(&key).with_context(|| format!("reading TLS key {key}"))?;
            let tls = ServerTlsConfig::new().identity(Identity::from_pem(cert_pem, key_pem));
            builder = builder.tls_config(tls)?;
            info!(%addr, "gRPC auth service listening (TLS)");
        }
        (None, None) => {
            info!(%addr, "gRPC auth service listening (plaintext)");
            // Lore clients only use plaintext with http:// and a loopback host.
            if !state.server_url.starts_with("http://") {
                warn!(
                    public_url = %state.server_url,
                    "Lore clients will expect TLS at this URL: set tls_cert and tls_key, \
                     or put a proxy that handles TLS in front"
                );
            }
        }
        _ => bail!("tls_cert and tls_key must be set together"),
    }

    let env_svc = EnvironmentServiceImpl::new(&state);

    builder
        .add_service(UrcAuthApiServer::new(AuthApiImpl {
            state: state.clone(),
        }))
        .add_service(EnvironmentServiceServer::new(env_svc.clone()))
        .add_service(EnvironmentServiceServerV1::new(env_svc))
        .add_service(RebacApiServer::new(RebacApiImpl {
            state: state.clone(),
        }))
        .serve(addr)
        .await?;

    Ok(())
}
