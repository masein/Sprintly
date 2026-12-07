//! F19-A — the agent board: a second, read-only board in a project.
//!
//! Three promises, each with a test below:
//!   • the database knows which tasks are the agent's (trigger) and keeps
//!     them out of sprints (constraint);
//!   • a view that scans the whole project for people skips them;
//!   • a person cannot change them, nor push their own work onto that board —
//!     but can still comment.
//!
//! The agent's ingest is F19-C; until then the fixtures write the agent's rows
//! with SQL, which is also how the ingest will write them.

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

/// The default board's columns as (id, category) pairs.
async fn columns(app: &Router, token: &str, key: &str) -> Vec<(String, String)> {
    let (status, body) = send(
        app,
        "GET",
        &format!("/api/v1/projects/{key}/boards"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    body["items"][0]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["id"].as_str().unwrap().to_string(),
                c["category"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// What the agent's sync leaves behind: its board with two columns, one
/// workstream epic, one task in it.
struct AgentFixture {
    board: Uuid,
    planned_col: Uuid,
    epic: Uuid,
    task_key: String,
}

async fn seed_agent(pool: &PgPool, project_key: &str) -> AgentFixture {
    let pid: Uuid = sqlx::query_scalar("SELECT id FROM projects WHERE key = $1")
        .bind(project_key)
        .fetch_one(pool)
        .await
        .unwrap();
    let board = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO boards (id, project_id, name, kind) VALUES ($1, $2, 'Agent workstreams', 'agent')",
    )
    .bind(board)
    .bind(pid)
    .execute(pool)
    .await
    .unwrap();
    let planned_col = Uuid::now_v7();
    for (id, name, category, order) in [
        (planned_col, "Planned", "todo", 1024.0),
        (Uuid::now_v7(), "Done", "done", 2048.0),
    ] {
        sqlx::query(
            "INSERT INTO board_columns (id, board_id, name, category, sort_order) VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(board)
        .bind(name)
        .bind(category)
        .bind(order)
        .execute(pool)
        .await
        .unwrap();
    }
    let epic = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO epics (id, project_id, name, is_agent, external_ref) VALUES ($1, $2, 'Access management', true, 'M14')",
    )
    .bind(epic)
    .bind(pid)
    .execute(pool)
    .await
    .unwrap();
    let seq: i64 = sqlx::query_scalar(
        "UPDATE projects SET next_task_seq = next_task_seq + 1 WHERE id = $1 RETURNING next_task_seq - 1",
    )
    .bind(pid)
    .fetch_one(pool)
    .await
    .unwrap();
    let task_key = format!("{project_key}-{seq}");
    sqlx::query(
        r#"INSERT INTO tasks (id, project_id, board_id, column_id, key, title, status,
                              epic_id, external_ref, order_in_column)
           VALUES ($1, $2, $3, $4, $5, 'Implement authentication flow', 'todo', $6, 'M14.T1', 1024.0)"#,
    )
    .bind(Uuid::now_v7())
    .bind(pid)
    .bind(board)
    .bind(planned_col)
    .bind(&task_key)
    .bind(epic)
    .execute(pool)
    .await
    .unwrap();
    AgentFixture {
        board,
        planned_col,
        epic,
        task_key,
    }
}

async fn human_task(app: &Router, token: &str, key: &str, title: &str) -> String {
    let (status, body) = send(
        app,
        "POST",
        &format!("/api/v1/projects/{key}/tasks"),
        Some(token),
        Some(json!({ "title": title })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create task failed: {body:?}");
    body["key"].as_str().unwrap().to_string()
}

fn assert_read_only(what: &str, status: StatusCode, body: &Value) {
    assert_eq!(status, StatusCode::CONFLICT, "{what}: {body:?}");
    assert!(
        body.to_string().contains("read-only"),
        "{what} should say why: {body:?}"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn the_database_marks_agent_tasks_and_keeps_them_out_of_sprints(pool: PgPool) {
    let app = app(pool.clone());
    let (token, _) = register(&app, "agentdb").await;
    let key = make_project(&app, &token, "AGD").await;
    let human = human_task(&app, &token, &key, "Human work").await;
    let agent = seed_agent(&pool, &key).await;

    let flags: Vec<(String, bool)> =
        sqlx::query_as("SELECT key, is_agent FROM tasks ORDER BY created_at")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(flags, vec![(human, false), (agent.task_key.clone(), true)]);

    let sprint = Uuid::now_v7();
    sqlx::query(
        r#"INSERT INTO sprints (id, project_id, name, starts_at, ends_at)
           SELECT $1, id, 'S1', now(), now() + interval '14 days' FROM projects WHERE key = $2"#,
    )
    .bind(sprint)
    .bind(&key)
    .execute(&pool)
    .await
    .unwrap();
    let refused = sqlx::query("UPDATE tasks SET sprint_id = $1 WHERE key = $2")
        .bind(sprint)
        .bind(&agent.task_key)
        .execute(&pool)
        .await;
    assert!(refused.is_err(), "an agent task must not enter a sprint");

    // One agent board per project.
    let second = sqlx::query(
        "INSERT INTO boards (id, project_id, name, kind) SELECT $1, id, 'Another', 'agent' FROM projects WHERE key = $2",
    )
    .bind(Uuid::now_v7())
    .bind(&key)
    .execute(&pool)
    .await;
    assert!(second.is_err(), "a project has at most one agent board");
}

#[sqlx::test(migrations = "./migrations")]
async fn human_views_skip_the_agent_board(pool: PgPool) {
    let app = app(pool.clone());
    let (token, _) = register(&app, "agentviews").await;
    let key = make_project(&app, &token, "AGV").await;
    let human = human_task(&app, &token, &key, "Human work").await;
    let agent = seed_agent(&pool, &key).await;

    // The board: the team's cards by default, the agent's only on request.
    let (status, body) = send(
        &app,
        "GET",
        &format!("/api/v1/projects/{key}/tasks"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let keys: Vec<&str> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, vec![human.as_str()]);

    let (status, body) = send(
        &app,
        "GET",
        &format!("/api/v1/projects/{key}/tasks?board=agent"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["key"], agent.task_key.as_str());
    assert_eq!(items[0]["is_agent"], true);
    assert_eq!(items[0]["external_ref"], "M14.T1");

    let (status, _) = send(
        &app,
        "GET",
        &format!("/api/v1/projects/{key}/tasks?board=both"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Backlog, timeline epics, dashboard, flow metrics.
    for path in ["backlog", "epics", "dashboard", "metrics"] {
        let (status, body) = send(
            &app,
            "GET",
            &format!("/api/v1/projects/{key}/{path}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{path}: {body:?}");
        let text = body.to_string();
        assert!(
            !text.contains(&agent.task_key),
            "{path} leaks the agent task: {text}"
        );
        assert!(
            !text.contains("Access management"),
            "{path} leaks the agent epic: {text}"
        );
    }
    let (_, dash) = send(
        &app,
        "GET",
        &format!("/api/v1/projects/{key}/dashboard"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        dash["status_counts"]["todo"], 1,
        "only the human task counts: {dash:?}"
    );

    // The task itself stays reachable by key, and the boards list says which is which.
    let (status, body) = send(
        &app,
        "GET",
        &format!("/api/v1/tasks/{}", agent.task_key),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["is_agent"], true);

    let (_, boards) = send(
        &app,
        "GET",
        &format!("/api/v1/projects/{key}/boards"),
        Some(&token),
        None,
    )
    .await;
    let kinds: Vec<&str> = boards["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, vec!["human", "agent"], "default board first");
}

#[sqlx::test(migrations = "./migrations")]
async fn people_cannot_change_what_the_agent_owns(pool: PgPool) {
    let app = app(pool.clone());
    let (token, _) = register(&app, "agentro").await;
    let key = make_project(&app, &token, "AGR").await;
    let human = human_task(&app, &token, &key, "Human work").await;
    let agent = seed_agent(&pool, &key).await;
    let task = &agent.task_key;
    let human_col = columns(&app, &token, &key).await[0].0.clone();

    let (status, body) = send(
        &app,
        "POST",
        &format!("/api/v1/projects/{key}/sprints"),
        Some(&token),
        Some(json!({ "name": "S1", "starts_at": "2026-12-07T00:00:00Z", "ends_at": "2026-12-21T00:00:00Z" })),
    )
    .await;
    assert!(status.is_success(), "create sprint: {body:?}");
    let sprint = body["id"].as_str().unwrap().to_string();

    let attempts: Vec<(&str, &str, String, Option<Value>)> = vec![
        (
            "edit",
            "PATCH",
            format!("/api/v1/tasks/{task}"),
            Some(json!({ "title": "Mine now" })),
        ),
        (
            "move",
            "POST",
            format!("/api/v1/tasks/{task}/move"),
            Some(json!({ "column_id": human_col })),
        ),
        ("delete", "DELETE", format!("/api/v1/tasks/{task}"), None),
        (
            "sprint",
            "POST",
            format!("/api/v1/sprints/{sprint}/tasks/{task}"),
            None,
        ),
        (
            "epic",
            "PUT",
            format!("/api/v1/tasks/{task}/epic"),
            Some(json!({ "epic_id": null })),
        ),
        (
            "timer",
            "POST",
            format!("/api/v1/tasks/{task}/timer/start"),
            None,
        ),
        (
            "link",
            "POST",
            format!("/api/v1/tasks/{task}/links"),
            Some(json!({ "to_task_key": human, "kind": "blocks" })),
        ),
        (
            "unlink",
            "DELETE",
            format!("/api/v1/tasks/{task}/links"),
            Some(json!({ "to_task_key": human, "kind": "blocks" })),
        ),
        (
            "parent",
            "PUT",
            format!("/api/v1/tasks/{task}/parent"),
            Some(json!({ "parent_key": human })),
        ),
        (
            "bulk",
            "POST",
            format!("/api/v1/projects/{key}/tasks/bulk"),
            Some(json!({ "task_keys": [task], "op": "delete" })),
        ),
        // …nor push their own work onto the agent's board.
        (
            "file onto agent board",
            "POST",
            format!("/api/v1/projects/{key}/tasks"),
            Some(json!({ "title": "Sneaky", "column_id": agent.planned_col })),
        ),
        (
            "move onto agent board",
            "POST",
            format!("/api/v1/tasks/{human}/move"),
            Some(json!({ "column_id": agent.planned_col })),
        ),
        (
            "bulk-move onto agent board",
            "POST",
            format!("/api/v1/projects/{key}/tasks/bulk"),
            Some(json!({ "task_keys": [human], "op": "column", "column_id": agent.planned_col })),
        ),
        (
            "subtask of agent task",
            "PUT",
            format!("/api/v1/tasks/{human}/parent"),
            Some(json!({ "parent_key": task })),
        ),
        (
            "into agent epic",
            "PUT",
            format!("/api/v1/tasks/{human}/epic"),
            Some(json!({ "epic_id": agent.epic })),
        ),
        // …nor reshape the board or its workstreams.
        (
            "rename board",
            "PATCH",
            format!("/api/v1/boards/{}", agent.board),
            Some(json!({ "name": "Ours" })),
        ),
        (
            "add column",
            "POST",
            format!("/api/v1/boards/{}/columns", agent.board),
            Some(json!({ "name": "Blocked", "category": "todo" })),
        ),
        (
            "reorder columns",
            "POST",
            format!("/api/v1/boards/{}/columns/reorder", agent.board),
            Some(json!({ "order": [agent.planned_col] })),
        ),
        (
            "rename column",
            "PATCH",
            format!("/api/v1/columns/{}", agent.planned_col),
            Some(json!({ "name": "Todo" })),
        ),
        (
            "delete column",
            "DELETE",
            format!("/api/v1/columns/{}", agent.planned_col),
            None,
        ),
        (
            "rename epic",
            "PATCH",
            format!("/api/v1/epics/{}", agent.epic),
            Some(json!({ "name": "Ours" })),
        ),
        (
            "delete epic",
            "DELETE",
            format!("/api/v1/epics/{}", agent.epic),
            None,
        ),
    ];
    for (what, method, path, body) in attempts {
        let (status, resp) = send(&app, method, &path, Some(&token), body).await;
        assert_read_only(what, status, &resp);
    }

    // Nothing moved.
    let (title, col): (String, Uuid) =
        sqlx::query_as("SELECT title, column_id FROM tasks WHERE key = $1 AND deleted_at IS NULL")
            .bind(task)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        (title.as_str(), col),
        ("Implement authentication flow", agent.planned_col)
    );

    // Reading is open, and fetched by id the board says what it is.
    let (status, board) = send(
        &app,
        "GET",
        &format!("/api/v1/boards/{}", agent.board),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{board:?}");
    assert_eq!(board["kind"], "agent");

    // Supervision still has a voice: comments are open.
    let (status, body) = send(
        &app,
        "POST",
        &format!("/api/v1/tasks/{task}/comments"),
        Some(&token),
        Some(json!({ "body": "Why this approach?" })),
    )
    .await;
    assert!(status.is_success(), "comment on an agent task: {body:?}");
}
