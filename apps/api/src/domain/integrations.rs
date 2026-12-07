//! Git provider integration: task-key extraction, webhook signature
//! verification, task↔git linking, and per-project provider connections
//! (ADR 0001).

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::json;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{
    domain::{
        git_providers::GitEvent,
        vault::{decrypt, encrypt, ProjectKey},
    },
    AppError, AppResult,
};

/// git_integrations secrets are bound to key version 1, same as webhook
/// signing secrets (see `run_deliver_webhook`).
const KEY_VERSION: i32 = 1;

/// Extract Sprintly task keys (e.g. `DEMO-1`, `WEB2-42`) from free text such as
/// a commit message or PR title. A key is `[A-Z][A-Z0-9]{1,9}-[0-9]+` at a word
/// boundary. Results are de-duplicated, first-seen order preserved.
pub fn parse_task_keys(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < n {
        let boundary = i == 0 || !chars[i - 1].is_ascii_alphanumeric();
        if boundary && chars[i].is_ascii_uppercase() {
            // Project-key prefix: 2..=10 chars of [A-Z][A-Z0-9]*.
            let mut j = i + 1;
            while j < n
                && (j - i) < 10
                && (chars[j].is_ascii_uppercase() || chars[j].is_ascii_digit())
            {
                j += 1;
            }
            let prefix_len = j - i;
            if (2..=10).contains(&prefix_len) && j < n && chars[j] == '-' {
                let mut k = j + 1;
                while k < n && chars[k].is_ascii_digit() {
                    k += 1;
                }
                let has_digits = k > j + 1;
                let after_ok = k == n || !chars[k].is_ascii_alphanumeric();
                if has_digits && after_ok {
                    let key: String = chars[i..k].iter().collect();
                    if !out.contains(&key) {
                        out.push(key);
                    }
                    i = k;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

/// Resolve a task by key and upsert a git link to it, dropping an activity-feed
/// entry when warranted. Returns whether a link was newly created. Unresolved
/// task keys are silently skipped (return `false`).
///
/// `project_scope` restricts resolution to one project — per-integration
/// webhooks pass their project so a connected repo can never link (or move)
/// tasks elsewhere. The legacy global-secret route passes `None`.
#[allow(clippy::too_many_arguments)]
pub async fn link(
    db: &PgPool,
    provider: &str,
    project_scope: Option<Uuid>,
    task_key: &str,
    kind: &str,
    ext_ref: &str,
    url: Option<&str>,
    title: Option<&str>,
    pr_state: Option<&str>,
    sha: Option<&str>,
) -> AppResult<bool> {
    // The URL comes from a webhook payload — signed, but by a secret the
    // project's lead holds — and the UI renders it as a link. Only keep plain
    // http(s) URLs: a `javascript:` one would run script in whoever clicks it
    // (an admin, say), on the app's origin.
    let url = url.map(str::trim).filter(|u| is_http_url(u));
    let task_id: Option<Uuid> = sqlx::query_scalar(
        r#"SELECT id FROM tasks
           WHERE key = $1 AND deleted_at IS NULL
             AND ($2::uuid IS NULL OR project_id = $2)"#,
    )
    .bind(task_key)
    .bind(project_scope)
    .fetch_optional(db)
    .await?;
    let Some(task_id) = task_id else {
        return Ok(false);
    };

    // `xmax = 0` is true when the row was inserted (not updated by ON CONFLICT).
    let inserted: bool = sqlx::query_scalar(
        r#"
        INSERT INTO git_links (id, task_id, provider, kind, external_ref, url, title, state, sha)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
        ON CONFLICT (task_id, provider, kind, external_ref) DO UPDATE
            SET state = EXCLUDED.state, url = EXCLUDED.url,
                title = EXCLUDED.title, sha = COALESCE(EXCLUDED.sha, git_links.sha),
                updated_at = now()
        RETURNING (xmax = 0)
        "#,
    )
    .bind(Uuid::now_v7())
    .bind(task_id)
    .bind(provider)
    .bind(kind)
    .bind(ext_ref)
    .bind(url)
    .bind(title)
    .bind(pr_state)
    .bind(sha)
    .fetch_one(db)
    .await?;

    // Announce a merge whenever it happens, and a link the first time it's
    // seen; repeated open/synchronize events stay quiet. Branches use the
    // generic 'linked' kind (no PR-specific activity row).
    let activity_kind = if pr_state == Some("merged") {
        Some("pr_merged")
    } else if !inserted {
        None
    } else if kind == "commit" {
        Some("commit_linked")
    } else if kind == "branch" {
        Some("linked")
    } else {
        Some("pr_linked")
    };
    if let Some(ak) = activity_kind {
        sqlx::query(
            r#"INSERT INTO task_activity (id, task_id, actor_id, kind, payload)
               VALUES ($1, $2, NULL, $3, $4)"#,
        )
        .bind(Uuid::now_v7())
        .bind(task_id)
        .bind(ak)
        .bind(json!({ "ref": ext_ref, "url": url, "title": title }))
        .execute(db)
        .await?;
    }

    // A merged PR moves its task to the board's done column.
    if pr_state == Some("merged") {
        transition_to_done(db, task_id).await?;
    }

    // Reflect the (possibly new) task state on the provider side.
    queue_status_updates(db, task_id).await?;

    Ok(inserted)
}

/// Move a task into its board's `done` column (status = done), appended to the
/// bottom. No-op if the board has no done column or the task is already there.
async fn transition_to_done(db: &PgPool, task_id: Uuid) -> AppResult<()> {
    let done_col: Option<Uuid> = sqlx::query_scalar(
        r#"
        SELECT bc.id
        FROM   board_columns bc
        JOIN   tasks t ON t.board_id = bc.board_id
        WHERE  t.id = $1 AND bc.category = 'done' AND bc.deleted_at IS NULL
          -- A merged PR doesn't move the agent's card: its own sync does.
          AND  NOT t.is_agent
        ORDER  BY bc.sort_order ASC
        LIMIT  1
        "#,
    )
    .bind(task_id)
    .fetch_optional(db)
    .await?;
    let Some(col) = done_col else {
        return Ok(());
    };

    let moved = sqlx::query(
        r#"
        UPDATE tasks
        SET    column_id = $2,
               status = 'done',
               completed_at = COALESCE(completed_at, now()),
               order_in_column = COALESCE(
                   (SELECT MAX(order_in_column) + 1024
                    FROM tasks WHERE column_id = $2 AND deleted_at IS NULL),
                   1024)
        WHERE  id = $1 AND (status <> 'done' OR column_id <> $2)
        "#,
    )
    .bind(task_id)
    .bind(col)
    .execute(db)
    .await?;

    if moved.rows_affected() > 0 {
        sqlx::query(
            r#"INSERT INTO task_activity (id, task_id, actor_id, kind, payload)
               VALUES ($1, $2, NULL, 'completed', '{"via":"pr_merge"}'::jsonb)"#,
        )
        .bind(Uuid::now_v7())
        .bind(task_id)
        .execute(db)
        .await?;
    }
    Ok(())
}

/// Turn neutral provider events into task links — the shared core that every
/// inbound webhook funnels through (ADR 0001). Branch pushes link by branch
/// name; commits by message (short SHA as the ref, full SHA stored); PR/MR
/// events by `#number` carrying state + head SHA. `scope` confines linking to
/// one project (per-connection webhooks) or `None` (legacy global secret).
/// Returns the count of newly-created links.
pub async fn apply_events(
    db: &PgPool,
    provider: &str,
    scope: Option<Uuid>,
    events: &[GitEvent],
) -> AppResult<usize> {
    let mut linked = 0;
    for event in events {
        match event {
            GitEvent::Push { branch, commits } => {
                if let Some(branch) = branch {
                    for key in parse_task_keys(branch) {
                        if link(
                            db, provider, scope, &key, "branch", branch, None, None, None, None,
                        )
                        .await?
                        {
                            linked += 1;
                        }
                    }
                }
                for c in commits {
                    let short = c.sha.get(..7).unwrap_or(&c.sha);
                    let title = c.message.lines().next().unwrap_or("");
                    for key in parse_task_keys(&c.message) {
                        if link(
                            db,
                            provider,
                            scope,
                            &key,
                            "commit",
                            short,
                            c.url.as_deref(),
                            Some(title),
                            None,
                            Some(&c.sha),
                        )
                        .await?
                        {
                            linked += 1;
                        }
                    }
                }
            }
            GitEvent::PullRequest {
                number,
                title,
                body,
                url,
                state,
                head_sha,
            } => {
                let ext_ref = format!("#{number}");
                let text = format!("{title} {body}");
                for key in parse_task_keys(&text) {
                    if link(
                        db,
                        provider,
                        scope,
                        &key,
                        "pull_request",
                        &ext_ref,
                        url.as_deref(),
                        Some(title),
                        Some(state.as_str()),
                        head_sha.as_deref(),
                    )
                    .await?
                    {
                        linked += 1;
                    }
                }
            }
            // F3: a check/pipeline result stamps the matching links — it never
            // creates one (the commit/PR must already be linked), so it
            // doesn't count toward `linked`.
            GitEvent::CheckStatus { sha, state } => {
                set_check_state(db, scope, sha, state.as_str()).await?;
            }
        }
    }
    Ok(linked)
}

/// Stamp the latest CI check state onto every link (PR head or commit) for a
/// SHA, scoped to one project or all (F3). Returns rows updated.
pub async fn set_check_state(
    db: &PgPool,
    scope: Option<Uuid>,
    sha: &str,
    check_state: &str,
) -> AppResult<u64> {
    let r = sqlx::query(
        r#"
        UPDATE git_links gl
        SET    check_state = $1, updated_at = now()
        FROM   tasks t
        WHERE  gl.task_id = t.id
          AND  gl.sha = $2
          AND  ($3::uuid IS NULL OR t.project_id = $3)
        "#,
    )
    .bind(check_state)
    .bind(sha)
    .bind(scope)
    .execute(db)
    .await?;
    Ok(r.rows_affected())
}

// ─── per-project provider connections (ADR 0001) ────────────────────────────

/// Public shape of a connection — secrets stay out; callers learn only
/// whether they're set.
#[derive(Debug, Serialize, FromRow)]
pub struct GitIntegration {
    pub id: Uuid,
    pub project_id: Uuid,
    pub provider: String,
    pub repo: String,
    pub base_url: Option<String>,
    pub status_enabled: bool,
    pub has_webhook_secret: bool,
    pub has_api_token: bool,
    pub created_at: DateTime<Utc>,
}

const INTEGRATION_COLS: &str = r#"
    id, project_id, provider, repo, base_url, status_enabled,
    (webhook_secret_ct IS NOT NULL) AS has_webhook_secret,
    (api_token_ct IS NOT NULL) AS has_api_token,
    created_at
"#;

pub async fn list_integrations(db: &PgPool, project_id: Uuid) -> AppResult<Vec<GitIntegration>> {
    let rows = sqlx::query_as(&format!(
        "SELECT {INTEGRATION_COLS} FROM git_integrations WHERE project_id = $1 ORDER BY created_at"
    ))
    .bind(project_id)
    .fetch_all(db)
    .await?;
    Ok(rows)
}

/// Create a connection. Secrets are encrypted with the project key
/// (AAD = integration id) before they touch the table.
#[allow(clippy::too_many_arguments)]
pub async fn create_integration(
    db: &PgPool,
    master_key: &[u8; 32],
    project_id: Uuid,
    provider: &str,
    repo: &str,
    base_url: Option<&str>,
    webhook_secret: Option<&str>,
    api_token: Option<&str>,
    status_enabled: bool,
    created_by: Option<Uuid>,
) -> AppResult<GitIntegration> {
    let id = Uuid::now_v7();
    let key = ProjectKey::derive(master_key, project_id, KEY_VERSION);
    let ws = webhook_secret
        .map(|s| encrypt(&key, s.as_bytes(), id.as_bytes()))
        .transpose()?;
    let at = api_token
        .map(|s| encrypt(&key, s.as_bytes(), id.as_bytes()))
        .transpose()?;

    let row = sqlx::query_as(&format!(
        r#"
        INSERT INTO git_integrations
            (id, project_id, provider, repo, base_url,
             webhook_secret_ct, webhook_secret_nonce, api_token_ct, api_token_nonce,
             status_enabled, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
        RETURNING {INTEGRATION_COLS}
        "#
    ))
    .bind(id)
    .bind(project_id)
    .bind(provider)
    .bind(repo)
    .bind(base_url)
    .bind(ws.as_ref().map(|(ct, _)| ct.as_slice()))
    .bind(ws.as_ref().map(|(_, n)| n.as_slice()))
    .bind(at.as_ref().map(|(ct, _)| ct.as_slice()))
    .bind(at.as_ref().map(|(_, n)| n.as_slice()))
    .bind(status_enabled)
    .bind(created_by)
    .fetch_one(db)
    .await
    .map_err(|e| {
        if matches!(&e, sqlx::Error::Database(db) if db.is_unique_violation()) {
            AppError::Conflict("that repo is already connected to this project".into())
        } else {
            e.into()
        }
    })?;
    Ok(row)
}

pub async fn delete_integration(db: &PgPool, id: Uuid, project_id: Uuid) -> AppResult<()> {
    let r = sqlx::query(r#"DELETE FROM git_integrations WHERE id = $1 AND project_id = $2"#)
        .bind(id)
        .bind(project_id)
        .execute(db)
        .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(())
}

/// Mint a fresh webhook secret: 32 random bytes, hex — easy to paste into a
/// provider's webhook form.
pub fn mint_webhook_secret() -> String {
    use rand::RngCore;
    let mut raw = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut raw);
    let mut s = String::with_capacity(64);
    for b in raw {
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Update the mutable bits of a connection. `api_token: Some(None)` clears
/// the token; `Some(Some(t))` re-encrypts; `None` leaves it alone.
pub async fn update_integration(
    db: &PgPool,
    master_key: &[u8; 32],
    id: Uuid,
    project_id: Uuid,
    api_token: Option<Option<&str>>,
    status_enabled: Option<bool>,
) -> AppResult<GitIntegration> {
    if let Some(token) = api_token {
        let enc = token
            .map(|t| {
                let key = ProjectKey::derive(master_key, project_id, KEY_VERSION);
                encrypt(&key, t.as_bytes(), id.as_bytes())
            })
            .transpose()?;
        sqlx::query(
            r#"UPDATE git_integrations
               SET api_token_ct = $3, api_token_nonce = $4, updated_at = now()
               WHERE id = $1 AND project_id = $2"#,
        )
        .bind(id)
        .bind(project_id)
        .bind(enc.as_ref().map(|(ct, _)| ct.as_slice()))
        .bind(enc.as_ref().map(|(_, n)| n.as_slice()))
        .execute(db)
        .await?;
    }
    if let Some(enabled) = status_enabled {
        sqlx::query(
            r#"UPDATE git_integrations SET status_enabled = $3, updated_at = now()
               WHERE id = $1 AND project_id = $2"#,
        )
        .bind(id)
        .bind(project_id)
        .bind(enabled)
        .execute(db)
        .await?;
    }
    let row: Option<GitIntegration> = sqlx::query_as(&format!(
        "SELECT {INTEGRATION_COLS} FROM git_integrations WHERE id = $1 AND project_id = $2"
    ))
    .bind(id)
    .bind(project_id)
    .fetch_optional(db)
    .await?;
    row.ok_or(AppError::NotFound)
}

/// Decrypt the webhook secret of an integration, with its project id.
/// `None` secret if the row exists but has no secret stored.
pub async fn decrypt_webhook_secret(
    db: &PgPool,
    master_key: &[u8; 32],
    integration_id: Uuid,
) -> AppResult<(Uuid, Option<String>)> {
    // (project_id, webhook_secret_ct, webhook_secret_nonce)
    type SecretRow = (Uuid, Option<Vec<u8>>, Option<Vec<u8>>);
    let row: Option<SecretRow> = sqlx::query_as(
        r#"SELECT project_id, webhook_secret_ct, webhook_secret_nonce
           FROM git_integrations WHERE id = $1"#,
    )
    .bind(integration_id)
    .fetch_optional(db)
    .await?;
    let Some((project_id, ct, nonce)) = row else {
        return Err(AppError::NotFound);
    };
    let (Some(ct), Some(nonce)) = (ct, nonce) else {
        return Ok((project_id, None));
    };
    let key = ProjectKey::derive(master_key, project_id, KEY_VERSION);
    let plain = decrypt(&key, &ct, &nonce, integration_id.as_bytes())?;
    let secret = String::from_utf8(plain)
        .map_err(|_| AppError::Crypto("webhook secret is not valid utf-8"))?;
    Ok((project_id, Some(secret)))
}

/// Decrypt the API token of an integration. `None` if no token is stored.
pub async fn decrypt_api_token(
    db: &PgPool,
    master_key: &[u8; 32],
    integration_id: Uuid,
) -> AppResult<Option<String>> {
    // (project_id, api_token_ct, api_token_nonce)
    type TokenRow = (Uuid, Option<Vec<u8>>, Option<Vec<u8>>);
    let row: Option<TokenRow> = sqlx::query_as(
        r#"SELECT project_id, api_token_ct, api_token_nonce
           FROM git_integrations WHERE id = $1"#,
    )
    .bind(integration_id)
    .fetch_optional(db)
    .await?;
    let Some((project_id, Some(ct), Some(nonce))) = row else {
        return Ok(None);
    };
    let key = ProjectKey::derive(master_key, project_id, KEY_VERSION);
    let plain = decrypt(&key, &ct, &nonce, integration_id.as_bytes())?;
    Ok(Some(String::from_utf8(plain).map_err(|_| {
        AppError::Crypto("api token is not valid utf-8")
    })?))
}

/// Enqueue one `push_commit_status` job for the task if its project has a
/// status-enabled integration and the task has linked SHAs. The job is
/// self-contained (payload = task id); the runner reads current state, so
/// rapid successive moves collapse into "whatever is true at run time".
pub async fn queue_status_updates(db: &PgPool, task_id: Uuid) -> AppResult<()> {
    let eligible: bool = sqlx::query_scalar(
        r#"
        SELECT EXISTS (
            SELECT 1
            FROM   tasks t
            JOIN   git_integrations gi
                   ON gi.project_id = t.project_id AND gi.status_enabled
                      AND gi.api_token_ct IS NOT NULL
            JOIN   git_links gl ON gl.task_id = t.id AND gl.sha IS NOT NULL
            WHERE  t.id = $1 AND t.deleted_at IS NULL
        )
        "#,
    )
    .bind(task_id)
    .fetch_one(db)
    .await?;
    if !eligible {
        return Ok(());
    }
    sqlx::query(r#"INSERT INTO jobs (id, kind, payload) VALUES ($1, 'push_commit_status', $2)"#)
        .bind(Uuid::now_v7())
        .bind(json!({ "task_id": task_id }))
        .execute(db)
        .await?;
    Ok(())
}

/// `http://` or `https://` (any case) — the only link schemes we store.
fn is_http_url(u: &str) -> bool {
    let lower = u.get(..8).unwrap_or(u).to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_http_links_are_kept() {
        assert!(is_http_url("https://github.com/acme/app/pull/5"));
        assert!(is_http_url("HTTP://gitlab.internal/x"));
        for bad in [
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "data:text/html,<script>",
            "vbscript:x",
            "//evil.example/x",
            "",
        ] {
            assert!(!is_http_url(bad), "{bad}");
        }
    }

    #[test]
    fn extracts_keys_at_boundaries() {
        assert_eq!(
            parse_task_keys("Fix DEMO-1 and WEB2-42 in this PR"),
            vec!["DEMO-1", "WEB2-42"]
        );
    }

    #[test]
    fn dedupes_and_ignores_noise() {
        // lowercase, glued, and over-long prefixes don't match.
        assert_eq!(
            parse_task_keys("DEMO-1 demo-2 xDEMO-3 DEMO-1 TOOLONGPREFIXX-9"),
            vec!["DEMO-1"]
        );
    }

    #[test]
    fn needs_digits_after_dash() {
        assert_eq!(
            parse_task_keys("not a key: ABC- or ABC-x"),
            Vec::<String>::new()
        );
    }
}
