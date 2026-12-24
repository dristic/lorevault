//! The browse endpoints against a fake lore-server, which records the tokens it
//! is sent.

use std::net::SocketAddr;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use axum::body::{to_bytes, Body};
use axum::http::{HeaderMap, Request as HttpRequest, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tokio_stream::Stream;
use tonic::{Request, Response, Status};
use tower::ServiceExt;
use uuid::Uuid;

use lv_api::config::{
    AdminConfig, AuthConfig, DatabaseConfig, LoreServerConfig, ServerConfig, Settings,
};
use lv_api::{routes, state::AppState};
use lv_auth::jwt::{self, Claims, JwtConfig};
use lv_auth::providers::password::PasswordProvider;
use lv_auth::session;
use lv_core::models::{RepoRole, Visibility};
use lv_lore_client::proto::lore::model::v1::{Address, Branch};
use lv_lore_client::proto::lore::revision::v1::branch_get_request::Query as BranchQuery;
use lv_lore_client::proto::lore::revision::v1::revision_service_server::{
    RevisionService, RevisionServiceServer,
};
use lv_lore_client::proto::lore::revision::v1::*;
use lv_lore_client::proto::lore::thin_client::v1::revision_tree_response::Payload;
use lv_lore_client::proto::lore::thin_client::v1::thin_client_service_server::{
    ThinClientService, ThinClientServiceServer,
};
use lv_lore_client::proto::lore::thin_client::v1::*;
use lv_storage::Storage;
use lv_storage_sqlite::SqliteStorage;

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

type BoxStream<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

/// Serves one repo: `main` holds `art/hero.png`, `README.md` and `empty.txt`, `empty` has
/// never been pushed to.
#[derive(Clone, Default)]
struct FakeLore {
    tokens: Arc<Mutex<Vec<String>>>,
    repos: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl FakeLore {
    fn record<T>(&self, request: &Request<T>) {
        let header = request.metadata().get("authorization").unwrap();
        let token = header.to_str().unwrap().strip_prefix("Bearer ").unwrap();
        self.tokens.lock().unwrap().push(token.to_string());
        let repo = request.metadata().get_bin("lore-partition-bin").unwrap();
        let repo = repo.to_bytes().unwrap().to_vec();
        self.repos.lock().unwrap().push(repo);
    }
}

fn branch(name: &str, latest: u8) -> Branch {
    Branch {
        name: name.into(),
        latest: vec![latest; 32],
        ..Default::default()
    }
}

fn node(path: &str, node_type: NodeType, size: u64) -> TreeNode {
    TreeNode {
        path: path.into(),
        node_type: node_type as i32,
        address: Some(Address {
            hash: vec![0xaa; 32],
            context: vec![0xbb; 16],
        }),
        size,
        ..Default::default()
    }
}

#[tonic::async_trait]
impl RevisionService for FakeLore {
    type BranchListStream = BoxStream<BranchListResponse>;

    async fn branch_list(
        &self,
        request: Request<BranchListRequest>,
    ) -> Result<Response<Self::BranchListStream>, Status> {
        self.record(&request);
        let branches = [branch("main", 7), branch("empty", 0)];
        Ok(Response::new(Box::pin(tokio_stream::iter(
            branches.map(|b| Ok(BranchListResponse { branch: Some(b) })),
        ))))
    }

    async fn branch_get(
        &self,
        request: Request<BranchGetRequest>,
    ) -> Result<Response<BranchGetResponse>, Status> {
        self.record(&request);
        let branch = match request.into_inner().query {
            Some(BranchQuery::Name(n)) if n == "main" => branch("main", 7),
            Some(BranchQuery::Name(n)) if n == "empty" => branch("empty", 0),
            _ => return Err(Status::not_found("no such branch")),
        };
        Ok(Response::new(BranchGetResponse {
            branch: Some(branch),
        }))
    }

    async fn branch_create(
        &self,
        _: Request<BranchCreateRequest>,
    ) -> Result<Response<BranchCreateResponse>, Status> {
        unimplemented!()
    }
    async fn branch_delete(
        &self,
        _: Request<BranchDeleteRequest>,
    ) -> Result<Response<BranchDeleteResponse>, Status> {
        unimplemented!()
    }
    async fn branch_push(
        &self,
        _: Request<BranchPushRequest>,
    ) -> Result<Response<BranchPushResponse>, Status> {
        unimplemented!()
    }
    async fn branch_metadata_get(
        &self,
        _: Request<BranchMetadataGetRequest>,
    ) -> Result<Response<BranchMetadataGetResponse>, Status> {
        unimplemented!()
    }
    async fn branch_metadata_set(
        &self,
        _: Request<BranchMetadataSetRequest>,
    ) -> Result<Response<BranchMetadataSetResponse>, Status> {
        unimplemented!()
    }
    async fn revision_list(
        &self,
        _: Request<RevisionListRequest>,
    ) -> Result<Response<RevisionListResponse>, Status> {
        unimplemented!()
    }
}

#[tonic::async_trait]
impl ThinClientService for FakeLore {
    type ContentDiffStream = BoxStream<ContentDiffResponse>;
    type RevisionDiffStream = BoxStream<RevisionDiffResponse>;
    type RevisionTreeStream = BoxStream<RevisionTreeResponse>;

    async fn revision_tree(
        &self,
        request: Request<RevisionTreeRequest>,
    ) -> Result<Response<Self::RevisionTreeStream>, Status> {
        self.record(&request);
        let nodes = match request.into_inner().path_prefix.as_deref() {
            None => vec![
                node("README.md", NodeType::File, 5),
                node("empty.txt", NodeType::File, 0),
                node("art", NodeType::Directory, 1000),
            ],
            Some("art") => vec![
                node("art", NodeType::Directory, 1000),
                node("art/hero.png", NodeType::File, 1000),
            ],
            Some(_) => return Err(Status::not_found("no such path")),
        };
        let header = Payload::Header(RevisionTreeHeader::default());
        let payloads: Vec<_> = std::iter::once(header)
            .chain(nodes.into_iter().map(Payload::Node))
            .map(|p| Ok(RevisionTreeResponse { payload: Some(p) }))
            .collect();
        Ok(Response::new(Box::pin(tokio_stream::iter(payloads))))
    }

    async fn content_diff(
        &self,
        _: Request<ContentDiffRequest>,
    ) -> Result<Response<Self::ContentDiffStream>, Status> {
        unimplemented!()
    }
    async fn revision_info(
        &self,
        _: Request<RevisionInfoRequest>,
    ) -> Result<Response<RevisionInfoResponse>, Status> {
        unimplemented!()
    }
    async fn revision_diff(
        &self,
        _: Request<RevisionDiffRequest>,
    ) -> Result<Response<Self::RevisionDiffStream>, Status> {
        unimplemented!()
    }
}

struct Fixture {
    app: Router,
    lore: FakeLore,
    jwt: Arc<JwtConfig>,
    storage: Arc<dyn Storage>,
    http_addr: SocketAddr,
    repo_id: Uuid,
    alice: Uuid,
    mallory: Uuid,
    /// An instance admin with no role on the repo.
    root: Uuid,
}

/// alice owns the private repo `alice/game`; mallory has no role on it.
async fn fixture() -> Fixture {
    fixture_with(None).await
}

async fn fixture_with(public_http_url: Option<&str>) -> Fixture {
    let lore = FakeLore::default();

    let grpc = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let grpc_addr = grpc.local_addr().unwrap();
    tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(RevisionServiceServer::new(lore.clone()))
            .add_service(ThinClientServiceServer::new(lore.clone()))
            .serve_with_incoming(TcpListenerStream::new(grpc)),
    );

    let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = http.local_addr().unwrap();
    let recorder = lore.clone();
    let presign = Router::new().route(
        "/v1/repository/{repo}/content/{address}/presign",
        post(
            move |uri: axum::http::Uri, headers: HeaderMap, Json(body): Json<Value>| async move {
                let token = headers["authorization"].to_str().unwrap()[7..].to_string();
                recorder.tokens.lock().unwrap().push(token);
                let disposition = body["content_disposition"].as_str().unwrap().to_string();
                Json(json!({
                    "url_suffix": format!("{uri}?{disposition}"),
                    "expires_at": 123,
                }))
            },
        ),
    );
    tokio::spawn(async move { axum::serve(http, presign).await.unwrap() });

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::from_str("sqlite::memory:").unwrap())
        .await
        .unwrap();
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(pool));

    let [alice, mallory, root, repo_id] = std::array::from_fn(|_| Uuid::new_v4());
    let mut tx = storage.begin().await.unwrap();
    for (id, name) in [(alice, "alice"), (mallory, "mallory"), (root, "root")] {
        let email = format!("{name}@example.com");
        tx.insert_user(id, name, &email).await.unwrap();
    }
    tx.set_admin_flags(root, true, false).await.unwrap();
    tx.insert_repository(repo_id, alice, "game", Visibility::Private)
        .await
        .unwrap();
    tx.insert_repo_permission(repo_id, alice, RepoRole::Admin)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let jwt = Arc::new(
        JwtConfig::from_rsa_pem(
            "lorevault.test".into(),
            vec!["lorevault.test".into()],
            TEST_PRIVATE_KEY_PEM.as_bytes(),
            3600,
            3600,
        )
        .unwrap(),
    );
    let settings = Settings {
        admin: AdminConfig {
            open_user_creation: false,
            admin_user: String::new(),
            admin_email: String::new(),
            admin_password: String::new(),
        },
        server: ServerConfig {
            bind: String::new(),
            grpc_bind: String::new(),
            public_url: String::new(),
            web_url: String::new(),
            tls_cert: None,
            tls_key: None,
            trusted_proxies: String::new(),
        },
        database: DatabaseConfig { url: String::new() },
        auth: AuthConfig {
            jwt_issuer: String::new(),
            jwt_private_key_pem: String::new(),
            jwt_ttl_secs: 3600,
            jwt_repo_ttl_secs: 3600,
            jwt_extra_audience: vec![],
        },
        lore_server: Some(LoreServerConfig {
            grpc_url: format!("http://{grpc_addr}"),
            http_url: format!("http://{http_addr}/"),
            public_http_url: public_http_url.map(str::to_string),
            ca_cert: None,
        }),
    };
    let auth = Arc::new(PasswordProvider::new(storage.clone()));
    let state = AppState::new(settings, storage.clone(), auth, jwt.clone()).unwrap();

    Fixture {
        app: routes::router(state),
        lore,
        jwt,
        http_addr,
        repo_id,
        alice,
        mallory,
        root,
        storage,
    }
}

