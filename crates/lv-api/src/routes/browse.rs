//! Browsing a repository's branches and files.
//!
//! Listings are read from lore-server on the caller's behalf. File contents
//! never pass through here: `download` hands out a URL for lore-server itself.

use std::time::Duration;

use axum::{
    extract::{Path, Query, State},
    Json,
};
use uuid::Uuid;

use lv_api_types::browse::{
    BranchList, BranchSummary, DownloadResponse, EntryType, TreeEntry, TreeParams, TreeResponse,
};
use lv_auth::jwt;
use lv_core::models::Repository;
use lv_lore_client::{Entry, EntryKind, LoreClient, RepoAuth};

use crate::{
    error::{ApiError, Result},
    extractors::AuthenticatedUser,
    routes::repos::resolve_repo_for_contents,
    state::AppState,
};

/// Long enough for one request to lore-server, which never sees the token again.
const SERVICE_TOKEN_TTL_SECS: i64 = 60;
/// Covers starting a download, not finishing it.
const DOWNLOAD_URL_TTL: Duration = Duration::from_secs(300);

/// A repository the caller may read, and what's needed to ask lore-server about it.
struct RepoReader<'a> {
    lore: &'a LoreClient,
    repo: Repository,
    token: String,
}

impl<'a> RepoReader<'a> {
    async fn open(
        state: &'a AppState,
        user: Option<AuthenticatedUser>,
        owner: &str,
        repo: &str,
    ) -> Result<Self> {
        let repo = resolve_repo_for_contents(state, user.as_ref(), owner, repo).await?;
        let lore = state.lore.as_ref().ok_or(ApiError::BrowsingDisabled)?;
        let user_id = user.map_or(Uuid::nil(), |u| u.user_id);
        let token = jwt::encode_service(&state.jwt, user_id, repo.id, SERVICE_TOKEN_TTL_SECS)?;
        Ok(Self { lore, repo, token })
    }

    fn auth(&self) -> RepoAuth<'_> {
        RepoAuth {
            repo_id: self.repo.id,
            token: &self.token,
        }
    }

    /// `None` when the branch exists but has no revisions yet.
    async fn revision(&self, params: &TreeParams) -> Result<Option<String>> {
        if let Some(revision) = &params.revision {
            return Ok(Some(revision.clone()));
        }
        let name = params.branch.as_ref().unwrap_or(&self.repo.default_branch);
        Ok(self.lore.branch(self.auth(), name).await?.latest)
    }
}

pub async fn list_branches(
    State(state): State<AppState>,
    user: Option<AuthenticatedUser>,
    Path((owner, repo)): Path<(String, String)>,
) -> Result<Json<BranchList>> {
    let reader = RepoReader::open(&state, user, &owner, &repo).await?;
    let items = reader
        .lore
        .branches(reader.auth())
        .await?
        .into_iter()
        .map(|b| BranchSummary {
            name: b.name,
            latest_revision: b.latest,
        })
        .collect();
    Ok(Json(BranchList { items }))
}

pub async fn get_tree(
    State(state): State<AppState>,
    user: Option<AuthenticatedUser>,
    Path((owner, repo)): Path<(String, String)>,
    Query(params): Query<TreeParams>,
) -> Result<Json<TreeResponse>> {
    let reader = RepoReader::open(&state, user, &owner, &repo).await?;
    let path = params.path.trim_matches('/').to_string();

    let Some(revision) = reader.revision(&params).await? else {
        if !path.is_empty() {
            return Err(ApiError::NotFound);
        }
        return Ok(Json(TreeResponse {
            revision: None,
            path,
            entries: vec![],
        }));
    };

    let entries = reader
        .lore
        .list_directory(reader.auth(), &revision, &path)
        .await?
        .into_iter()
        .map(entry_to_wire)
        .collect();
    Ok(Json(TreeResponse {
        revision: Some(revision),
        path,
        entries,
    }))
}

pub async fn get_download(
    State(state): State<AppState>,
    user: Option<AuthenticatedUser>,
    Path((owner, repo)): Path<(String, String)>,
    Query(params): Query<TreeParams>,
) -> Result<Json<DownloadResponse>> {
    let reader = RepoReader::open(&state, user, &owner, &repo).await?;
    let path = params.path.trim_matches('/');
    let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
    let revision = reader.revision(&params).await?.ok_or(ApiError::NotFound)?;

    let file = reader
        .lore
        .list_directory(reader.auth(), &revision, parent)
        .await?
        .into_iter()
        .find(|e| e.path == path && e.kind == EntryKind::File)
        .ok_or(ApiError::NotFound)?;
    let Some(address) = file.address.filter(|_| file.size > 0) else {
        return Ok(Json(DownloadResponse {
            url: None,
            expires_at: None,
        }));
    };

    let presigned = reader
        .lore
        .presign(reader.auth(), &address, name, DOWNLOAD_URL_TTL)
        .await?;
    Ok(Json(DownloadResponse {
        url: Some(presigned.url),
        expires_at: Some(presigned.expires_at),
    }))
}

fn entry_to_wire(entry: Entry) -> TreeEntry {
    TreeEntry {
        name: entry
            .path
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_string(),
        path: entry.path,
        entry_type: match entry.kind {
            EntryKind::Directory => EntryType::Directory,
            EntryKind::File => EntryType::File,
            EntryKind::Link => EntryType::Link,
        },
        size: entry.size,
        executable: entry.executable,
    }
}
