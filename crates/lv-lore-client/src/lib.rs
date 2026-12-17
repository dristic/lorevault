//! Read-only client for browsing repositories on a `lore-server`.
//!
//! Only metadata passes through here. File contents never do: for those,
//! [`LoreClient::presign`] returns a URL that the user fetches from
//! `lore-server` directly, so LoreVault doesn't have to scale with it.

pub mod proto;

use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tonic::metadata::MetadataValue;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint};
use tonic::{Code, Request, Status};
use uuid::Uuid;

use proto::lore::model::v1::Address;
use proto::lore::revision::v1::branch_get_request::Query as BranchQuery;
use proto::lore::revision::v1::revision_service_client::RevisionServiceClient;
use proto::lore::revision::v1::{BranchGetRequest, BranchListRequest};
use proto::lore::thin_client::v1::revision_tree_request::Query as TreeQuery;
use proto::lore::thin_client::v1::revision_tree_response::Payload;
use proto::lore::thin_client::v1::thin_client_service_client::ThinClientServiceClient;
use proto::lore::thin_client::v1::{FileMode, NodeType, RevisionTreeRequest, TreeNode};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Error)]
pub enum LoreError {
    #[error("not found")]
    NotFound,
    #[error("{0}")]
    InvalidRequest(String),
    /// Any failure the caller can't fix: unreachable, misconfigured, or broken.
    #[error("lore-server request failed: {0}")]
    Server(String),
}

impl From<Status> for LoreError {
    fn from(status: Status) -> Self {
        match status.code() {
            Code::NotFound => LoreError::NotFound,
            Code::InvalidArgument => LoreError::InvalidRequest(status.message().to_string()),
            code => LoreError::Server(format!("{code:?}: {}", status.message())),
        }
    }
}

pub type Result<T> = std::result::Result<T, LoreError>;

/// Who a call is made as. `token` must be a JWT that `lore-server` accepts and
/// that grants access to `repo_id`.
#[derive(Debug, Clone, Copy)]
pub struct RepoAuth<'a> {
    pub repo_id: Uuid,
    pub token: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    pub name: String,
    /// Hex signature of the newest revision. `None` before the first push.
    pub latest: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Directory,
    File,
    /// A mounted repository, not a symlink.
    Link,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub kind: EntryKind,
    /// Total size of everything inside, for directories.
    pub size: u64,
    pub executable: bool,
    /// Where the content is stored, as `<hash>-<context>`. Files only.
    pub address: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresignedUrl {
    pub url: String,
    /// Unix timestamp in seconds.
    pub expires_at: u64,
}

#[derive(Clone)]
pub struct LoreClient {
    channel: Channel,
    http: reqwest::Client,
    http_url: String,
    public_http_url: String,
}

impl LoreClient {
    /// Connects on first use, so a `lore-server` that is down doesn't stop
    /// LoreVault from starting.
    ///
    /// Download URLs are built on `public_http_url`, for when users can't reach
    /// `lore-server` at the same address LoreVault does. Defaults to `http_url`.
    /// `ca_cert_pem` is trusted in addition to the public roots.
    pub fn new(
        grpc_url: &str,
        http_url: &str,
        public_http_url: Option<&str>,
        ca_cert_pem: Option<&[u8]>,
    ) -> Result<Self> {
        let config_err = |e: &dyn std::error::Error| LoreError::Server(e.to_string());

        let mut endpoint = Endpoint::from_shared(grpc_url.to_string())
            .map_err(|e| config_err(&e))?
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT);
        let mut http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT);

        let mut tls = ClientTlsConfig::new().with_webpki_roots();
        if let Some(pem) = ca_cert_pem {
            tls = tls.ca_certificate(Certificate::from_pem(pem));
            let cert = reqwest::Certificate::from_pem(pem).map_err(|e| config_err(&e))?;
            http = http.add_root_certificate(cert);
        }
        if grpc_url.starts_with("https://") {
            endpoint = endpoint.tls_config(tls).map_err(|e| config_err(&e))?;
        }

        Ok(Self {
            channel: endpoint.connect_lazy(),
            http: http.build().map_err(|e| config_err(&e))?,
            http_url: http_url.trim_end_matches('/').to_string(),
            public_http_url: public_http_url
                .unwrap_or(http_url)
                .trim_end_matches('/')
                .to_string(),
        })
    }

    /// Live branches, sorted by name.
    pub async fn branches(&self, auth: RepoAuth<'_>) -> Result<Vec<Branch>> {
        let mut stream = RevisionServiceClient::new(self.channel.clone())
            .branch_list(request(auth, BranchListRequest::default())?)
            .await?
            .into_inner();

        let mut branches = Vec::new();
        while let Some(message) = stream.message().await? {
            branches.extend(message.branch.map(branch_from_proto));
        }
        branches.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(branches)
    }

    pub async fn branch(&self, auth: RepoAuth<'_>, name: &str) -> Result<Branch> {
        let query = BranchGetRequest {
            query: Some(BranchQuery::Name(name.to_string())),
        };
        RevisionServiceClient::new(self.channel.clone())
            .branch_get(request(auth, query)?)
            .await?
            .into_inner()
            .branch
            .map(branch_from_proto)
            .ok_or(LoreError::NotFound)
    }

    /// The direct children of `path` (empty for the root) at `revision`, a hex
    /// signature. Directories come first, then by name.
    pub async fn list_directory(
        &self,
        auth: RepoAuth<'_>,
        revision: &str,
        path: &str,
    ) -> Result<Vec<Entry>> {
        let signature = hex::decode(revision)
            .ok()
            .filter(|s| s.len() == 32)
            .ok_or_else(|| LoreError::InvalidRequest("invalid revision".into()))?;
        let query = RevisionTreeRequest {
            query: Some(TreeQuery::Signature(signature)),
            path_prefix: Some(path.to_string()).filter(|p| !p.is_empty()),
            max_depth: Some(1),
        };
        let mut stream = ThinClientServiceClient::new(self.channel.clone())
            .revision_tree(request(auth, query)?)
            .await?
            .into_inner();

        let mut entries = Vec::new();
        while let Some(message) = stream.message().await? {
            if let Some(Payload::Node(node)) = message.payload {
                // The directory itself is listed along with its children.
                if node.path != path {
                    entries.push(entry_from_proto(node));
                }
            }
        }
        entries.sort_by_cached_key(|e| {
            (
                e.kind != EntryKind::Directory,
                e.path.to_lowercase(),
                e.path.clone(),
            )
        });
        Ok(entries)
    }

    /// A URL that serves `address` as a download named `filename`, to anyone
    /// who holds it, until it expires.
    ///
    /// `lore-server` only does this for tokens with `is_service_account` set.
    pub async fn presign(
        &self,
        auth: RepoAuth<'_>,
        address: &str,
        filename: &str,
        ttl: Duration,
    ) -> Result<PresignedUrl> {
        #[derive(Serialize)]
        struct Body {
            ttl_seconds: u64,
            content_disposition: String,
        }
        #[derive(Deserialize)]
        struct Reply {
            url_suffix: String,
            expires_at: u64,
        }

        let server_err = |e: reqwest::Error| LoreError::Server(e.to_string());
        let response = self
            .http
            .post(format!(
                "{}/v1/repository/{}/content/{address}/presign",
                self.http_url,
                auth.repo_id.as_simple(),
            ))
            .bearer_auth(auth.token)
            .json(&Body {
                ttl_seconds: ttl.as_secs(),
                content_disposition: attachment(filename),
            })
            .send()
            .await
            .map_err(server_err)?;

        let status = response.status();
        if !status.is_success() {
            // Not mapped to NotFound: the caller has just seen this file listed,
            // and lore-server also answers 404 when presigning is turned off.
            let body = response.text().await.unwrap_or_default();
            return Err(LoreError::Server(format!("presign: {status}: {body}")));
        }
        let reply: Reply = response.json().await.map_err(server_err)?;
        Ok(PresignedUrl {
            url: format!("{}{}", self.public_http_url, reply.url_suffix),
            expires_at: reply.expires_at,
        })
    }
}