impl Fixture {
    async fn get(&self, user: Option<Uuid>, path: &str) -> (StatusCode, Value) {
        self.get_api(user, &format!("/repos/alice/game{path}"))
            .await
    }

    async fn get_api(&self, user: Option<Uuid>, path: &str) -> (StatusCode, Value) {
        let mut request = HttpRequest::get(format!("/api/v1{path}"));
        if let Some(user) = user {
            let token = jwt::encode(&self.jwt, user, "someone", 0).unwrap();
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let request = request.body(Body::empty()).unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    async fn post_api(&self, token: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let request = HttpRequest::post(format!("/api/v1{path}"))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    async fn login(&self, password: &str) -> String {
        let body = json!({"login": "carol", "password": password});
        let (status, body) = self.post_api("", "/auth/login", body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["token"].as_str().unwrap().to_string()
    }

    /// Whether the API still accepts a login token.
    async fn signed_in(&self, token: &str) -> bool {
        let request = HttpRequest::get("/api/v1/users/me")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        self.app.clone().oneshot(request).await.unwrap().status() == StatusCode::OK
    }

    fn claims_seen(&self) -> Vec<Claims> {
        let tokens = self.lore.tokens.lock().unwrap();
        tokens
            .iter()
            .map(|t| jwt::decode(&self.jwt, t).unwrap())
            .collect()
    }
}

#[tokio::test]
async fn owner_can_list_branches_and_directories() {
    let f = fixture().await;

    let (status, body) = f.get(Some(f.alice), "/branches").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"items": [
            {"name": "empty", "latest_revision": null},
            {"name": "main", "latest_revision": "07".repeat(32)},
        ]})
    );

    // No branch given, so this is the repo's default one.
    let (status, body) = f.get(Some(f.alice), "/tree").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["revision"], "07".repeat(32));
    assert_eq!(
        body["entries"],
        json!([
            {"name": "art", "path": "art", "type": "directory", "size": 1000, "executable": false},
            {"name": "empty.txt", "path": "empty.txt", "type": "file", "size": 0, "executable": false},
            {"name": "README.md", "path": "README.md", "type": "file", "size": 5, "executable": false},
        ])
    );

