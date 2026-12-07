//! The project's agent (F19-B): its identity and its key.
//!
//! One agent per project. It acts as a user row of its own (`users.kind =
//! 'agent'`) so activity, comments and avatars work unchanged — but it is not
//! a person: no login, no membership, no place in people lists.
//!
//! The key is `sla_` + base64url(no padding) of 32 random bytes, shown once.
//! The database keeps sha256 of the raw bytes. It is deliberately not a
//! personal API token (`slt_`): those belong to a person and reach everything
//! that person can. An agent key reaches `/agent/*` for one project. The
//! ordinary auth extractor never reads `project_agents`, so the key is useless
//! anywhere else by construction rather than by a check someone could forget.
//!
//! Issuing the first key is what sets the agent up: its user, its board (four
//! columns), its record. Issuing again rotates — the old key dies in the same
//! statement. Revoking clears the hash and keeps everything else.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Utc};
use rand::RngCore;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{AppError, AppResult};

pub const KEY_PREFIX: &str = "sla_";
pub const DEFAULT_NAME: &str = "autoloop";
pub const BOARD_NAME: &str = "Agent workstreams";

/// The agent board's columns, left to right: (name, category).
pub const COLUMNS: [(&str, &str); 4] = [
    ("Planned", "todo"),
    ("In progress", "in_progress"),
    ("Verification", "review"),
    ("Done", "done"),
];

/// Seconds without a heartbeat before the agent is shown as stale rather than
/// live. A loop beats once a minute, so the default forgives four misses.
pub fn stale_after_s() -> i64 {
    stale_after_from(
        std::env::var("SPRINTLY_AGENT_STALE_AFTER_S")
            .ok()
            .as_deref(),
    )
}

/// The variable as read: a positive whole number of seconds, or the default for
/// anything else (unset, blank, zero, negative, not a number).
fn stale_after_from(raw: Option<&str>) -> i64 {
    raw.and_then(|v| v.trim().parse().ok())
        .filter(|v| *v > 0)
        .unwrap_or(300)
}

/// What a lead sees about the agent's credential — never the hash, never the
/// key.
#[derive(Debug, Serialize, FromRow)]
pub struct AgentSummary {
    pub name: String,
    pub handle: String,
    pub has_key: bool,
    pub key_created_at: Option<DateTime<Utc>>,
    pub key_created_by: Option<String>,
    pub key_last_used_at: Option<DateTime<Utc>>,
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().into()
}

/// A fresh key: plaintext for the lead (once), hash for the database.
pub fn mint() -> (String, [u8; 32]) {
    let mut raw = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut raw);
    (
        format!("{KEY_PREFIX}{}", URL_SAFE_NO_PAD.encode(raw)),
        sha256(&raw),
    )
}

/// Hash a presented key. None for anything not shaped like ours.
pub fn hash_presented(key: &str) -> Option<[u8; 32]> {
    let raw = URL_SAFE_NO_PAD.decode(key.strip_prefix(KEY_PREFIX)?).ok()?;
    (raw.len() == 32).then(|| sha256(&raw))
}

/// A display name for the agent: trimmed, 1–40 characters.
pub fn clean_name(name: Option<&str>) -> AppResult<Option<String>> {
    let Some(name) = name else { return Ok(None) };
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 40 {
        return Err(AppError::BadRequest("agent name must be 1–40 chars".into()));
    }
    Ok(Some(name.to_string()))
}

pub async fn summary(db: &PgPool, project_id: Uuid) -> AppResult<Option<AgentSummary>> {
    let row = sqlx::query_as(
        r#"SELECT a.name, u.handle, a.key_hash IS NOT NULL AS has_key,
                  a.key_created_at, by.handle AS key_created_by, a.key_last_used_at
           FROM project_agents a
           JOIN users u ON u.id = a.user_id
           LEFT JOIN users by ON by.id = a.key_created_by
           WHERE a.project_id = $1"#,
    )
    .bind(project_id)
    .fetch_optional(db)
    .await?;
    Ok(row)
}

