use std::str::FromStr;

use async_trait::async_trait;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool};
use sqlx::SqliteConnection;
use time::OffsetDateTime;
use uuid::fmt::Hyphenated;
use uuid::Uuid;

use lv_core::models::{
    ApiKey, ApiTokenSummary, AuthSession, RepoMember, RepoRole, Repository, User, UserRepository,
    Visibility,
};
use lv_core::pagination::{decode_cursor, encode_cursor, Page};
use lv_storage::{Result, Storage, StorageError, StorageTx};

fn cursor_err(_: lv_core::error::CoreError) -> StorageError {
    StorageError::Validation("invalid pagination cursor".into())
}

/// Opens (creating if missing) the SQLite database at `url` and configures it
/// for concurrent access (WAL) and referential integrity.
pub async fn connect(url: &str) -> sqlx::Result<SqlitePool> {
    let opts = SqliteConnectOptions::from_str(url)?.create_if_missing(true);
    if let Some(parent) = opts.get_filename().parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(sqlx::Error::Io)?;
        }
    }

    let pool = SqlitePool::connect_with(opts).await?;
    sqlx::query("PRAGMA journal_mode=WAL")
        .execute(&pool)
        .await?;
    sqlx::query("PRAGMA foreign_keys=ON").execute(&pool).await?;

    Ok(pool)
}