    let (_, body) = f.get(Some(f.alice), "/tree?branch=main&path=/art/").await;
    assert_eq!(body["path"], "art");
    assert_eq!(body["entries"].as_array().unwrap().len(), 1);
    assert_eq!(body["entries"][0]["name"], "hero.png");
}

#[tokio::test]
async fn a_branch_without_pushes_is_an_empty_directory() {
    let f = fixture().await;
    let (status, body) = f.get(Some(f.alice), "/tree?branch=empty").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"revision": null, "path": "", "entries": []}));

    let (status, _) = f.get(Some(f.alice), "/tree?branch=empty&path=art").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn download_points_the_caller_at_lore_server() {
    let f = fixture().await;
    let (status, body) = f.get(Some(f.alice), "/download?path=art/hero.png").await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let url = body["url"].as_str().unwrap();
    let expected = format!(
        "http://{}/v1/repository/{}/content/{}-{}/presign?attachment; filename=\"hero.png\"",
        f.http_addr,
        f.repo_id.as_simple(),
        "aa".repeat(32),
        "bb".repeat(16),
    );
    assert!(url.starts_with(&expected), "{url}");

    let (status, body) = f.get(Some(f.alice), "/download?path=empty.txt").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"url": null, "expires_at": null}));

    for missing in ["/download?path=art", "/download?path=nope.txt", "/download"] {
        let (status, _) = f.get(Some(f.alice), missing).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    }
}