/// Create the agent's user, board and record if the project has none yet.
/// Idempotent; runs inside the caller's transaction, which already holds the
/// project row lock.
async fn ensure_agent(
    tx: &mut Transaction<'_, Postgres>,
    project_id: Uuid,
    project_key: &str,
) -> AppResult<()> {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM project_agents WHERE project_id = $1)")
            .bind(project_id)
            .fetch_one(&mut **tx)
            .await?;
    if exists {
        return Ok(());
    }

    // The user. The address is under `.invalid` (RFC 2606), so it can never
    // match a real sign-in or SSO identity; the password hash is not a hash.
    let user_id = Uuid::now_v7();
    let base = format!("agent-{}", project_key.to_lowercase());
    let taken: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE lower(handle) = $1)")
            .bind(&base)
            .fetch_one(&mut **tx)
            .await?;
    let handle = if taken {
        format!("{base}-{}", &user_id.simple().to_string()[26..])
    } else {
        base
    };
    sqlx::query(
        r#"INSERT INTO users (id, email, handle, display_name, password_hash, role, status, kind)
           VALUES ($1, $2, $3, $4, '!', 'viewer', 'active', 'agent')"#,
    )
    .bind(user_id)
    .bind(format!("agent-{}@agents.invalid", project_id.simple()))
    .bind(&handle)
    .bind(DEFAULT_NAME)
    .execute(&mut **tx)
    .await?;

    // The board, unless F19-A's fixtures or an earlier agent left one.
    let board: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM boards WHERE project_id = $1 AND kind = 'agent' AND deleted_at IS NULL",
    )
    .bind(project_id)
    .fetch_optional(&mut **tx)
    .await?;
    if board.is_none() {
        let board_id = Uuid::now_v7();
        sqlx::query("INSERT INTO boards (id, project_id, name, kind) VALUES ($1, $2, $3, 'agent')")
            .bind(board_id)
            .bind(project_id)
            .bind(BOARD_NAME)
            .execute(&mut **tx)
            .await?;
        for (i, (name, category)) in COLUMNS.iter().enumerate() {
            sqlx::query(
                r#"INSERT INTO board_columns (id, board_id, name, category, sort_order)
                   VALUES ($1, $2, $3, $4, $5)"#,
            )
            .bind(Uuid::now_v7())
            .bind(board_id)
            .bind(name)
            .bind(category)
            .bind((i as f64 + 1.0) * 1024.0)
            .execute(&mut **tx)
            .await?;
        }
    }

    sqlx::query("INSERT INTO project_agents (project_id, user_id) VALUES ($1, $2)")
        .bind(project_id)
        .bind(user_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Issue a key: sets the agent up on first use, rotates after that. Returns
/// the summary and the plaintext — the only time it exists outside the
/// caller's hands.
pub async fn issue_key(
    db: &PgPool,
    project_id: Uuid,
    project_key: &str,
    name: Option<&str>,
    issued_by: Uuid,
) -> AppResult<(AgentSummary, String)> {
    let (plaintext, hash) = mint();
    let mut tx = db.begin().await?;
    // Serialise on the project row: two leads clicking at once get two keys in
    // turn, not two agents.
    sqlx::query("SELECT 1 FROM projects WHERE id = $1 FOR UPDATE")
        .bind(project_id)
        .execute(&mut *tx)
        .await?;
    ensure_agent(&mut tx, project_id, project_key).await?;
    let user_id: Uuid = sqlx::query_scalar(
        r#"UPDATE project_agents
              SET key_hash = $2, key_created_at = now(), key_created_by = $3,
                  key_last_used_at = NULL, name = COALESCE($4, name)
            WHERE project_id = $1
        RETURNING user_id"#,
    )
    .bind(project_id)
    .bind(hash.as_slice())
    .bind(issued_by)
    .bind(name)
    .fetch_one(&mut *tx)
    .await?;
    if let Some(name) = name {
        sqlx::query("UPDATE users SET display_name = $2 WHERE id = $1")
            .bind(user_id)
            .bind(name)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let summary = summary(db, project_id).await?.ok_or(AppError::NotFound)?;
    Ok((summary, plaintext))
}

/// Revoke = forget the hash. Immediate: the next lookup misses. The agent's
/// board and history stay.
pub async fn revoke_key(db: &PgPool, project_id: Uuid) -> AppResult<()> {
    let r = sqlx::query(
        r#"UPDATE project_agents SET key_hash = NULL
            WHERE project_id = $1 AND key_hash IS NOT NULL"#,
    )
    .bind(project_id)
    .execute(db)
    .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(())
}

/// Who a valid key speaks for.
#[derive(Debug, Clone, FromRow)]
pub struct AgentIdentity {
    pub project_id: Uuid,
    pub project_key: String,
    pub project_name: String,
    pub archived: bool,
    pub user_id: Uuid,
    pub name: String,
}

/// Resolve a presented key. Every failure is `Unauthorized`: wrong shape,
/// unknown or revoked key, deleted project.
pub async fn authenticate(db: &PgPool, presented: &str) -> AppResult<AgentIdentity> {
    let hash = hash_presented(presented).ok_or(AppError::Unauthorized)?;
    let identity: AgentIdentity = sqlx::query_as(
        r#"UPDATE project_agents a
              SET key_last_used_at = now()
             FROM projects p
            WHERE a.key_hash = $1 AND p.id = a.project_id AND p.deleted_at IS NULL
        RETURNING a.project_id, p.key AS project_key, p.name AS project_name,
                  p.archived_at IS NOT NULL AS archived, a.user_id, a.name"#,
    )
    .bind(hash.as_slice())
    .fetch_optional(db)
    .await?
    .ok_or(AppError::Unauthorized)?;
    Ok(identity)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mint_hash_round_trip() {
        let (plaintext, hash) = mint();
        assert!(plaintext.starts_with(KEY_PREFIX));
        assert_eq!(hash_presented(&plaintext), Some(hash));
    }

    #[test]
    fn other_shapes_do_not_hash() {
        let (plaintext, _) = mint();
        // A personal token's prefix on the same bytes is not an agent key.
        assert!(hash_presented(&plaintext.replacen("sla_", "slt_", 1)).is_none());
        assert!(hash_presented("sla_").is_none());
        assert!(hash_presented("sla_not base64!").is_none());
        assert!(hash_presented(&format!("sla_{}", URL_SAFE_NO_PAD.encode([0u8; 16]))).is_none());
    }

    #[test]
    fn names_are_trimmed_and_bounded() {
        assert_eq!(clean_name(None).unwrap(), None);
        assert_eq!(
            clean_name(Some("  autoloop ")).unwrap().as_deref(),
            Some("autoloop")
        );
        assert!(clean_name(Some("   ")).is_err());
        assert!(clean_name(Some(&"x".repeat(41))).is_err());
    }

    #[test]
    fn stale_after_is_a_positive_number_of_seconds_or_the_default() {
        assert_eq!(stale_after_from(None), 300);
        assert_eq!(stale_after_from(Some(" 90 ")), 90);
        for bad in ["", "0", "-5", "soon", "1.5"] {
            assert_eq!(stale_after_from(Some(bad)), 300, "{bad:?}");
        }
    }
}