#[derive(Debug)]
struct TxError(&'static str);

impl std::fmt::Display for TxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for TxError {}

/// Maps a raw `sqlx::Error` to a `StorageError`, centralizing the one place
/// that inspects backend-specific constraint-violation messages.
fn map_sqlx_err(e: sqlx::Error) -> StorageError {
    if let sqlx::Error::Database(ref db_err) = e {
        if db_err.is_unique_violation() {
            let msg = db_err.message();
            let field = if msg.contains("users.username") {
                "username"
            } else if msg.contains("users.email") {
                "email"
            } else if msg.contains("user_identities") {
                "provider_uid"
            } else if msg.contains("repositories") {
                "name"
            } else if msg.contains("api_tokens") {
                "token_hash"
            } else {
                "unknown"
            };
            return StorageError::UniqueViolation { field };
        }
        if db_err.is_foreign_key_violation() {
            return StorageError::ForeignKeyViolation;
        }
    }
    StorageError::Backend(Box::new(e))
}

fn row_to_user(
    id: Hyphenated,
    username: String,
    email: String,
    is_admin: bool,
    must_change_password: bool,
    session_version: i64,
    created_at: OffsetDateTime,
) -> User {
    User {
        id: id.into_uuid(),
        username,
        email,
        is_admin,
        must_change_password,
        session_version,
        created_at,
    }
}

#[allow(clippy::too_many_arguments)]
fn row_to_repository(
    id: Hyphenated,
    owner_id: Hyphenated,
    name: String,
    description: Option<String>,
    visibility: Visibility,
    default_branch: String,
    created_at: OffsetDateTime,
) -> Repository {
    Repository {
        id: id.into_uuid(),
        owner_id: owner_id.into_uuid(),
        name,
        description,
        visibility,
        default_branch,
        created_at,
    }
}

pub struct SqliteStorage {
    pool: SqlitePool,
}

impl SqliteStorage {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl Storage for SqliteStorage {
    async fn get_user_by_id(&self, id: Uuid) -> Result<Option<User>> {
        let row: Option<(Hyphenated, String, String, bool, bool, i64, OffsetDateTime)> = sqlx::query_as(
            "SELECT id, username, email, is_admin, must_change_password, session_version, created_at FROM users WHERE id = ?",
        )
        .bind(id.hyphenated())
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        Ok(row.map(
            |(id, username, email, is_admin, must_change_password, session_version, created_at)| {
                row_to_user(
                    id,
                    username,
                    email,
                    is_admin,
                    must_change_password,
                    session_version,
                    created_at,
                )
            },
        ))
    }

    async fn get_user_by_username(&self, username: &str) -> Result<Option<User>> {
        let row: Option<(Hyphenated, String, String, bool, bool, i64, OffsetDateTime)> = sqlx::query_as(
            "SELECT id, username, email, is_admin, must_change_password, session_version, created_at FROM users WHERE username = ?",
        )
        .bind(username)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        Ok(row.map(
            |(id, username, email, is_admin, must_change_password, session_version, created_at)| {
                row_to_user(
                    id,
                    username,
                    email,
                    is_admin,
                    must_change_password,
                    session_version,
                    created_at,
                )
            },
        ))
    }

    async fn list_users(&self, limit: u32, cursor: Option<&str>) -> Result<Page<User>> {
        let after: Option<String> = cursor.map(decode_cursor).transpose().map_err(cursor_err)?;
        let fetch = i64::from(limit) + 1;

        let rows: Vec<(Hyphenated, String, String, bool, bool, i64, OffsetDateTime)> = sqlx::query_as(
            "SELECT id, username, email, is_admin, must_change_password, session_version, created_at FROM users \
             WHERE ?1 IS NULL OR username > ?1 \
             ORDER BY username LIMIT ?2",
        )
        .bind(after)
        .bind(fetch)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        let mut users: Vec<User> = rows
            .into_iter()
            .map(
                |(
                    id,
                    username,
                    email,
                    is_admin,
                    must_change_password,
                    session_version,
                    created_at,
                )| {
                    row_to_user(
                        id,
                        username,
                        email,
                        is_admin,
                        must_change_password,
                        session_version,
                        created_at,
                    )
                },
            )
            .collect();

        let next_cursor = if users.len() > limit as usize {
            users.truncate(limit as usize);
            users.last().map(|u| encode_cursor(&u.username))
        } else {
            None
        };

        Ok(Page {
            items: users,
            next_cursor,
        })
    }

    async fn count_admins(&self) -> Result<i64> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE is_admin = 1")
            .fetch_one(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(count)
    }

    async fn get_user_identity_by_login(
        &self,
        provider: &str,
        login: &str,
    ) -> Result<Option<(User, String)>> {
        let row: Option<(Hyphenated, String, String, bool, bool, i64, OffsetDateTime, String)> = sqlx::query_as(
            r#"SELECT u.id, u.username, u.email, u.is_admin, u.must_change_password, u.session_version, u.created_at, ui.credential_json
               FROM user_identities ui
               JOIN users u ON u.id = ui.user_id
               WHERE ui.provider = ?
                 AND (u.username = ? OR ui.provider_uid = lower(?))"#,
        )
        .bind(provider)
        .bind(login)
        .bind(login)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        Ok(row.map(
            |(
                id,
                username,
                email,
                is_admin,
                must_change_password,
                session_version,
                created_at,
                credential_json,
            )| {
                (
                    row_to_user(
                        id,
                        username,
                        email,
                        is_admin,
                        must_change_password,
                        session_version,
                        created_at,
                    ),
                    credential_json,
                )
            },
        ))
    }

    async fn insert_api_token(
        &self,
        id: Uuid,
        user_id: Uuid,
        name: &str,
        token_hash: &str,
        expires_at: Option<OffsetDateTime>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO api_tokens (id, user_id, name, token_hash, expires_at) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(id.hyphenated())
        .bind(user_id.hyphenated())
        .bind(name)
        .bind(token_hash)
        .bind(expires_at)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn find_api_key_by_hash(&self, token_hash: &str) -> Result<Option<(User, ApiKey)>> {
        let row: Option<(Hyphenated, Hyphenated, Option<OffsetDateTime>)> =
            sqlx::query_as("SELECT user_id, id, expires_at FROM api_tokens WHERE token_hash = ?")
                .bind(token_hash)
                .fetch_optional(&self.pool)
                .await
                .map_err(map_sqlx_err)?;
        let Some((user_id, id, expires_at)) = row else {
            return Ok(None);
        };
        let key = ApiKey {
            id: id.into_uuid(),
            expires_at,
        };
        let user = self.get_user_by_id(user_id.into_uuid()).await?;
        Ok(user.map(|user| (user, key)))
    }

    async fn get_api_key(&self, user_id: Uuid, id: Uuid) -> Result<Option<ApiKey>> {
        let expires_at: Option<Option<OffsetDateTime>> =
            sqlx::query_scalar("SELECT expires_at FROM api_tokens WHERE id = ? AND user_id = ?")
                .bind(id.hyphenated())
                .bind(user_id.hyphenated())
                .fetch_optional(&self.pool)
                .await
                .map_err(map_sqlx_err)?;
        Ok(expires_at.map(|expires_at| ApiKey { id, expires_at }))
    }

    async fn touch_api_token(&self, user_id: Uuid, id: Uuid, now: OffsetDateTime) -> Result<()> {
        sqlx::query("UPDATE api_tokens SET last_used = ? WHERE id = ? AND user_id = ?")
            .bind(now)
            .bind(id.hyphenated())
            .bind(user_id.hyphenated())
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn delete_api_token(&self, user_id: Uuid, id: Uuid) -> Result<()> {
        let result = sqlx::query("DELETE FROM api_tokens WHERE id = ? AND user_id = ?")
            .bind(id.hyphenated())
            .bind(user_id.hyphenated())
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        if result.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    async fn list_api_tokens(
        &self,
        user_id: Uuid,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<Page<ApiTokenSummary>> {
        let after: Option<(OffsetDateTime, Uuid)> =
            cursor.map(decode_cursor).transpose().map_err(cursor_err)?;
        let (after_created_at, after_id) = match after {
            Some((created_at, id)) => (Some(created_at), Some(id.hyphenated())),
            None => (None, None),
        };
        let fetch = i64::from(limit) + 1;

        let rows: Vec<(
            Hyphenated,
            String,
            OffsetDateTime,
            Option<OffsetDateTime>,
            Option<OffsetDateTime>,
        )> = sqlx::query_as(
            "SELECT id, name, created_at, last_used, expires_at FROM api_tokens \
             WHERE user_id = ?1 \
               AND (?2 IS NULL OR created_at < ?2 OR (created_at = ?2 AND id < ?3)) \
             ORDER BY created_at DESC, id DESC LIMIT ?4",
        )
        .bind(user_id.hyphenated())
        .bind(after_created_at)
        .bind(after_id)
        .bind(fetch)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        let mut tokens: Vec<ApiTokenSummary> = rows
            .into_iter()
            .map(
                |(id, name, created_at, last_used, expires_at)| ApiTokenSummary {
                    id: id.into_uuid(),
                    name,
                    created_at,
                    last_used,
                    expires_at,
                },
            )
            .collect();

        let next_cursor = if tokens.len() > limit as usize {
            tokens.truncate(limit as usize);
            tokens.last().map(|t| encode_cursor(&(t.created_at, t.id)))
        } else {
            None
        };

        Ok(Page {
            items: tokens,
            next_cursor,
        })
    }

    async fn get_repository_by_owner_and_name(
        &self,
        owner_username: &str,
        repo_name: &str,
    ) -> Result<Option<Repository>> {
        let row: Option<(Hyphenated, Hyphenated, String, Option<String>, Visibility, String, OffsetDateTime)> =
            sqlx::query_as(
                r#"SELECT r.id, r.owner_id, r.name, r.description, r.visibility, r.default_branch, r.created_at
                   FROM repositories r
                   JOIN users u ON r.owner_id = u.id
                   WHERE u.username = ? AND r.name = ?"#,
            )
            .bind(owner_username)
            .bind(repo_name)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?;

        Ok(row.map(
            |(id, owner_id, name, description, visibility, default_branch, created_at)| {
                Repository {
                    id: id.into_uuid(),
                    owner_id: owner_id.into_uuid(),
                    name,
                    description,
                    visibility,
                    default_branch,
                    created_at,
                }
            },
        ))
    }

    async fn list_repo_members(
        &self,
        repo_id: Uuid,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<Page<RepoMember>> {
        let after: Option<String> = cursor.map(decode_cursor).transpose().map_err(cursor_err)?;
        let fetch = i64::from(limit) + 1;

        let rows: Vec<(Hyphenated, String, RepoRole)> = sqlx::query_as(
            "SELECT u.id, u.username, p.role \
             FROM repo_permissions p JOIN users u ON u.id = p.user_id \
             WHERE p.repo_id = ?1 AND (?2 IS NULL OR u.username > ?2) \
             ORDER BY u.username LIMIT ?3",
        )
        .bind(repo_id.hyphenated())
        .bind(after)
        .bind(fetch)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        let mut items: Vec<RepoMember> = rows
            .into_iter()
            .map(|(user_id, username, role)| RepoMember {
                user_id: user_id.into_uuid(),
                username,
                role,
            })
            .collect();
        let next_cursor = if items.len() > limit as usize {
            items.truncate(limit as usize);
            items.last().map(|m| encode_cursor(&m.username))
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }

    async fn list_repositories_for_user(
        &self,
        user_id: Uuid,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<Page<UserRepository>> {
        let after: Option<(String, String)> =
            cursor.map(decode_cursor).transpose().map_err(cursor_err)?;
        let (after_username, after_name) = after.unzip();
        let fetch = i64::from(limit) + 1;

        let rows: Vec<(
            Hyphenated,
            Hyphenated,
            String,
            Option<String>,
            Visibility,
            String,
            OffsetDateTime,
            String,
            RepoRole,
        )> = sqlx::query_as(
            r#"SELECT r.id, r.owner_id, r.name, r.description, r.visibility, r.default_branch, r.created_at, u.username, p.role
               FROM repo_permissions p
               JOIN repositories r ON r.id = p.repo_id
               JOIN users u ON u.id = r.owner_id
               WHERE p.user_id = ?1
                 AND (?2 IS NULL OR u.username > ?2 OR (u.username = ?2 AND r.name > ?3))
               ORDER BY u.username, r.name LIMIT ?4"#,
        )
        .bind(user_id.hyphenated())
        .bind(after_username)
        .bind(after_name)
        .bind(fetch)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        let mut items: Vec<UserRepository> = rows
            .into_iter()
            .map(
                |(
                    id,
                    owner_id,
                    name,
                    description,
                    visibility,
                    default_branch,
                    created_at,
                    owner_username,
                    role,
                )| UserRepository {
                    repo: row_to_repository(
                        id,
                        owner_id,
                        name,
                        description,
                        visibility,
                        default_branch,
                        created_at,
                    ),
                    owner_username,
                    role,
                },
            )
            .collect();

        let next_cursor = if items.len() > limit as usize {
            items.truncate(limit as usize);
            items
                .last()
                .map(|r| encode_cursor(&(&r.owner_username, &r.repo.name)))
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }

    async fn list_repositories(
        &self,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<Page<(Repository, String)>> {
        let after: Option<(String, String)> =
            cursor.map(decode_cursor).transpose().map_err(cursor_err)?;
        let (after_username, after_name) = match after {
            Some((username, name)) => (Some(username), Some(name)),
            None => (None, None),
        };
        let fetch = i64::from(limit) + 1;

        let rows: Vec<(
            Hyphenated,
            Hyphenated,
            String,
            Option<String>,
            Visibility,
            String,
            OffsetDateTime,
            String,
        )> = sqlx::query_as(
            r#"SELECT r.id, r.owner_id, r.name, r.description, r.visibility, r.default_branch, r.created_at, u.username
               FROM repositories r
               JOIN users u ON r.owner_id = u.id
               WHERE ?1 IS NULL OR u.username > ?1 OR (u.username = ?1 AND r.name > ?2)
               ORDER BY u.username, r.name LIMIT ?3"#,
        )
        .bind(after_username)
        .bind(after_name)
        .bind(fetch)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        let mut repos: Vec<(Repository, String)> = rows
            .into_iter()
            .map(
                |(
                    id,
                    owner_id,
                    name,
                    description,
                    visibility,
                    default_branch,
                    created_at,
                    owner_username,
                )| {
                    (
                        row_to_repository(
                            id,
                            owner_id,
                            name,
                            description,
                            visibility,
                            default_branch,
                            created_at,
                        ),
                        owner_username,
                    )
                },
            )
            .collect();

        let next_cursor = if repos.len() > limit as usize {
            repos.truncate(limit as usize);
            repos
                .last()
                .map(|(r, owner_username)| encode_cursor(&(owner_username.clone(), r.name.clone())))
        } else {
            None
        };

        Ok(Page {
            items: repos,
            next_cursor,
        })
    }

    async fn get_repo_permission(&self, repo_id: Uuid, user_id: Uuid) -> Result<Option<RepoRole>> {
        let role: Option<RepoRole> = sqlx::query_scalar(
            "SELECT role FROM repo_permissions WHERE repo_id = ? AND user_id = ?",
        )
        .bind(repo_id.hyphenated())
        .bind(user_id.hyphenated())
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(role)
    }

    async fn list_repo_permissions_for_user(
        &self,
        user_id: Uuid,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<Page<(Uuid, RepoRole)>> {
        let after: Option<Uuid> = cursor.map(decode_cursor).transpose().map_err(cursor_err)?;
        let fetch = i64::from(limit) + 1;

        let rows: Vec<(Hyphenated, RepoRole)> = sqlx::query_as(
            "SELECT repo_id, role FROM repo_permissions \
             WHERE user_id = ?1 AND (?2 IS NULL OR repo_id > ?2) \
             ORDER BY repo_id LIMIT ?3",
        )
        .bind(user_id.hyphenated())
        .bind(after.map(Uuid::hyphenated))
        .bind(fetch)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        let mut items: Vec<(Uuid, RepoRole)> = rows
            .into_iter()
            .map(|(id, role)| (id.into_uuid(), role))
            .collect();
        let next_cursor = if items.len() > limit as usize {
            items.truncate(limit as usize);
            items.last().map(|(id, _)| encode_cursor(id))
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }

    async fn set_repo_permission(
        &self,
        repo_id: Uuid,
        user_id: Uuid,
        role: RepoRole,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO repo_permissions (repo_id, user_id, role) VALUES (?, ?, ?) \
             ON CONFLICT (repo_id, user_id) DO UPDATE SET role = excluded.role",
        )
        .bind(repo_id.hyphenated())
        .bind(user_id.hyphenated())
        .bind(role)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn remove_repo_permission(&self, repo_id: Uuid, user_id: Uuid) -> Result<()> {
        sqlx::query("DELETE FROM repo_permissions WHERE repo_id = ? AND user_id = ?")
            .bind(repo_id.hyphenated())
            .bind(user_id.hyphenated())
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn delete_repository(&self, id: Uuid) -> Result<()> {
        sqlx::query("DELETE FROM repositories WHERE id = ?")
            .bind(id.hyphenated())
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn start_auth_session(&self, code: &str, expires_at: OffsetDateTime) -> Result<()> {
        sqlx::query("INSERT INTO auth_sessions (code, expires_at) VALUES (?, ?)")
            .bind(code)
            .bind(expires_at.unix_timestamp())
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn get_auth_session(
        &self,
        code: &str,
        now: OffsetDateTime,
    ) -> Result<Option<AuthSession>> {
        use lv_core::models::AuthSessionState;

        let row: Option<(
            String,
            AuthSessionState,
            Option<String>,
            Option<Hyphenated>,
            Option<String>,
            i64,
        )> = sqlx::query_as(
            "SELECT code, state, token, user_id, username, expires_at \
                 FROM auth_sessions WHERE code = ? AND expires_at > ?",
        )
        .bind(code)
        .bind(now.unix_timestamp())
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        row.map(|(code, state, token, user_id, username, expires_at)| {
            Ok(AuthSession {
                code,
                state,
                token,
                user_id: user_id.map(Hyphenated::into_uuid),
                username,
                expires_at: OffsetDateTime::from_unix_timestamp(expires_at)
                    .map_err(|e| StorageError::Backend(Box::new(e)))?,
            })
        })
        .transpose()
    }

    async fn complete_auth_session(
        &self,
        code: &str,
        token: &str,
        user_id: Uuid,
        username: &str,
        expires_at: OffsetDateTime,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE auth_sessions SET state = 'complete', token = ?, user_id = ?, username = ?, expires_at = ? \
             WHERE code = ?",
        )
        .bind(token)
        .bind(user_id.hyphenated())
        .bind(username)
        .bind(expires_at.unix_timestamp())
        .bind(code)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn ping(&self) -> Result<()> {
        // Reads a table, since `SELECT 1` alone never touches the file.
        sqlx::query("SELECT 1 FROM users LIMIT 1")
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn begin(&self) -> Result<Box<dyn StorageTx>> {
        let tx = self.pool.begin().await.map_err(map_sqlx_err)?;
        Ok(Box::new(SqliteStorageTx { tx: Some(tx) }))
    }
}

struct SqliteStorageTx {
    tx: Option<sqlx::Transaction<'static, sqlx::Sqlite>>,
}

impl SqliteStorageTx {
    fn conn(&mut self) -> Result<&mut SqliteConnection> {
        self.tx.as_deref_mut().ok_or_else(|| {
            StorageError::Backend(Box::new(TxError("transaction already committed")))
        })
    }
}

#[async_trait]
impl StorageTx for SqliteStorageTx {
    async fn insert_user(&mut self, id: Uuid, username: &str, email: &str) -> Result<()> {
        let conn = self.conn()?;
        sqlx::query("INSERT INTO users (id, username, email) VALUES (?, ?, ?)")
            .bind(id.hyphenated())
            .bind(username)
            .bind(email)
            .execute(conn)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn insert_user_identity(
        &mut self,
        id: Uuid,
        user_id: Uuid,
        provider: &str,
        provider_uid: &str,
        credential_json: &str,
    ) -> Result<()> {
        let conn = self.conn()?;
        sqlx::query(
            "INSERT INTO user_identities (id, user_id, provider, provider_uid, credential_json) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(id.hyphenated())
        .bind(user_id.hyphenated())
        .bind(provider)
        .bind(provider_uid)
        .bind(credential_json)
        .execute(conn)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn insert_repository(
        &mut self,
        id: Uuid,
        owner_id: Uuid,
        name: &str,
        visibility: Visibility,
    ) -> Result<()> {
        let conn = self.conn()?;
        sqlx::query(
            "INSERT INTO repositories (id, owner_id, name, visibility, default_branch) \
             VALUES (?, ?, ?, ?, 'main')",
        )
        .bind(id.hyphenated())
        .bind(owner_id.hyphenated())
        .bind(name)
        .bind(visibility)
        .execute(conn)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn insert_repo_permission(
        &mut self,
        repo_id: Uuid,
        user_id: Uuid,
        role: RepoRole,
    ) -> Result<()> {
        let conn = self.conn()?;
        sqlx::query("INSERT INTO repo_permissions (repo_id, user_id, role) VALUES (?, ?, ?)")
            .bind(repo_id.hyphenated())
            .bind(user_id.hyphenated())
            .bind(role)
            .execute(conn)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn update_user_credential(
        &mut self,
        user_id: Uuid,
        provider: &str,
        credential_json: &str,
    ) -> Result<()> {
        let conn = self.conn()?;
        sqlx::query(
            "UPDATE user_identities SET credential_json = ? WHERE user_id = ? AND provider = ?",
        )
        .bind(credential_json)
        .bind(user_id.hyphenated())
        .bind(provider)
        .execute(conn)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn set_admin_flags(
        &mut self,
        user_id: Uuid,
        is_admin: bool,
        must_change_password: bool,
    ) -> Result<()> {
        let conn = self.conn()?;
        sqlx::query("UPDATE users SET is_admin = ?, must_change_password = ? WHERE id = ?")
            .bind(is_admin)
            .bind(must_change_password)
            .bind(user_id.hyphenated())
            .execute(conn)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn revoke_logins(&mut self, user_id: Uuid) -> Result<i64> {
        let conn = self.conn()?;
        sqlx::query_scalar(
            "UPDATE users SET session_version = session_version + 1 WHERE id = ? \
             RETURNING session_version",
        )
        .bind(user_id.hyphenated())
        .fetch_one(conn)
        .await
        .map_err(map_sqlx_err)
    }

    async fn delete_api_tokens(&mut self, user_id: Uuid) -> Result<()> {
        let conn = self.conn()?;
        sqlx::query("DELETE FROM api_tokens WHERE user_id = ?")
            .bind(user_id.hyphenated())
            .execute(conn)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn commit(&mut self) -> Result<()> {
        let tx = self.tx.take().ok_or_else(|| {
            StorageError::Backend(Box::new(TxError("transaction already committed")))
        })?;
        tx.commit().await.map_err(map_sqlx_err)?;
        Ok(())
    }
}