#[tokio::test]
async fn lore_server_gets_a_short_lived_read_token_for_one_repo() {
    let f = fixture().await;
    f.get(Some(f.alice), "/download?path=art/hero.png").await;

    let claims = f.claims_seen();
    assert!(claims.len() >= 3, "branch, tree and presign calls");
    for c in claims {
        assert_eq!(c.sub, f.alice);
        assert!(c.is_service_account);
        assert!(c.exp - c.iat <= 60);
        assert_eq!(c.resources.len(), 1);
        assert_eq!(
            c.resources[0].resource_id,
            format!("urc-{}", f.repo_id.as_simple())
        );
        assert_eq!(c.resources[0].permission, ["read"]);
    }
    for repo in f.lore.repos.lock().unwrap().iter() {
        assert_eq!(repo, f.repo_id.as_bytes());
    }
}

#[tokio::test]
async fn private_repos_look_missing_to_everyone_else() {
    let f = fixture().await;
    for user in [None, Some(f.mallory)] {
        for path in ["/branches", "/tree", "/download?path=README.md"] {
            let (status, _) = f.get(user, path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
    }
    assert!(f.claims_seen().is_empty(), "lore-server must not be asked");
}

#[tokio::test]
async fn shared_repos_are_listed_and_so_are_their_users() {
    let f = fixture().await;

    let (status, body) = f.get_api(Some(f.mallory), "/users/me/repos").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["items"], json!([]));
    let (status, _) = f.get(None, "/users").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = f.get(Some(f.mallory), "/users").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = f.get(Some(f.root), "/users").await;
    assert_eq!(status, StatusCode::OK);

    f.storage
        .set_repo_permission(f.repo_id, f.mallory, RepoRole::Write)
        .await
        .unwrap();

    for (user, role) in [(f.alice, "admin"), (f.mallory, "write")] {
        let (_, body) = f.get_api(Some(user), "/users/me/repos").await;
        assert_eq!(body["items"].as_array().unwrap().len(), 1);
        assert_eq!(body["items"][0]["owner"], "alice");
        assert_eq!(body["items"][0]["name"], "game");
        assert_eq!(body["items"][0]["role"], role);

        let (status, body) = f.get(Some(user), "/users").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["items"],
            json!([
                {"id": f.alice, "username": "alice", "role": "admin"},
                {"id": f.mallory, "username": "mallory", "role": "write"},
            ])
        );
    }
}

