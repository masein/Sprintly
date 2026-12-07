//! F19-C — the agent's ingest: a snapshot in, the agent board made to match.
//!
//!   • the first sync builds workstreams and tasks, as the agent;
//!   • the same snapshot again changes nothing;
//!   • a later one moves, renames, reopens and removes — only where it speaks;
//!   • finished milestones can be backfilled without disturbing the open one;
//!   • a bad snapshot writes nothing; a revoked key and an archived project
//!     are refused; a heartbeat is recorded.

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

type Board = std::collections::BTreeMap<String, (String, String, String)>;

/// The agent board as people see it: ref → (column name, title, key).
async fn agent_board(app: &Router, pool: &PgPool, lead: &str, key: &str) -> Board {
    let (status, body) = send(
        app,
        "GET",
        &format!("/api/v1/projects/{key}/tasks?board=agent"),
        Some(lead),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut out = Board::new();
    for t in body["items"].as_array().unwrap() {
        let column: String =
            sqlx::query_scalar("SELECT name FROM board_columns WHERE id = $1::uuid")
                .bind(t["column_id"].as_str().unwrap())
                .fetch_one(pool)
                .await
                .unwrap();
        out.insert(
            t["external_ref"].as_str().unwrap().to_string(),
            (
                column,
                t["title"].as_str().unwrap().to_string(),
                t["key"].as_str().unwrap().to_string(),
            ),
        );
    }
    out
}

fn rows(board: &Board) -> Vec<(&str, &str, &str)> {
    board
        .iter()
        .map(|(r, (col, title, _))| (r.as_str(), col.as_str(), title.as_str()))
        .collect()
}

fn counts(
    workstreams: u64,
    created: u64,
    updated: u64,
    moved: u64,
    removed: u64,
    unchanged: u64,
) -> Value {
    json!({ "workstreams": workstreams, "created": created, "updated": updated,
            "moved": moved, "removed": removed, "unchanged": unchanged })
}

fn first_snapshot() -> Value {
    json!({
        "loop": { "status": "running", "milestone": "M2", "stage": "task", "branch": "autoloop/M2" },
        "workstreams": [
            { "ref": "M1", "title": "Device registry", "status": "done" },
            { "ref": "M2", "title": "Access management", "status": "in_progress", "tasks": [
                { "ref": "M2.T1", "title": "Implement authentication flow", "state": "in_progress", "model": "sonnet" },
                { "ref": "M2.T2", "title": "Validate permissions", "state": "verification" },
                { "ref": "M2.T3", "title": "Update roles", "state": "done", "verified": "acceptance ran green" },
                { "ref": "M2.T4", "title": "Add access UI", "state": "planned", "description": "The settings page." },
            ]},
            { "ref": "M3", "title": "Live PLC data", "status": "planned" },
        ],
    })
}

#[sqlx::test(migrations = "./migrations")]
async fn the_first_sync_builds_the_board_as_the_agent(pool: PgPool) {
    let app = app(pool.clone());
    let (lead, key) = project_with_agent(&app, "syncfirst", "SYA").await;

    let (status, body) = sync(&app, &key, first_snapshot()).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body, counts(3, 4, 0, 0, 0, 0));

    let board = agent_board(&app, &pool, &lead, "SYA").await;
    assert_eq!(
        rows(&board),
        vec![
            ("M2.T1", "In progress", "Implement authentication flow"),
            ("M2.T2", "Verification", "Validate permissions"),
            ("M2.T3", "Done", "Update roles"),
            ("M2.T4", "Planned", "Add access UI"),
        ]
    );
    // Ordinary keys, in the order sent.
    assert_eq!(board["M2.T1"].2, "SYA-1");
    assert_eq!(board["M2.T4"].2, "SYA-4");

    // Workstreams in roadmap order, each with the agent's own status.
    let epics: Vec<(String, String, String, i32)> = sqlx::query_as(
        "SELECT external_ref, name, agent_status, agent_position FROM epics WHERE is_agent ORDER BY agent_position",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let epics: Vec<(&str, &str, &str, i32)> = epics
        .iter()
        .map(|(r, n, s, p)| (r.as_str(), n.as_str(), s.as_str(), *p))
        .collect();
    assert_eq!(
        epics,
        vec![
            ("M1", "Device registry", "done", 0),
            ("M2", "Access management", "in_progress", 1),
            ("M3", "Live PLC data", "planned", 2),
        ]
    );

    // Written as the agent, with what it said about each task.
    let (meta, by_agent, done_at): (Value, bool, bool) = sqlx::query_as(
        r#"SELECT t.agent_meta, u.kind = 'agent', t.completed_at IS NOT NULL
           FROM tasks t JOIN users u ON u.id = t.reporter_id WHERE t.external_ref = 'M2.T3'"#,
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(meta, json!({ "verified": "acceptance ran green" }));
    assert!(by_agent && done_at);
    let (status, activity) = send(
        &app,
        "GET",
        "/api/v1/tasks/SYA-1/activity",
        Some(&lead),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(activity.to_string().contains("agent-sya"), "{activity:?}");

    // The loop's state is on record, and the team's own board is untouched.
    let (loop_status, milestone, synced): (String, String, bool) = sqlx::query_as(
        "SELECT loop_status, milestone, last_sync_at IS NOT NULL FROM project_agents",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (loop_status.as_str(), milestone.as_str(), synced),
        ("running", "M2", true)
    );
    let (_, human) = send(&app, "GET", "/api/v1/projects/SYA/tasks", Some(&lead), None).await;
    assert_eq!(human["items"].as_array().unwrap().len(), 0);
}

type Fingerprint = (
    i64,
    Option<chrono::DateTime<chrono::Utc>>,
    Option<chrono::DateTime<chrono::Utc>>,
    i64,
);

async fn fingerprint(pool: &PgPool) -> Fingerprint {
    sqlx::query_as(
        r#"SELECT (SELECT count(*) FROM task_activity), (SELECT max(updated_at) FROM tasks),
                  (SELECT max(updated_at) FROM epics), (SELECT max(next_task_seq) FROM projects)"#,
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn the_same_snapshot_twice_changes_nothing(pool: PgPool) {
    let app = app(pool.clone());
    let (_lead, key) = project_with_agent(&app, "syncsame", "SYB").await;
    sync(&app, &key, first_snapshot()).await;
    let before = fingerprint(&pool).await;

    let (status, body) = sync(&app, &key, first_snapshot()).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body, counts(3, 0, 0, 0, 0, 4));
    assert_eq!(before, fingerprint(&pool).await);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_later_snapshot_changes_only_what_it_speaks_of(pool: PgPool) {
    let app = app(pool.clone());
    let (lead, key) = project_with_agent(&app, "synclater", "SYC").await;
    sync(&app, &key, first_snapshot()).await;

    // T1 finishes, T3 is reopened, T2 is renamed, T4 is dropped, T5 appears.
    // M1 is still named without tasks; M3 now is not named at all.
    let (status, body) = sync(
        &app,
        &key,
        json!({
            "loop": { "status": "blocked", "milestone": "M2",
                      "questions": [{ "id": "Q7", "text": "Which SSO provider?" }] },
            "workstreams": [
                { "ref": "M1", "title": "Device registry", "status": "done" },
                { "ref": "M2", "title": "Access management", "status": "in_progress", "tasks": [
                    { "ref": "M2.T1", "title": "Implement authentication flow", "state": "done", "model": "sonnet" },
                    { "ref": "M2.T2", "title": "Validate all permissions", "state": "verification" },
                    { "ref": "M2.T3", "title": "Update roles", "state": "in_progress", "reopened": true },
                    { "ref": "M2.T5", "title": "Handle token expiry", "state": "planned" },
                ]},
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body, counts(2, 1, 1, 2, 1, 0));

    let board = agent_board(&app, &pool, &lead, "SYC").await;
    assert_eq!(
        rows(&board),
        vec![
            ("M2.T1", "Done", "Implement authentication flow"),
            ("M2.T2", "Verification", "Validate all permissions"),
            ("M2.T3", "In progress", "Update roles"),
            ("M2.T5", "Planned", "Handle token expiry"),
        ]
    );
    // Same cards, same keys; the new one takes the next number.
    assert_eq!(board["M2.T1"].2, "SYC-1");
    assert_eq!(board["M2.T5"].2, "SYC-5");

    let (meta, completed): (Value, bool) = sqlx::query_as(
        "SELECT agent_meta, completed_at IS NOT NULL FROM tasks WHERE external_ref = 'M2.T3'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(meta, json!({ "reopened": true }));
    assert!(!completed, "a reopened task is not complete");
    let mut kinds: Vec<String> = sqlx::query_scalar(
        r#"SELECT a.kind FROM task_activity a JOIN tasks t ON t.id = a.task_id
           WHERE t.external_ref = 'M2.T3'"#,
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    kinds.sort();
    assert_eq!(kinds, vec!["created", "moved", "reopened"]);

    // M3 was not mentioned: still there. The questions are on record.
    let m3: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM epics WHERE external_ref = 'M3')")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(m3);
    let (loop_status, questions): (String, Value) =
        sqlx::query_as("SELECT loop_status, questions FROM project_agents")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(loop_status, "blocked");
    assert_eq!(
        questions,
        json!([{ "id": "Q7", "text": "Which SSO provider?" }])
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn finished_milestones_can_be_backfilled(pool: PgPool) {
    let app = app(pool.clone());
    let (lead, key) = project_with_agent(&app, "syncback", "SYD").await;
    sync(&app, &key, first_snapshot()).await;

    // The backfill names the archived milestone's tasks and leaves the open
    // one's alone by not sending its list.
    let (status, body) = sync(
        &app,
        &key,
        json!({
            "loop": { "status": "running", "milestone": "M2" },
            "workstreams": [
                { "ref": "M1", "title": "Device registry", "status": "done", "tasks": [
                    { "ref": "M1.T1", "title": "Registry schema", "state": "done" },
                    { "ref": "M1.T2", "title": "Registry API", "state": "done" },
                ]},
                { "ref": "M2", "title": "Access management", "status": "in_progress" },
                { "ref": "M3", "title": "Live PLC data", "status": "planned" },
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body, counts(3, 2, 0, 0, 0, 0));
    let board = agent_board(&app, &pool, &lead, "SYD").await;
    assert_eq!(board.len(), 6, "M2's four tasks stay: {board:?}");
    assert_eq!(board["M1.T1"].0, "Done");
    assert_eq!(board["M2.T1"].0, "In progress");
}

#[sqlx::test(migrations = "./migrations")]
async fn bad_snapshots_and_dead_keys_write_nothing(pool: PgPool) {
    let app = app(pool.clone());
    let (lead, key) = project_with_agent(&app, "syncbad", "SYE").await;

    // One bad task in an otherwise good snapshot: nothing lands.
    let mut bad = first_snapshot();
    bad["workstreams"][1]["tasks"][3]["state"] = json!("blocked");
    let (status, body) = sync(&app, &key, bad).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body:?}");
    let (tasks, epics): (i64, i64) =
        sqlx::query_as("SELECT (SELECT count(*) FROM tasks), (SELECT count(*) FROM epics)")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((tasks, epics), (0, 0));

    // Every limit is a 422. (Validation bodies carry only the generic summary,
    // so the reason is not read back here.)
    let mut long_milestone = first_snapshot();
    long_milestone["loop"]["milestone"] = json!("M".repeat(41));
    let mut many_questions = first_snapshot();
    many_questions["loop"]["questions"] = json!((0..51)
        .map(|i| json!({ "id": format!("Q{i}"), "text": "?" }))
        .collect::<Vec<_>>());
    let mut blank_question = first_snapshot();
    blank_question["loop"]["questions"] = json!([{ "id": "", "text": "Which region?" }]);
    let mut many_workstreams = first_snapshot();
    many_workstreams["workstreams"] = json!((0..201)
        .map(|i| json!({ "ref": format!("M{i}"), "title": "x", "status": "planned" }))
        .collect::<Vec<_>>());
    let mut many_tasks = first_snapshot();
    many_tasks["workstreams"][1]["tasks"] = json!((0..501)
        .map(|i| json!({ "ref": format!("M2.T{i}"), "title": "x", "state": "planned" }))
        .collect::<Vec<_>>());
    let mut odd_task_ref = first_snapshot();
    odd_task_ref["workstreams"][1]["tasks"][0]["ref"] = json!("M2 T1");
    for (what, snapshot) in [
        ("long milestone", long_milestone),
        ("many questions", many_questions),
        ("blank question id", blank_question),
        ("many workstreams", many_workstreams),
        ("many tasks", many_tasks),
        ("odd task ref", odd_task_ref),
    ] {
        let (status, body) = sync(&app, &key, snapshot).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{what}: {body:?}");
    }

    // A heartbeat is recorded; a made-up status is not.
    let beat = |body: Value| {
        send(
            &app,
            "POST",
            "/api/v1/agent/heartbeat",
            Some(&key),
            Some(body),
        )
    };
    let (status, _) =
        beat(json!({ "status": "sleeping", "detail": "usage limit, back at 14:00" })).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (loop_status, seen): (String, bool) =
        sqlx::query_as("SELECT loop_status, last_heartbeat_at IS NOT NULL FROM project_agents")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((loop_status.as_str(), seen), ("sleeping", true));
    let (status, _) = beat(json!({ "status": "napping" })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, body) = beat(json!({ "status": "running", "detail": "x".repeat(2001) })).await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "too long a detail: {body:?}"
    );

    // An archived project is read-only for the agent too.
    let (status, body) = send(
        &app,
        "POST",
        "/api/v1/projects/SYE/archive",
        Some(&lead),
        None,
    )
    .await;
    assert!(status.is_success(), "archive: {body:?}");
    let (status, _) = sync(&app, &key, first_snapshot()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = beat(json!({ "status": "running" })).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, body) = send(
        &app,
        "POST",
        "/api/v1/projects/SYE/unarchive",
        Some(&lead),
        None,
    )
    .await;
    assert!(status.is_success(), "unarchive: {body:?}");

    // A revoked key is no key.
    let (status, _) = send(
        &app,
        "DELETE",
        "/api/v1/projects/SYE/agent/key",
        Some(&lead),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = sync(&app, &key, first_snapshot()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_workstream_that_changes_is_updated_in_place(pool: PgPool) {
    let app = app(pool.clone());
    let (_lead, key) = project_with_agent(&app, "syncepic", "SYG").await;
    sync(&app, &key, first_snapshot()).await;
    let before: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT external_ref, id FROM epics WHERE external_ref IN ('M2', 'M3') ORDER BY external_ref",
    )
    .fetch_all(&pool)
    .await
    .unwrap();

    // M2 is renamed and finished; M3 starts and moves ahead of it. Neither
    // names its tasks, so the cards are not spoken of.
    let (status, body) = sync(
        &app,
        &key,
        json!({
            "loop": { "status": "running" },
            "workstreams": [
                { "ref": "M3", "title": "Live PLC data", "status": "in_progress" },
                { "ref": "M2", "title": "Access control", "status": "done" },
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");

    #[derive(Debug, PartialEq, sqlx::FromRow)]
    struct Epic {
        external_ref: String,
        id: Uuid,
        name: String,
        agent_status: Option<String>,
        agent_position: Option<i32>,
    }
    let after: Vec<Epic> = sqlx::query_as(
        r#"SELECT external_ref, id, name, agent_status, agent_position FROM epics
           WHERE external_ref IN ('M2', 'M3') ORDER BY external_ref"#,
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        after,
        vec![
            Epic {
                external_ref: "M2".into(),
                id: before[0].1,
                name: "Access control".into(),
                agent_status: Some("done".into()),
                agent_position: Some(1),
            },
            Epic {
                external_ref: "M3".into(),
                id: before[1].1,
                name: "Live PLC data".into(),
                agent_status: Some("in_progress".into()),
                agent_position: Some(0),
            },
        ],
        "same rows, new words and order"
    );
    let cards: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks WHERE is_agent AND deleted_at IS NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        cards, 4,
        "the cards under M2 are as the first snapshot left them"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_board_someone_broke_is_refused_not_repaired(pool: PgPool) {
    let app = app(pool.clone());
    let (lead, key) = project_with_agent(&app, "syncbroken", "SYF").await;

    // A ref already carried by a task off the agent's board — a Jira key, say
    // — is a conflict, not a takeover.
    let (status, body) = send(
        &app,
        "POST",
        "/api/v1/projects/SYF/tasks",
        Some(&lead),
        Some(json!({ "title": "Imported" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body:?}");
    sqlx::query("UPDATE tasks SET external_ref = 'M2.T1' WHERE key = $1")
        .bind(body["key"].as_str().unwrap())
        .execute(&pool)
        .await
        .unwrap();
    let (status, body) = sync(&app, &key, first_snapshot()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body:?}");
    assert!(
        body.to_string().contains("'M2.T1' is already used"),
        "{body:?}"
    );
    sqlx::query("UPDATE tasks SET external_ref = NULL WHERE external_ref = 'M2.T1'")
        .execute(&pool)
        .await
        .unwrap();

    // A board missing the column for a state cannot take the snapshot.
    sqlx::query(
        r#"UPDATE board_columns SET deleted_at = now()
           WHERE category = 'review' AND board_id IN (SELECT id FROM boards WHERE kind = 'agent')"#,
    )
    .execute(&pool)
    .await
    .unwrap();
    let (status, body) = sync(&app, &key, first_snapshot()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body:?}");
    assert!(body.to_string().contains("no 'review' column"), "{body:?}");

    // And with no board at all, nothing is invented.
    sqlx::query("UPDATE boards SET deleted_at = now() WHERE kind = 'agent'")
        .execute(&pool)
        .await
        .unwrap();
    let (status, body) = sync(&app, &key, first_snapshot()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body:?}");
    assert!(body.to_string().contains("no agent board"), "{body:?}");

    let (tasks, epics): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM tasks WHERE is_agent), (SELECT count(*) FROM epics)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((tasks, epics), (0, 0), "a refused sync writes nothing");
}
