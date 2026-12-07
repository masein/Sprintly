//! F19-B — the project's agent: its key and its identity.
//!
//!   • a lead issues the key once, rotates it, revokes it — from a session;
//!   • the key opens `/agent/*` for its project and nothing else;
//!   • the agent's user is not a person: no login, no membership, not in
//!     people lists.

use std::sync::Arc;

use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use sprintly_api::{
    config::{AuthConfig, Config, EmailConfig, Environment, MinioConfig, VaultConfig},
    infra::{email, redis_pool, AppState},
};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

fn test_config() -> Config {
    Config {
        env: Environment::Dev,
        public_url: "http://localhost:8080".into(),
        api_bind: "127.0.0.1:8081".parse().unwrap(),
        open_signup: true,
        require_2fa: false,
        local_login_disabled: false,
        oidc: None,
        database_url: String::new(), // unused — the pool is passed in directly
        redis_url: std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://localhost:6379/0".into()),
        minio: MinioConfig {
            endpoint: "http://localhost:9000".into(),
            public_endpoint: "http://localhost:9000".into(),
            access_key: "sprintly".into(),
            secret_key: "sprintly".into(),
            bucket: "sprintly".into(),
            region: "us-east-1".into(),
        },
        auth: AuthConfig {
            jwt_secret: b"a-test-secret-that-is-long-enough-to-be-fine".to_vec(),
            access_ttl_secs: 900,
            refresh_ttl_secs: 2_592_000,
            argon2_m_cost_kib: 4096,
            argon2_t_cost: 1,
            argon2_p_cost: 1,
        },
        vault: VaultConfig {
            master_key: [0u8; 32],
            key_version: 1,
        },
        email: EmailConfig {
            smtp_url: None, // log-only mailer
            mail_from: "Sprintly <noreply@sprintly.test>".into(),
        },
        github_webhook_secret: None,
    }
}

fn app(pool: PgPool) -> Router {
    let cfg = test_config();
    let redis = redis_pool::connect(&cfg).expect("redis pool");
    let mailer = email::build(&cfg.email);
    let state = AppState {
        cfg: Arc::new(cfg),
        db: pool,
        redis,
        mailer,
    };
    sprintly_api::app::router(state)
}

/// Drive one request through the router and return (status, parsed-json body).
async fn send(
    app: &Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(t) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let mut req = match body {
        Some(j) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(j.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    // Some handlers (login, rate-limited routes) extract ConnectInfo — the real
    // server injects it; for `oneshot` we add a loopback peer ourselves.
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            8080,
        ))));
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