#[tokio::test]
async fn a_new_password_signs_out_every_other_device() {
    let f = fixture().await;
    PasswordProvider::new(f.storage.clone())
        .register_with_password("carol", "carol@example.com", "first-password")
        .await
        .unwrap();
    let (laptop, phone) = (
        f.login("first-password").await,
        f.login("first-password").await,
    );

    // Getting it wrong changes nothing.
    let wrong = json!({"current_password": "nope-nope-nope", "new_password": "second-password"});
    let (status, _) = f.post_api(&laptop, "/auth/password", wrong).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(f.signed_in(&laptop).await && f.signed_in(&phone).await);

    let change = json!({"current_password": "first-password", "new_password": "second-password"});
    let (status, body) = f.post_api(&laptop, "/auth/password", change).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let laptop_after = body["token"].as_str().unwrap();
    assert!(!f.signed_in(&phone).await);
    assert!(!f.signed_in(&laptop).await);
    assert!(f.signed_in(laptop_after).await);
    let relogin = f.login("second-password").await;
    assert!(f.signed_in(&relogin).await);

    let admin = jwt::encode(&f.jwt, f.root, "root", 0).unwrap();
    let reset = json!({"username": "carol", "new_password": "third-password"});
    let (status, _) = f.post_api(&admin, "/auth/password/reset", reset).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!f.signed_in(laptop_after).await);
    assert!(!f.signed_in(&relogin).await);
    assert!(f.signed_in(&admin).await);

    // The new password only lets them choose their own.
    let temporary = f.login("third-password").await;
    assert!(!f.signed_in(&temporary).await);
    let (status, body) = f
        .post_api(&temporary, "/auth/tokens", json!({"name": "x"}))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "password_change_required");
    let change = |new: &str| json!({"current_password": "third-password", "new_password": new});
    let (status, _) = f
        .post_api(&temporary, "/auth/password", change("third-password"))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = f
        .post_api(&temporary, "/auth/password", change("fourth-password"))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(f.signed_in(body["token"].as_str().unwrap()).await);
}

