//! The project's agent (F19-B): its key, and the agent's own view of itself.
//!
//! For anyone who can see the project:
//!   GET    /projects/:key/agent        — is it there, what is it doing, how far
//!   GET    /projects/:key/agent/report — completed · in progress · remaining
//!
//! For leads, with an interactive session:
//!   GET    /projects/:key/agent/key — is there an agent, does it hold a key
//!   POST   /projects/:key/agent/key — { name? } → issue or rotate; key shown once
//!   DELETE /projects/:key/agent/key — revoke, effective immediately
//!
//! For the agent, with its key:
//!   GET    /agent/whoami            — which project this key speaks for
//!   PUT    /agent/sync              — a snapshot; the agent board is made to match
//!   POST   /agent/heartbeat         — "still here", and what the loop is doing

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post, put},
    Json, Router,
};
use serde::Deserialize;

use crate::{
    domain::{
        agent_status,
        agent_sync::{self, Heartbeat, Snapshot},
        agents::{self, AgentIdentity},
        permissions::{can, Action},
        projects as project_ctx,
    },
    infra::{
        events::{self, Event},
        AppState,
    },
    middleware::{AgentCaller, CurrentUser},
    AppError, AppResult,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/projects/:key/agent", get(status))
        .route("/projects/:key/agent/report", get(report))
        .route(
            "/projects/:key/agent/key",
            get(key_status).post(issue_key).delete(revoke_key),
        )
        .route("/agent/whoami", get(whoami))
        .route("/agent/sync", put(sync))
        .route("/agent/heartbeat", post(heartbeat))
}

/// The agent's credential is the lead's to manage, like webhooks and the
/// public status link.
async fn lead_ctx(
    state: &AppState,
    key: &str,
    user: &CurrentUser,
) -> AppResult<project_ctx::ProjectContext> {
    let ctx = project_ctx::load_by_key(&state.db, key, user.id).await?;
    if !can(&user.as_actor(), Action::EditProject, ctx.as_resource()) {
        if ctx.archived && can(&user.as_actor(), Action::ViewProject, ctx.as_resource()) {
            return Err(AppError::Conflict("project is archived".into()));
        }
        return Err(AppError::Forbidden);
    }
    Ok(ctx)
}

/// Whoever can see the project can see its agent. `can_manage` tells the page
/// whether to offer the key controls; the key routes check for themselves.
async fn status(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(key): Path<String>,
) -> AppResult<impl IntoResponse> {
    let ctx = project_ctx::load_by_key(&state.db, &key, user.id).await?;
    if !can(&user.as_actor(), Action::ViewProject, ctx.as_resource()) {
        return Err(AppError::Forbidden);
    }
    let can_manage = can(&user.as_actor(), Action::EditProject, ctx.as_resource());
    let agent = agent_status::load(&state.db, ctx.id, agents::stale_after_s()).await?;
    Ok(Json(serde_json::json!({
        "configured": agent.is_some(),
        "can_manage": can_manage,
        "agent": agent,
    })))
}

/// The three-section report. Built from the board every time it is asked for;
/// nothing is stored.
async fn report(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(key): Path<String>,
) -> AppResult<impl IntoResponse> {
    let ctx = project_ctx::load_by_key(&state.db, &key, user.id).await?;
    if !can(&user.as_actor(), Action::ViewProject, ctx.as_resource()) {
        return Err(AppError::Forbidden);
    }
    let agent = agent_status::load(&state.db, ctx.id, agents::stale_after_s())
        .await?
        .ok_or(AppError::NotFound)?;
    let tasks = match agent_status::focus(&agent.workstreams) {
        Some(w) => agent_status::tasks_of(&state.db, w.id).await?,
        None => Vec::new(),
    };
    Ok(Json(agent_status::compose(
        &agent,
        &tasks,
        chrono::Utc::now(),
    )))
}

async fn key_status(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(key): Path<String>,
) -> AppResult<impl IntoResponse> {
    let ctx = lead_ctx(&state, &key, &user).await?;
    let agent = agents::summary(&state.db, ctx.id).await?;
    Ok(Json(serde_json::json!({ "agent": agent })))
}

#[derive(Debug, Default, Deserialize)]
struct IssueReq {
    name: Option<String>,
}

async fn issue_key(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(key): Path<String>,
    body: Option<Json<IssueReq>>,
) -> AppResult<impl IntoResponse> {
    // Same rule as personal tokens: a credential is minted from a real
    // session, never from another credential.
    user.require_session()?;
    let ctx = lead_ctx(&state, &key, &user).await?;
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let name = agents::clean_name(req.name.as_deref())?;
    let (agent, secret) =
        agents::issue_key(&state.db, ctx.id, &ctx.key, name.as_deref(), user.id).await?;
    // The key appears in exactly one response, ever.
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "agent": agent, "key": secret })),
    ))
}

async fn revoke_key(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(key): Path<String>,
) -> AppResult<impl IntoResponse> {
    user.require_session()?;
    let ctx = lead_ctx(&state, &key, &user).await?;
    agents::revoke_key(&state.db, ctx.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Lets the agent's setup check its URL and key before the first sync.
async fn whoami(AgentCaller(agent): AgentCaller) -> AppResult<impl IntoResponse> {
    Ok(Json(serde_json::json!({
        "project_key": agent.project_key,
        "project_name": agent.project_name,
        "archived": agent.archived,
        "agent": agent.name,
    })))
}

/// The agent writes to a live project only: an archived one is read-only for
/// everybody.
fn writable(agent: &AgentIdentity) -> AppResult<()> {
    if agent.archived {
        return Err(AppError::Conflict("project is archived".into()));
    }
    Ok(())
}

async fn sync(
    State(state): State<AppState>,
    AgentCaller(agent): AgentCaller,
    Json(snapshot): Json<Snapshot>,
) -> AppResult<impl IntoResponse> {
    writable(&agent)?;
    agent_sync::validate(&snapshot)?;
    let (result, to_publish) = agent_sync::apply(&state.db, &agent, &snapshot).await?;
    for ev in &to_publish {
        events::publish(&state.redis, ev).await;
    }
    Ok(Json(result))
}

async fn heartbeat(
    State(state): State<AppState>,
    AgentCaller(agent): AgentCaller,
    Json(hb): Json<Heartbeat>,
) -> AppResult<impl IntoResponse> {
    writable(&agent)?;
    if !agent_sync::LOOP_STATUSES.contains(&hb.status.as_str()) {
        return Err(AppError::Validation(format!(
            "status must be one of: {}",
            agent_sync::LOOP_STATUSES.join(", ")
        )));
    }
    for (what, v, max) in [
        ("milestone", &hb.milestone, 40),
        ("stage", &hb.stage, 40),
        ("detail", &hb.detail, 2000),
    ] {
        if v.as_ref().is_some_and(|s| s.chars().count() > max) {
            return Err(AppError::Validation(format!("{what} is too long")));
        }
    }
    if agent_sync::heartbeat(&state.db, &agent, &hb, agents::stale_after_s()).await? {
        events::publish(
            &state.redis,
            &Event::AgentStatus {
                project_id: agent.project_id,
            },
        )
        .await;
    }
    Ok(StatusCode::NO_CONTENT)
}
