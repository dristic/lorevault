use std::str::FromStr;

use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use lv_core::models::{RepoRole, Visibility};
use lv_storage::{Storage, StorageError};
use lv_storage_sqlite::SqliteStorage;

/// A fresh in-memory database with migrations applied. `max_connections(1)`
/// keeps every acquired connection pointed at the same in-memory database —
/// SQLite otherwise hands out a brand new empty database per connection.
async fn test_storage() -> SqliteStorage {
    let opts = SqliteConnectOptions::from_str("sqlite::memory:").unwrap();
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    sqlx::query("PRAGMA foreign_keys=ON")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();

    SqliteStorage::new(pool)
}

async fn insert_user(storage: &SqliteStorage, username: &str, email: &str) -> Uuid {
    let user_id = Uuid::new_v4();
    let mut tx = storage.begin().await.unwrap();
    tx.insert_user(user_id, username, email).await.unwrap();
    tx.commit().await.unwrap();
    user_id
}

async fn insert_user_with_password(storage: &SqliteStorage, username: &str, email: &str) -> Uuid {
    let user_id = Uuid::new_v4();
    let mut tx = storage.begin().await.unwrap();
    tx.insert_user(user_id, username, email).await.unwrap();
    tx.insert_user_identity(
        Uuid::new_v4(),
        user_id,
        "password",
        &email.to_lowercase(),
        r#"{"hash":"unused"}"#,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    user_id
}

#[tokio::test]
async fn insert_and_fetch_user_by_id_and_username() {
    let storage = test_storage().await;
    let user_id = insert_user(&storage, "alice", "alice@example.com").await;

    let by_id = storage.get_user_by_id(user_id).await.unwrap().unwrap();
    assert_eq!(by_id.username, "alice");
    assert_eq!(by_id.email, "alice@example.com");
    assert!(!by_id.is_admin);

    let by_username = storage
        .get_user_by_username("alice")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_username.id, user_id);
}

#[tokio::test]
async fn missing_user_lookups_return_none() {
    let storage = test_storage().await;
    assert!(storage
        .get_user_by_id(Uuid::new_v4())
        .await
        .unwrap()
        .is_none());
    assert!(storage
        .get_user_by_username("nobody")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn list_users_paginates_by_username_cursor() {
    let storage = test_storage().await;
    insert_user(&storage, "alice", "alice@example.com").await;
    insert_user(&storage, "bob", "bob@example.com").await;
    insert_user(&storage, "carol", "carol@example.com").await;

    let first_page = storage.list_users(2, None).await.unwrap();
    assert_eq!(
        first_page
            .items
            .iter()
            .map(|u| u.username.as_str())
            .collect::<Vec<_>>(),
        vec!["alice", "bob"]
    );
    let cursor = first_page.next_cursor.expect("more rows remain");

    let second_page = storage.list_users(2, Some(&cursor)).await.unwrap();
    assert_eq!(
        second_page
            .items
            .iter()
            .map(|u| u.username.as_str())
            .collect::<Vec<_>>(),
        vec!["carol"]
    );
    assert!(second_page.next_cursor.is_none());
}

#[tokio::test]
async fn count_admins_counts_only_admins() {
    let storage = test_storage().await;
    let alice_id = insert_user(&storage, "alice", "alice@example.com").await;
    insert_user(&storage, "bob", "bob@example.com").await;
    assert_eq!(storage.count_admins().await.unwrap(), 0);

    let mut tx = storage.begin().await.unwrap();
    tx.set_admin_flags(alice_id, true, false).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(storage.count_admins().await.unwrap(), 1);
}

#[tokio::test]
async fn duplicate_username_is_a_unique_violation() {
    let storage = test_storage().await;
    insert_user(&storage, "alice", "alice@example.com").await;

    let mut tx = storage.begin().await.unwrap();
    let err = tx
        .insert_user(Uuid::new_v4(), "alice", "someone-else@example.com")
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        StorageError::UniqueViolation { field: "username" }
    ));
}

#[tokio::test]
async fn duplicate_email_is_a_unique_violation() {
    let storage = test_storage().await;
    insert_user(&storage, "alice", "shared@example.com").await;

    let mut tx = storage.begin().await.unwrap();
    let err = tx
        .insert_user(Uuid::new_v4(), "bob", "shared@example.com")
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        StorageError::UniqueViolation { field: "email" }
    ));
}

#[tokio::test]
async fn dropped_transaction_rolls_back() {
    let storage = test_storage().await;
    let user_id = Uuid::new_v4();
    {
        let mut tx = storage.begin().await.unwrap();
        tx.insert_user(user_id, "alice", "alice@example.com")
            .await
            .unwrap();
        // tx dropped without commit
    }

    assert!(storage.get_user_by_id(user_id).await.unwrap().is_none());
}

