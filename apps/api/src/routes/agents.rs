//! The project's agent (F19-B): its key, and the agent's own view of itself.
//!
//! For leads, with an interactive session:
//!   GET    /projects/:key/agent/key — is there an agent, does it hold a key
//!   POST   /projects/:key/agent/key — { name? } → issue or rotate; key shown once
//!   DELETE /projects/:key/agent/key — revoke, effective immediately
//!
//! For the agent, with its key:
//!   GET    /agent/whoami            — which project this key speaks for

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use serde::Deserialize;

use crate::{
    domain::{
        agents,
        permissions::{can, Action},
        projects as project_ctx,
    },
    infra::AppState,
    middleware::{AgentCaller, CurrentUser},
    AppError, AppResult,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/projects/:key/agent/key",
            get(key_status).post(issue_key).delete(revoke_key),
        )
        .route("/agent/whoami", get(whoami))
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
