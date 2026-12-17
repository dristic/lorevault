use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub struct BranchSummary {
    pub name: String,
    /// Signature of the newest revision. `null` before the first push.
    pub latest_revision: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BranchList {
    pub items: Vec<BranchSummary>,
}

/// Query for `GET /api/v1/repos/{owner}/{repo}/tree` and `.../download`.
///
/// `revision` (a signature) wins over `branch`. With neither, the repository's
/// default branch is used.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct TreeParams {
    pub branch: Option<String>,
    pub revision: Option<String>,
    /// Path from the repository root. Empty or missing means the root.
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryType {
    Directory,
    File,
    /// Another repository mounted at this path.
    Link,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TreeEntry {
    pub name: String,
    pub path: String,
    #[serde(rename = "type")]
    pub entry_type: EntryType,
    /// Bytes. For a directory, the total of everything inside it.
    pub size: u64,
    pub executable: bool,
}

/// The direct children of one directory, directories first.
#[derive(Debug, Serialize, Deserialize)]
pub struct TreeResponse {
    /// The revision listed. `null` if the branch has no revisions yet. Pass it
    /// back as `revision` to keep reading the same state.
    pub revision: Option<String>,
    pub path: String,
    pub entries: Vec<TreeEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DownloadResponse {
    /// Serves the file straight from lore-server to anyone who holds the URL,
    /// so treat it as a secret until it expires. `null` for an empty file:
    /// lore-server keeps no content for those, so there is nothing to fetch.
    pub url: Option<String>,
    /// Unix timestamp in seconds. `null` when `url` is.
    pub expires_at: Option<u64>,
}