fn request<T>(auth: RepoAuth<'_>, message: T) -> Result<Request<T>> {
    let mut request = Request::new(message);
    let bearer = format!("Bearer {}", auth.token)
        .parse()
        .map_err(|_| LoreError::Server("token is not a valid header value".into()))?;
    let repo = MetadataValue::from_bytes(auth.repo_id.as_bytes());
    let metadata = request.metadata_mut();
    metadata.insert("authorization", bearer);
    metadata.insert_bin("lore-partition-bin", repo.clone());
    // The name older lore-servers know it by.
    metadata.insert_bin("urc-repository-id-bin", repo);
    Ok(request)
}

fn branch_from_proto(branch: proto::lore::model::v1::Branch) -> Branch {
    Branch {
        name: branch.name,
        latest: Some(branch.latest)
            .filter(|s| s.iter().any(|b| *b != 0))
            .map(hex::encode),
    }
}

fn entry_from_proto(node: TreeNode) -> Entry {
    let kind = match node.node_type() {
        NodeType::Directory => EntryKind::Directory,
        NodeType::File => EntryKind::File,
        NodeType::Link => EntryKind::Link,
    };
    Entry {
        address: node
            .address
            .filter(|_| kind == EntryKind::File)
            .map(address_to_string),
        kind,
        size: node.size,
        executable: node.mode & FileMode::Executable as u64 != 0,
        path: node.path,
    }
}

fn address_to_string(address: Address) -> String {
    format!(
        "{}-{}",
        hex::encode(address.hash),
        hex::encode(address.context)
    )
}

/// A `Content-Disposition` value (RFC 6266) that survives any file name.
fn attachment(filename: &str) -> String {
    let fallback: String = filename
        .chars()
        .map(|c| match c {
            '"' | '\\' | '%' => '_',
            ' '..='~' => c,
            _ => '_',
        })
        .collect();
    let encoded: String = filename
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'-' | b'_' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_cannot_be_broken_out_of() {
        assert_eq!(
            attachment("hero.uasset"),
            "attachment; filename=\"hero.uasset\"; filename*=UTF-8''hero.uasset"
        );
        assert_eq!(
            attachment("a\"; b\r\né.png"),
            "attachment; filename=\"a_; b___.png\"; filename*=UTF-8''a%22%3B%20b%0D%0A%C3%A9.png"
        );
    }

    #[test]
    fn a_branch_without_pushes_has_no_latest() {
        let branch = |latest| {
            branch_from_proto(proto::lore::model::v1::Branch {
                latest,
                ..Default::default()
            })
        };
        assert_eq!(branch(vec![0; 32]).latest, None);
        assert_eq!(branch(vec![]).latest, None);
        assert_eq!(branch(vec![0xab, 0]).latest.as_deref(), Some("ab00"));
    }
}