/// Register a fresh user and return its access token + the user object.
async fn register(app: &Router, handle: &str) -> (String, Value) {
    let (status, body) = send(
        app,
        "POST",
        "/api/v1/auth/register",
        None,
        Some(json!({
            "email": format!("{handle}@sprintly.test"),
            "handle": handle,
            "display_name": "Test User",
            "password": "correct-horse-battery-staple",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "register failed: {body:?}");
    let token = body["access_token"]
        .as_str()
        .expect("access_token")
        .to_string();
    (token, body["user"].clone())
}

/// Create a project and return its key.
async fn make_project(app: &Router, token: &str, key: &str) -> String {
    let (status, body) = send(
        app,
        "POST",
        "/api/v1/projects",
        Some(token),
        Some(json!({ "key": key, "name": format!("{key} Project") })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "create project failed: {body:?}"
    );
    body["key"].as_str().unwrap().to_string()
}

const KEY_PATH: &str = "/api/v1/projects/AGK/agent/key";

async fn issue(app: &Router, token: &str) -> String {
    let (status, body) = send(app, "POST", KEY_PATH, Some(token), None).await;
    assert_eq!(status, StatusCode::CREATED, "issue key: {body:?}");
    body["key"].as_str().unwrap().to_string()
}

#[sqlx::test(migrations = "./migrations")]
async fn a_lead_issues_rotates_and_revokes_the_key(pool: PgPool) {
    let app = app(pool.clone());
    let (lead, _) = register(&app, "keylead").await;
    make_project(&app, &lead, "AGK").await;

    // Nothing yet.
    let (status, body) = send(&app, "GET", KEY_PATH, Some(&lead), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["agent"].is_null(), "{body:?}");

    // First key sets the agent up: user, board with four columns, record.
    let (status, body) = send(
        &app,
        "POST",
        KEY_PATH,
        Some(&lead),
        Some(json!({ "name": " autoloop " })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body:?}");
    let first = body["key"].as_str().unwrap().to_string();
    assert!(first.starts_with("sla_"));
    assert_eq!(body["agent"]["name"], "autoloop");
    assert_eq!(body["agent"]["handle"], "agent-agk");
    assert_eq!(body["agent"]["has_key"], true);
    assert_eq!(body["agent"]["key_created_by"], "keylead");

    let columns: Vec<(String, String)> = sqlx::query_as(
        r#"SELECT bc.name, bc.category FROM board_columns bc
           JOIN boards b ON b.id = bc.board_id
           WHERE b.kind = 'agent' ORDER BY bc.sort_order"#,
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let columns: Vec<(&str, &str)> = columns
        .iter()
        .map(|(n, c)| (n.as_str(), c.as_str()))
        .collect();
    assert_eq!(
        columns,
        vec![
            ("Planned", "todo"),
            ("In progress", "in_progress"),
            ("Verification", "review"),
            ("Done", "done")
        ]
    );

    // The status never shows the key again, and never the hash.
    let (_, body) = send(&app, "GET", KEY_PATH, Some(&lead), None).await;
    let text = body.to_string();
    assert!(!text.contains("sla_") && !text.contains("hash"), "{text}");

    // The key speaks for this project.
    let (status, me) = send(&app, "GET", "/api/v1/agent/whoami", Some(&first), None).await;
    assert_eq!(status, StatusCode::OK, "{me:?}");
    assert_eq!(me["project_key"], "AGK");
    assert_eq!(me["agent"], "autoloop");

    // Rotating kills the old key and makes no second agent or board.
    let second = issue(&app, &lead).await;
    assert_ne!(first, second);
    let (status, _) = send(&app, "GET", "/api/v1/agent/whoami", Some(&first), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send(&app, "GET", "/api/v1/agent/whoami", Some(&second), None).await;
    assert_eq!(status, StatusCode::OK);
    let (agents, boards): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM users WHERE kind = 'agent'), (SELECT count(*) FROM boards WHERE kind = 'agent')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((agents, boards), (1, 1));

    // Revoking is immediate; the agent and its board stay.
    let (status, _) = send(&app, "DELETE", KEY_PATH, Some(&lead), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = send(&app, "GET", "/api/v1/agent/whoami", Some(&second), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (_, body) = send(&app, "GET", KEY_PATH, Some(&lead), None).await;
    assert_eq!(body["agent"]["has_key"], false);
    let (status, _) = send(&app, "DELETE", KEY_PATH, Some(&lead), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nothing left to revoke");
}

#[sqlx::test(migrations = "./migrations")]
async fn only_a_lead_with_a_session_manages_the_key(pool: PgPool) {
    let app = app(pool.clone());
    let (lead, _) = register(&app, "keyowner").await;
    make_project(&app, &lead, "AGK").await;
    let (contrib, contrib_user) = register(&app, "keycontrib").await;
    let (status, body) = send(
        &app,
        "POST",
        "/api/v1/projects/AGK/members",
        Some(&lead),
        Some(json!({ "user_id": contrib_user["id"], "role": "contributor" })),
    )
    .await;
    assert!(status.is_success(), "add member: {body:?}");
    let (outsider, _) = register(&app, "keyoutsider").await;

    for (who, token) in [("contributor", &contrib), ("outsider", &outsider)] {
        for method in ["GET", "POST", "DELETE"] {
            let (status, _) = send(&app, method, KEY_PATH, Some(token), None).await;
            assert!(
                status == StatusCode::FORBIDDEN || status == StatusCode::NOT_FOUND,
                "{who} {method} got {status}"
            );
        }
    }
    // No credential at all: the CSRF guard or the auth extractor, whichever
    // sees it first.
    let (status, _) = send(&app, "POST", KEY_PATH, None, None).await;
    assert!(
        status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN,
        "anonymous got {status}"
    );

    // A personal token — even the lead's, even with write scope — cannot mint
    // or revoke the agent's key.
    let (status, body) = send(
        &app,
        "POST",
        "/api/v1/me/tokens",
        Some(&lead),
        Some(json!({ "name": "script", "scopes": ["write"] })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body:?}");
    let personal = body["secret"]
        .as_str()
        .or(body["token"].as_str())
        .expect("personal token secret")
        .to_string();
    for method in ["POST", "DELETE"] {
        let (status, _) = send(&app, method, KEY_PATH, Some(&personal), None).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{method} with a personal token"
        );
    }

    let (status, _) = send(
        &app,
        "POST",
        KEY_PATH,
        Some(&lead),
        Some(json!({ "name": "   " })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_key_opens_agent_routes_and_nothing_else(pool: PgPool) {
    let app = app(pool.clone());
    let (lead, _) = register(&app, "keyscope").await;
    make_project(&app, &lead, "AGK").await;
    let key = issue(&app, &lead).await;

    for (method, path, body) in [
        ("GET", "/api/v1/users/me", None),
        ("GET", "/api/v1/projects", None),
        ("GET", "/api/v1/projects/AGK/tasks", None),
        (
            "POST",
            "/api/v1/projects/AGK/tasks",
            Some(json!({ "title": "Sneaky" })),
        ),
        ("GET", KEY_PATH, None),
        ("POST", KEY_PATH, None),
    ] {
        let (status, resp) = send(&app, method, path, Some(&key), body).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {path}: {resp:?}"
        );
    }

    // And the agent routes take nothing but an agent key.
    for token in [None, Some(lead.as_str()), Some("sla_"), Some("sla_AAAA")] {
        let (status, _) = send(&app, "GET", "/api/v1/agent/whoami", token, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "token {token:?}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn the_agent_is_not_a_person(pool: PgPool) {
    let app = app(pool.clone());
    let (lead, _) = register(&app, "keypeople").await;
    make_project(&app, &lead, "AGK").await;
    issue(&app, &lead).await;
    let (agent_id, email): (Uuid, String) =
        sqlx::query_as("SELECT id, email::text FROM users WHERE kind = 'agent'")
            .fetch_one(&pool)
            .await
            .unwrap();

    // It cannot sign in, whatever the password.
    let (status, _) = send(
        &app,
        "POST",
        "/api/v1/auth/login",
        None,
        Some(json!({ "email": email, "password": "!" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Nor can a password reset be started for it: the same answer anyone gets,
    // and no token behind it. A person's address does mint one.
    let reset = |email: String| {
        send(
            &app,
            "POST",
            "/api/v1/auth/password/reset/request",
            None,
            Some(json!({ "email": email })),
        )
    };
    let (status, body) = reset(email.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert!(
        body.get("dev_token").is_none(),
        "a reset token for the agent: {body:?}"
    );
    let minted: i64 =
        sqlx::query_scalar("SELECT count(*) FROM password_reset_tokens WHERE user_id = $1")
            .bind(agent_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(minted, 0);
    let (status, body) = reset("keypeople@sprintly.test".into()).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert!(body["dev_token"].is_string(), "{body:?}");

    // It is nobody's teammate.
    let (status, _) = send(
        &app,
        "POST",
        "/api/v1/projects/AGK/members",
        Some(&lead),
        Some(json!({ "user_id": agent_id, "role": "contributor" })),
    )
    .await;
    assert!(
        status.is_client_error(),
        "adding the agent as a member got {status}"
    );
    let (status, members) = send(
        &app,
        "GET",
        "/api/v1/projects/AGK/members",
        Some(&lead),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!members.to_string().contains("agent-agk"), "{members:?}");

    // It does not come up when looking for people.
    let (status, hits) = send(&app, "GET", "/api/v1/search?q=agent-agk", Some(&lead), None).await;
    assert_eq!(status, StatusCode::OK, "{hits:?}");
    assert!(!hits.to_string().contains("agent-agk"), "{hits:?}");
}

#[sqlx::test(migrations = "./migrations")]
async fn an_archived_project_says_so_to_its_members(pool: PgPool) {
    let app = app(pool.clone());
    let (lead, _) = register(&app, "keyarchive").await;
    let (member, member_user) = register(&app, "keymember").await;
    make_project(&app, &lead, "AGK").await;
    let (status, body) = send(
        &app,
        "POST",
        "/api/v1/projects/AGK/members",
        Some(&lead),
        Some(json!({ "user_id": member_user["id"], "role": "contributor" })),
    )
    .await;
    assert!(status.is_success(), "add member: {body:?}");
    issue(&app, &lead).await;

    // Live, the key is the lead's business: a contributor is simply refused.
    let (status, _) = send(&app, "GET", KEY_PATH, Some(&member), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Archived, the same member hears why instead of a shrug — nothing about
    // the project is anyone's to change now.
    let (status, body) = send(
        &app,
        "POST",
        "/api/v1/projects/AGK/archive",
        Some(&lead),
        None,
    )
    .await;
    assert!(status.is_success(), "archive: {body:?}");
    let (status, body) = send(&app, "GET", KEY_PATH, Some(&member), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body:?}");
    assert!(body.to_string().contains("archived"), "says why: {body:?}");

    // The lead, who could unarchive it, still reads the key's status.
    let (status, body) = send(&app, "GET", KEY_PATH, Some(&lead), None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["agent"]["has_key"], true);
}
#[sqlx::test(migrations = "./migrations")]
async fn the_agents_handle_steps_aside_when_taken(pool: PgPool) {
    let app = app(pool.clone());
    let (lead, _) = register(&app, "keyhandle").await;
    make_project(&app, &lead, "AGK").await;
    // Somebody already answers to the name the agent would take.
    sqlx::query(
        r#"INSERT INTO users (id, email, handle, display_name, password_hash, role, status, kind)
           VALUES ($1, 'squatter@sprintly.test', 'agent-agk', 'Squatter', '!', 'viewer', 'active', 'human')"#,
    )
    .bind(Uuid::now_v7())
    .execute(&pool)
    .await
    .unwrap();

    issue(&app, &lead).await;
    let (status, body) = send(&app, "GET", KEY_PATH, Some(&lead), None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let handle = body["agent"]["handle"].as_str().unwrap();
    assert!(
        handle.starts_with("agent-agk-") && handle.len() == "agent-agk-".len() + 6,
        "a short suffix, not a clash: {handle}"
    );
    let agents: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE kind = 'agent'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(agents, 1);
}