#[tokio::test]
async fn user_identity_lookup_by_username_or_email() {
    let storage = test_storage().await;
    let user_id = insert_user_with_password(&storage, "alice", "Alice@Example.com").await;

    let (by_username, _) = storage
        .get_user_identity_by_login("password", "alice")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_username.id, user_id);

    // provider_uid is stored lowercased; login is lowercased before matching it.
    let (by_email, _) = storage
        .get_user_identity_by_login("password", "ALICE@EXAMPLE.COM")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_email.id, user_id);

    assert!(storage
        .get_user_identity_by_login("password", "nobody")
        .await
        .unwrap()
        .is_none());
    assert!(storage
        .get_user_identity_by_login("github", "alice")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn api_token_roundtrip() {
    let storage = test_storage().await;
    let user_id = insert_user(&storage, "alice", "alice@example.com").await;
    let id = Uuid::new_v4();
    let last_used = OffsetDateTime::now_utc();
    let expires_at = last_used + Duration::days(30);

    storage
        .insert_api_token(id, user_id, "ci-token", "hash-abc", Some(expires_at))
        .await
        .unwrap();

    let (found, key) = storage
        .find_api_key_by_hash("hash-abc")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.id, user_id);
    assert_eq!((key.id, key.expires_at), (id, Some(expires_at)));
    storage
        .touch_api_token(user_id, id, last_used)
        .await
        .unwrap();

    assert!(storage
        .find_api_key_by_hash("does-not-exist")
        .await
        .unwrap()
        .is_none());

    let tokens = storage.list_api_tokens(user_id, 50, None).await.unwrap();
    assert_eq!(tokens.items.len(), 1);
    assert_eq!(tokens.items[0].name, "ci-token");
    assert_eq!(tokens.items[0].last_used, Some(last_used));
    assert_eq!(tokens.items[0].expires_at, Some(expires_at));
    assert!(tokens.next_cursor.is_none());

    // Only the token's own user can see or delete it.
    let bob = insert_user(&storage, "bob", "bob@example.com").await;
    assert!(storage.get_api_key(bob, id).await.unwrap().is_none());
    let result = storage.delete_api_token(bob, id).await;
    assert!(matches!(result, Err(StorageError::NotFound)));
    assert!(storage.get_api_key(user_id, id).await.unwrap().is_some());
    storage.delete_api_token(user_id, id).await.unwrap();
    assert!(storage.get_api_key(user_id, id).await.unwrap().is_none());
}

