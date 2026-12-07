//! F19-D — what people are told about the agent: its status and the report.
//!
//!   • before a key there is nothing; with a key and no report, "never";
//!   • after a sync: live, the loop's own status, workstreams with counts;
//!     silence turns it stale, a heartbeat turns it live again;
//!   • the report says the same three things every time it is asked;
//!   • members can read it, outsiders cannot, only leads may manage.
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

/// A project with an agent: (lead token, agent key).
async fn project_with_agent(app: &Router, handle: &str, key: &str) -> (String, String) {
    let (lead, _) = register(app, handle).await;
    make_project(app, &lead, key).await;
    let (status, body) = send(
        app,
        "POST",
        &format!("/api/v1/projects/{key}/agent/key"),
        Some(&lead),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "issue key: {body:?}");
    (lead, body["key"].as_str().unwrap().to_string())
}

async fn sync(app: &Router, key: &str, snapshot: Value) -> (StatusCode, Value) {
    send(app, "PUT", "/api/v1/agent/sync", Some(key), Some(snapshot)).await
}

fn snapshot() -> Value {
    json!({
        "loop": { "status": "running", "milestone": "M2", "stage": "build", "branch": "autoloop/M2" },
        "workstreams": [
            { "ref": "M1", "title": "Device registry", "status": "done", "tasks": [
                { "ref": "M1.T1", "title": "Registry schema", "state": "done" },
            ]},
            { "ref": "M2", "title": "Access management", "status": "in_progress", "tasks": [
                { "ref": "M2.T1", "title": "Implement authentication flow", "state": "in_progress" },
                { "ref": "M2.T2", "title": "Validate permissions", "state": "verification" },
                { "ref": "M2.T3", "title": "Update roles", "state": "done" },
                { "ref": "M2.T4", "title": "Add access UI", "state": "planned" },
            ]},
            { "ref": "M3", "title": "Live PLC data", "status": "planned" },
        ],
    })
}

