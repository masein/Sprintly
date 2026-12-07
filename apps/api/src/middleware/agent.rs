//! `AgentCaller` — the extractor for `/agent/*`.
//!
//! The mirror image of `CurrentUser`: it accepts an agent key (`sla_…`) and
//! nothing else — no session cookie, no JWT, no personal token. And
//! `CurrentUser` accepts everything except an agent key. So which routes an
//! agent can reach is decided by which extractor a handler names, in the
//! handler's own signature.
//!
//! Header only: `Authorization: Bearer sla_…`. No cookie means no CSRF.

use axum::{
    extract::{FromRef, FromRequestParts},
    http::{header, request::Parts},
};

use crate::{
    domain::agents::{self, AgentIdentity},
    infra::AppState,
    middleware::rate_limit,
    AppError,
};

#[derive(Debug, Clone)]
pub struct AgentCaller(pub AgentIdentity);

#[async_trait::async_trait]
impl<S> FromRequestParts<S> for AgentCaller
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let state = AppState::from_ref(state);
        let key = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .map(str::trim)
            .filter(|s| s.starts_with(agents::KEY_PREFIX))
            .ok_or(AppError::Unauthorized)?;
        let identity = agents::authenticate(&state.db, key).await?;
        // A loop syncs after each run and beats once a minute; this is room
        // for that many times over, and a ceiling for a loop gone wrong.
        rate_limit::hit(
            &state,
            &format!("rl:agent:{}", identity.project_id),
            rate_limit::agent_per_min(),
            60,
        )
        .await?;
        Ok(Self(identity))
    }
}