#[tokio::test]
async fn repo_permission_set_get_and_remove() {
    let storage = test_storage().await;
    let owner_id = insert_user(&storage, "alice", "alice@example.com").await;
    let other_id = insert_user(&storage, "bob", "bob@example.com").await;

    let repo_id = Uuid::new_v4();
    let mut tx = storage.begin().await.unwrap();
    tx.insert_repository(repo_id, owner_id, "vault", Visibility::Private)
        .await
        .unwrap();
    tx.insert_repo_permission(repo_id, owner_id, RepoRole::Admin)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(
        storage
            .get_repo_permission(repo_id, owner_id)
            .await
            .unwrap(),
        Some(RepoRole::Admin)
    );
    assert_eq!(
        storage
            .get_repo_permission(repo_id, other_id)
            .await
            .unwrap(),
        None
    );

    // set_repo_permission upserts: grant then change role for the same user.
    storage
        .set_repo_permission(repo_id, other_id, RepoRole::Read)
        .await
        .unwrap();
    assert_eq!(
        storage
            .get_repo_permission(repo_id, other_id)
            .await
            .unwrap(),
        Some(RepoRole::Read)
    );
    storage
        .set_repo_permission(repo_id, other_id, RepoRole::Write)
        .await
        .unwrap();
    assert_eq!(
        storage
            .get_repo_permission(repo_id, other_id)
            .await
            .unwrap(),
        Some(RepoRole::Write)
    );

    storage
        .remove_repo_permission(repo_id, other_id)
        .await
        .unwrap();
    assert_eq!(
        storage
            .get_repo_permission(repo_id, other_id)
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn deleting_repository_cascades_permissions() {
    let storage = test_storage().await;
    let owner_id = insert_user(&storage, "alice", "alice@example.com").await;

    let repo_id = Uuid::new_v4();
    let mut tx = storage.begin().await.unwrap();
    tx.insert_repository(repo_id, owner_id, "vault", Visibility::Private)
        .await
        .unwrap();
    tx.insert_repo_permission(repo_id, owner_id, RepoRole::Admin)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    storage.delete_repository(repo_id).await.unwrap();

    assert!(storage
        .get_repository_by_owner_and_name("alice", "vault")
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        storage
            .get_repo_permission(repo_id, owner_id)
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn list_repositories_for_user_and_for_admin() {
    let storage = test_storage().await;
    let alice_id = insert_user(&storage, "alice", "alice@example.com").await;
    let bob_id = insert_user(&storage, "bob", "bob@example.com").await;

    // Both have a "vault-a", so paging has to look at the owner too.
    for (owner, name, shared_with) in [
        (bob_id, "vault-a", None),
        (bob_id, "vault-b", Some(alice_id)),
        (bob_id, "secret", None),
        (alice_id, "vault-a", Some(bob_id)),
    ] {
        let id = Uuid::new_v4();
        let mut tx = storage.begin().await.unwrap();
        tx.insert_repository(id, owner, name, Visibility::Public)
            .await
            .unwrap();
        tx.insert_repo_permission(id, owner, RepoRole::Admin)
            .await
            .unwrap();
        if let Some(user) = shared_with {
            tx.insert_repo_permission(id, user, RepoRole::Write)
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
    }

    let mut seen = vec![];
    for user in [alice_id, bob_id] {
        let mut cursor = None;
        loop {
            let page = storage
                .list_repositories_for_user(user, 1, cursor.as_deref())
                .await
                .unwrap();
            for r in page.items {
                seen.push((format!("{}/{}", r.owner_username, r.repo.name), r.role));
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
    }
    let expected = [
        ("alice/vault-a", RepoRole::Admin),
        ("bob/vault-b", RepoRole::Write),
        ("alice/vault-a", RepoRole::Write),
        ("bob/secret", RepoRole::Admin),
        ("bob/vault-a", RepoRole::Admin),
        ("bob/vault-b", RepoRole::Admin),
    ];
    assert_eq!(seen, expected.map(|(name, role)| (name.to_string(), role)));

    let all_repos = storage.list_repositories(50, None).await.unwrap();
    assert_eq!(all_repos.items.len(), 4);
    assert!(all_repos
        .items
        .iter()
        .any(|(r, owner)| r.name == "vault-a" && owner == "alice"));
    assert!(all_repos
        .items
        .iter()
        .any(|(r, owner)| r.name == "vault-b" && owner == "bob"));
}

#[tokio::test]
async fn list_repo_members_paginates_by_username() {
    let storage = test_storage().await;
    let bob = insert_user(&storage, "bob", "bob@example.com").await;
    let alice = insert_user(&storage, "alice", "alice@example.com").await;
    insert_user(&storage, "carol", "carol@example.com").await;

    let repo_id = Uuid::new_v4();
    let mut tx = storage.begin().await.unwrap();
    tx.insert_repository(repo_id, bob, "vault", Visibility::Private)
        .await
        .unwrap();
    tx.insert_repo_permission(repo_id, bob, RepoRole::Admin)
        .await
        .unwrap();
    tx.insert_repo_permission(repo_id, alice, RepoRole::Read)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let first = storage.list_repo_members(repo_id, 1, None).await.unwrap();
    assert_eq!(first.items.len(), 1);
    assert_eq!(first.items[0].user_id, alice);
    assert_eq!(first.items[0].role, RepoRole::Read);

    let second = storage
        .list_repo_members(repo_id, 1, first.next_cursor.as_deref())
        .await
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.items[0].username, "bob");
    assert_eq!(second.items[0].role, RepoRole::Admin);
    assert_eq!(second.next_cursor, None);
}

#[tokio::test]
async fn auth_session_lifecycle() {
    let storage = test_storage().await;
    let user_id = insert_user(&storage, "alice", "alice@example.com").await;

    let code = "test-session-code";
    let now = OffsetDateTime::now_utc();
    storage
        .start_auth_session(code, now + Duration::seconds(60))
        .await
        .unwrap();

    let session = storage.get_auth_session(code, now).await.unwrap().unwrap();
    assert_eq!(session.token, None);

    storage
        .complete_auth_session(
            code,
            "jwt-token",
            user_id,
            "alice",
            now + Duration::seconds(60),
        )
        .await
        .unwrap();

    let completed = storage.get_auth_session(code, now).await.unwrap().unwrap();
    assert_eq!(completed.token.as_deref(), Some("jwt-token"));
    assert_eq!(completed.user_id, Some(user_id));

    // A lookup after expiry finds nothing.
    let past_expiry = now + Duration::seconds(120);
    assert!(storage
        .get_auth_session(code, past_expiry)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn revoke_logins_bumps_only_that_users_version() {
    let storage = test_storage().await;
    let alice = insert_user(&storage, "alice", "alice@example.com").await;
    let bob = insert_user(&storage, "bob", "bob@example.com").await;

    for expected in [1, 2] {
        let mut tx = storage.begin().await.unwrap();
        assert_eq!(tx.revoke_logins(alice).await.unwrap(), expected);
        tx.commit().await.unwrap();
    }

    let version = |user: Option<lv_core::models::User>| user.unwrap().session_version;
    assert_eq!(version(storage.get_user_by_id(alice).await.unwrap()), 2);
    assert_eq!(version(storage.get_user_by_id(bob).await.unwrap()), 0);
}

#[tokio::test]
async fn set_admin_flags_updates_both_fields() {
    let storage = test_storage().await;
    let user_id = insert_user(&storage, "alice", "alice@example.com").await;

    let mut tx = storage.begin().await.unwrap();
    tx.set_admin_flags(user_id, true, true).await.unwrap();
    tx.commit().await.unwrap();

    let user = storage.get_user_by_id(user_id).await.unwrap().unwrap();
    assert!(user.is_admin);
    assert!(user.must_change_password);
}
