//! The agent board (F19) — a second board in a project that mirrors an
//! autonomous agent's roadmap. One-way: the agent's ingest writes it, people
//! read it and may comment.
//!
//! Two rules live here, and every handler that writes a task, a column or an
//! epic on a person's behalf calls one of them:
//!
//!   • a person cannot change what the agent owns (its tasks, its board's
//!     columns, its workstream epics);
//!   • a person's task cannot be moved onto the agent board, hung under an
//!     agent task, or filed in an agent epic.
//!
//! The answer is `409 conflict` with a sentence, the same shape as "project is
//! archived": the caller has the right, the thing is just not editable here.
//!
//! Reads are filtered in SQL (`NOT is_agent`) where a human view scans a whole
//! project. `tasks.is_agent` is denormalised from `boards.kind` by a trigger,
//! so no query needs the join.

use sqlx::PgExecutor;
use uuid::Uuid;

use crate::{AppError, AppResult};

pub const READ_ONLY: &str = "The agent owns this. It's read-only here; leave a comment instead.";

fn read_only() -> AppError {
    AppError::Conflict(READ_ONLY.into())
}

fn refuse(is_agent: Option<bool>) -> AppResult<()> {
    if is_agent == Some(true) {
        return Err(read_only());
    }
    Ok(())
}

/// Refuse when the task is the agent's. A task that doesn't exist passes —
/// the caller's own lookup is what answers 404.
pub async fn forbid_task(db: impl PgExecutor<'_>, task_id: Uuid) -> AppResult<()> {
    let hit: Option<bool> = sqlx::query_scalar("SELECT is_agent FROM tasks WHERE id = $1")
        .bind(task_id)
        .fetch_optional(db)
        .await?;
    refuse(hit)
}

/// Same, by key within a project. Sees soft-deleted tasks too, so restoring
/// one is covered.
pub async fn forbid_task_key(
    db: impl PgExecutor<'_>,
    project_id: Uuid,
    task_key: &str,
) -> AppResult<()> {
    forbid_any_task_key(db, project_id, std::slice::from_ref(&task_key.to_string())).await
}

/// Refuse when any of the keys names an agent task (bulk operations).
pub async fn forbid_any_task_key(
    db: impl PgExecutor<'_>,
    project_id: Uuid,
    task_keys: &[String],
) -> AppResult<()> {
    let hit: bool = sqlx::query_scalar(
        r#"SELECT EXISTS(SELECT 1 FROM tasks
                          WHERE project_id = $1 AND key = ANY($2) AND is_agent)"#,
    )
    .bind(project_id)
    .bind(task_keys)
    .fetch_one(db)
    .await?;
    refuse(Some(hit))
}

/// Refuse when the board is the agent's.
pub async fn forbid_board(db: impl PgExecutor<'_>, board_id: Uuid) -> AppResult<()> {
    let hit: Option<bool> = sqlx::query_scalar("SELECT kind = 'agent' FROM boards WHERE id = $1")
        .bind(board_id)
        .fetch_optional(db)
        .await?;
    refuse(hit)
}

/// Refuse when the column sits on the agent board.
pub async fn forbid_column(db: impl PgExecutor<'_>, column_id: Uuid) -> AppResult<()> {
    let hit: Option<bool> = sqlx::query_scalar(
        r#"SELECT b.kind = 'agent' FROM board_columns bc
           JOIN boards b ON b.id = bc.board_id WHERE bc.id = $1"#,
    )
    .bind(column_id)
    .fetch_optional(db)
    .await?;
    refuse(hit)
}

/// Refuse when the epic is one of the agent's workstreams.
pub async fn forbid_epic(db: impl PgExecutor<'_>, epic_id: Uuid) -> AppResult<()> {
    let hit: Option<bool> = sqlx::query_scalar("SELECT is_agent FROM epics WHERE id = $1")
        .bind(epic_id)
        .fetch_optional(db)
        .await?;
    refuse(hit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_known_agent_row_is_refused() {
        assert!(refuse(None).is_ok());
        assert!(refuse(Some(false)).is_ok());
        assert!(matches!(refuse(Some(true)), Err(AppError::Conflict(m)) if m == READ_ONLY));
    }
}