#[tokio::test]
async fn bad_input_is_the_callers_fault() {
    let f = fixture().await;
    let (status, _) = f.get(Some(f.alice), "/tree?branch=nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = f.get(Some(f.alice), "/tree?path=nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = f.get(Some(f.alice), "/tree?revision=xyz").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn instance_admins_need_a_role_to_see_contents() {
    let f = fixture().await;
    let (status, body) = f.get(Some(f.root), "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for path in ["/branches", "/tree", "/download?path=README.md"] {
        let (status, _) = f.get(Some(f.root), path).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    assert!(f.claims_seen().is_empty(), "lore-server must not be asked");

    f.storage
        .set_repo_permission(f.repo_id, f.root, RepoRole::Read)
        .await
        .unwrap();
    let (status, _) = f.get(Some(f.root), "/tree").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn download_links_use_the_public_address() {
    // Nothing answers at this address, so getting a link at all shows that
    // LoreVault asked for it at `http_url`.
    let f = fixture_with(Some("https://vcs.example.com:41339/")).await;
    let (status, body) = f.get(Some(f.alice), "/download?path=README.md").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let url = body["url"].as_str().unwrap();
    assert!(
        url.starts_with("https://vcs.example.com:41339/v1/repository/"),
        "{url}"
    );
}

#[tokio::test]
async fn repo_tokens_are_not_logins() {
    let f = fixture().await;
    let grant = vec![(f.repo_id, vec!["read".to_string()])];
    let login = jwt::encode(&f.jwt, f.alice, "alice", 0).unwrap();
    let claims = jwt::decode(&f.jwt, &login).unwrap();
    for token in [
        jwt::encode_scoped(&f.jwt, &claims, grant).unwrap(),
        jwt::encode_scoped(&f.jwt, &claims, vec![]).unwrap(),
        jwt::encode_service(&f.jwt, f.alice, f.repo_id, 60).unwrap(),
    ] {
        assert!(!f.signed_in(&token).await);
        let (status, _) = f
            .post_api(&token, "/auth/tokens", json!({"name": "x"}))
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    assert!(f.signed_in(&login).await);
}

#[tokio::test]
async fn login_page_escapes_the_session() {
    let f = fixture().await;
    let request = HttpRequest::get("/login?session=%22%3E%3Cscript%3Ealert(1)%3C/script%3E")
        .body(Body::empty())
        .unwrap();
    let response = f.app.clone().oneshot(request).await.unwrap();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let html = String::from_utf8(body.to_vec()).unwrap();
    assert!(!html.contains("<script>"), "{html}");
    assert!(html.contains("&quot;&gt;&lt;script&gt;"), "{html}");
}

#[tokio::test]
async fn api_tokens_can_expire_and_be_revoked() {
    let f = fixture().await;
    PasswordProvider::new(f.storage.clone())
        .register_with_password("carol", "carol@example.com", "first-password")
        .await
        .unwrap();
    let login = f.login("first-password").await;
    let create = async |token: &str, body: Value| f.post_api(token, "/auth/tokens", body).await;
    let list = async |token: &str| {
        let request = HttpRequest::get("/api/v1/users/me/tokens")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let response = f.app.clone().oneshot(request).await.unwrap();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        body["items"].as_array().unwrap().clone()
    };
    let revoke = async |token: &str, id: &Value| {
        let id = id.as_str().unwrap();
        let request = HttpRequest::delete(format!("/api/v1/users/me/tokens/{id}"))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        f.app.clone().oneshot(request).await.unwrap().status()
    };
    let sign_in = async |raw: &Value| {
        session::sign_in_with_api_key(&*f.storage, &f.jwt, raw.as_str().unwrap()).await
    };

    for days in [0, 3651] {
        let (status, _) = create(&login, json!({"name": "x", "expires_in_days": days})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, ci) = create(&login, json!({"name": "ci", "expires_in_days": 30})).await;
    assert_eq!(status, StatusCode::OK, "{ci}");
    assert!(!ci["expires_at"].is_null());

    let (ci_login, _) = sign_in(&ci["token"]).await.unwrap();
    assert!(f.signed_in(&ci_login).await);
    let tokens = list(&login).await;
    assert_eq!(tokens.len(), 1);
    assert!(!tokens[0]["last_used"].is_null() && !tokens[0]["expires_at"].is_null());

    // A leaked token can't be used to make another.
    let (status, _) = create(&ci_login, json!({"name": "sneaky"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let mallory = jwt::encode(&f.jwt, f.mallory, "mallory", 0).unwrap();
    let id = &tokens[0]["id"];
    assert_eq!(revoke(&mallory, id).await, StatusCode::NOT_FOUND);
    assert_eq!(revoke(&login, id).await, StatusCode::NO_CONTENT);
    assert_eq!(revoke(&login, id).await, StatusCode::NOT_FOUND);
    assert!(sign_in(&ci["token"]).await.is_err());
    assert!(!f.signed_in(&ci_login).await);
    assert!(f.signed_in(&login).await);

    // Changing your own password keeps API tokens; an admin's reset doesn't.
    let (_, ci) = create(&login, json!({"name": "ci"})).await;
    assert!(ci["expires_at"].is_null());
    let change = json!({"current_password": "first-password", "new_password": "second-password"});
    let (status, _) = f.post_api(&login, "/auth/password", change).await;
    assert_eq!(status, StatusCode::OK);
    assert!(sign_in(&ci["token"]).await.is_ok());
    let admin = jwt::encode(&f.jwt, f.root, "root", 0).unwrap();
    let reset = json!({"username": "carol", "new_password": "third-password"});
    let (status, _) = f.post_api(&admin, "/auth/password/reset", reset).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(sign_in(&ci["token"]).await.is_err());
}

#[tokio::test]
async fn admins_who_must_change_their_password_cant_use_admin_routes() {
    let f = fixture().await;
    let mut tx = f.storage.begin().await.unwrap();
    tx.set_admin_flags(f.root, true, true).await.unwrap();
    tx.commit().await.unwrap();
    let (status, _) = f.get_api(Some(f.root), "/admin/users").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // This route takes an optional admin, and should still say what's wrong.
    let admin = jwt::encode(&f.jwt, f.root, "root", 0).unwrap();
    let user = json!({"username": "dave", "email": "d@example.com", "password": "password1"});
    let (status, body) = f.post_api(&admin, "/auth/register", user).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "password_change_required");
}

#[tokio::test]
async fn login_page_makes_users_change_a_temporary_password() {
    let f = fixture().await;
    PasswordProvider::new(f.storage.clone())
        .ensure_default_admin("carol", "carol@example.com", "first-password")
        .await
        .unwrap();
    let now = time::OffsetDateTime::now_utc();
    let expires_at = now + time::Duration::minutes(10);
    f.storage
        .start_auth_session("abc", expires_at)
        .await
        .unwrap();
    let submit = async |extra: &str| {
        let form = format!("session=abc&login=carol&password=first-password{extra}");
        let request = HttpRequest::post("/login")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(form))
            .unwrap();
        let response = f.app.clone().oneshot(request).await.unwrap();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        String::from_utf8(body.to_vec()).unwrap()
    };
    let token = async || {
        let session = f.storage.get_auth_session("abc", now).await.unwrap();
        session.unwrap().token
    };

    assert!(submit("").await.contains("must be changed"));
    let html = submit("&new_password=second-password&confirm_password=typo").await;
    assert!(html.contains("match"), "{html}");
    let html = submit("&new_password=first-password&confirm_password=first-password").await;
    assert!(html.contains("must be different"), "{html}");
    assert_eq!(token().await, None);

    let html = submit("&new_password=second-password&confirm_password=second-password").await;
    assert!(html.contains("successful"), "{html}");
    assert!(f.signed_in(&token().await.unwrap()).await);
}

#[tokio::test]
async fn password_guessing_is_limited() {
    let f = fixture().await;
    PasswordProvider::new(f.storage.clone())
        .register_with_password("carol", "carol@example.com", "first-password")
        .await
        .unwrap();
    let login = f.login("first-password").await;
    let attempt = async |password: &str| {
        let body = json!({"login": "carol", "password": password});
        let request = HttpRequest::post("/api/v1/auth/login")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = f.app.clone().oneshot(request).await.unwrap();
        let retry_after = response.headers().contains_key("retry-after");
        (response.status(), retry_after)
    };
    for _ in 0..10 {
        let (status, _) = attempt("wrong-password").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    // The right password is refused too, or guessing could go on.
    let blocked = (StatusCode::TOO_MANY_REQUESTS, true);
    assert_eq!(attempt("first-password").await, blocked);
    let change = json!({"current_password": "guess", "new_password": "second-password"});
    let (status, body) = f.post_api(&login, "/auth/password", change).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    // Devices that are signed in aren't affected.
    assert!(f.signed_in(&login).await);
}