async fn status_of(app: &Router, token: &str, key: &str) -> Value {
    let (status, body) = send(
        app,
        "GET",
        &format!("/api/v1/projects/{key}/agent"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    body
}

#[sqlx::test(migrations = "./migrations")]
async fn nothing_before_a_key_and_never_before_a_report(pool: PgPool) {
    let app = app(pool.clone());
    let (lead, _) = register(&app, "statnone").await;
    make_project(&app, &lead, "STN").await;

    let body = status_of(&app, &lead, "STN").await;
    assert_eq!(
        body,
        json!({ "configured": false, "can_manage": true, "agent": null })
    );
    let (status, _) = send(
        &app,
        "GET",
        "/api/v1/projects/STN/agent/report",
        Some(&lead),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = send(
        &app,
        "POST",
        "/api/v1/projects/STN/agent/key",
        Some(&lead),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let body = status_of(&app, &lead, "STN").await;
    assert_eq!(body["configured"], true);
    let a = &body["agent"];
    assert_eq!(a["name"], "autoloop");
    assert_eq!(a["handle"], "agent-stn");
    assert_eq!(a["has_key"], true);
    assert_eq!(a["liveness"], "never");
    assert_eq!(a["last_seen"], Value::Null);
    assert_eq!(a["loop"]["status"], Value::Null);
    assert_eq!(a["workstreams"], json!([]));
    assert!(a["board_id"].is_string());
    // Nothing secret travels with it.
    assert!(!body.to_string().contains("key_hash"));

    let (status, report) = send(
        &app,
        "GET",
        "/api/v1/projects/STN/agent/report",
        Some(&lead),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(report["completed"], "Nothing has been reported yet.");
    assert_eq!(report["in_progress"], "autoloop has not reported yet.");
}

#[sqlx::test(migrations = "./migrations")]
async fn live_after_a_sync_stale_after_silence(pool: PgPool) {
    let app = app(pool.clone());
    let (lead, key) = project_with_agent(&app, "statlive", "STL").await;
    let (status, _) = sync(&app, &key, snapshot()).await;
    assert_eq!(status, StatusCode::OK);

    let body = status_of(&app, &lead, "STL").await;
    let a = &body["agent"];
    assert_eq!(a["liveness"], "live");
    assert_eq!(a["stale_after_s"], 300);
    assert!(a["last_seen"].is_string() && a["last_sync_at"].is_string());
    assert_eq!(a["loop"]["status"], "running");
    assert_eq!(a["loop"]["milestone"], "M2");
    assert_eq!(a["loop"]["stage"], "build");
    assert_eq!(a["loop"]["branch"], "autoloop/M2");
    assert_eq!(
        a["counts"],
        json!({ "planned": 1, "in_progress": 1, "verification": 1, "done": 2, "tasks": 5 })
    );
    let ws: Vec<(&str, &str, &str, i64, i64)> = a["workstreams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| {
            (
                w["ref"].as_str().unwrap(),
                w["title"].as_str().unwrap(),
                w["status"].as_str().unwrap(),
                w["done"].as_i64().unwrap(),
                w["tasks"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        ws,
        vec![
            ("M1", "Device registry", "done", 1, 1),
            ("M2", "Access management", "in_progress", 1, 4),
            ("M3", "Live PLC data", "planned", 0, 0),
        ]
    );

    // Ten minutes of silence: still "running" by its own account, but stale.
    sqlx::query("UPDATE project_agents SET last_heartbeat_at = now() - interval '10 minutes'")
        .execute(&pool)
        .await
        .unwrap();
    let body = status_of(&app, &lead, "STL").await;
    assert_eq!(body["agent"]["liveness"], "stale");
    assert_eq!(body["agent"]["loop"]["status"], "running");

    let (status, _) = send(
        &app,
        "POST",
        "/api/v1/agent/heartbeat",
        Some(&key),
        Some(json!({ "status": "sleeping", "stage": "limit" })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let body = status_of(&app, &lead, "STL").await;
    assert_eq!(body["agent"]["liveness"], "live");
    assert_eq!(body["agent"]["loop"]["status"], "sleeping");

    // A revoked key leaves the board and says so.
    let (status, _) = send(
        &app,
        "DELETE",
        "/api/v1/projects/STL/agent/key",
        Some(&lead),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let body = status_of(&app, &lead, "STL").await;
    assert_eq!(body["agent"]["has_key"], false);
    assert_eq!(body["agent"]["counts"]["tasks"], 5);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_report_is_three_plain_paragraphs(pool: PgPool) {
    let app = app(pool.clone());
    let (lead, key) = project_with_agent(&app, "statreport", "STR").await;
    let mut snap = snapshot();
    snap["loop"]["status"] = json!("blocked");
    snap["loop"]["questions"] = json!([{ "id": "Q2", "text": "Which PLC vendor first?" }]);
    snap["workstreams"][1]["tasks"][0]["reopened"] = json!(true);
    let (status, body) = sync(&app, &key, snap).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");

    let (status, r) = send(
        &app,
        "GET",
        "/api/v1/projects/STR/agent/report",
        Some(&lead),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{r:?}");
    assert_eq!(
        r["workstream"],
        json!({ "ref": "M2", "title": "Access management" })
    );
    assert_eq!(
        r["completed"],
        "1 of 3 workstreams done. In M2 — Access management, 1 of 4 tasks are done: T3 Update roles."
    );
    assert_eq!(
        r["in_progress"],
        "autoloop is blocked on 1 open question. \
         In progress: T1 Implement authentication flow (reopened after a failed check). \
         Awaiting verification: T2 Validate permissions. \
         Waiting on an answer: Q2 Which PLC vendor first?"
    );
    assert_eq!(
        r["remaining"],
        "1 task planned in M2: T4 Add access UI. 1 workstream not started: M3 Live PLC data."
    );
    let md = r["markdown"].as_str().unwrap();
    assert!(md.starts_with("## autoloop — status, "), "{md}");
    for part in ["**Completed.** ", "**In progress.** ", "**Remaining.** "] {
        assert!(md.contains(part), "{md}");
    }

    // Asked again, it says the same thing.
    let (_, again) = send(
        &app,
        "GET",
        "/api/v1/projects/STR/agent/report",
        Some(&lead),
        None,
    )
    .await;
    for part in ["completed", "in_progress", "remaining"] {
        assert_eq!(again[part], r[part]);
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn members_read_outsiders_do_not_and_the_key_cannot(pool: PgPool) {
    let app = app(pool.clone());
    let (lead, key) = project_with_agent(&app, "statlead", "STA").await;
    let (contrib, contrib_user) = register(&app, "statcontrib").await;
    let (status, _) = send(
        &app,
        "POST",
        "/api/v1/projects/STA/members",
        Some(&lead),
        Some(json!({ "user_id": contrib_user["id"], "role": "contributor" })),
    )
    .await;
    assert!(status.is_success());

    let body = status_of(&app, &contrib, "STA").await;
    assert_eq!(body["configured"], true);
    assert_eq!(body["can_manage"], false);
    let (status, _) = send(
        &app,
        "GET",
        "/api/v1/projects/STA/agent/report",
        Some(&contrib),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (outsider, _) = register(&app, "statoutsider").await;
    for path in [
        "/api/v1/projects/STA/agent",
        "/api/v1/projects/STA/agent/report",
    ] {
        let (status, _) = send(&app, "GET", path, Some(&outsider), None).await;
        assert!(
            status == StatusCode::FORBIDDEN || status == StatusCode::NOT_FOUND,
            "outsider on {path}: {status}"
        );
        // The agent's key speaks to /agent/* and nothing else.
        let (status, _) = send(&app, "GET", path, Some(&key), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "agent key on {path}");
    }
}
