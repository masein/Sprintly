//! In-app notifications: `@mention` parsing and the `notify` fan-out helper.
//!
//! Notifications are written with runtime queries (no compile-time `.sqlx`
//! cache needed) and pushed live over the existing WS layer via
//! `Event::NotificationCreated`, which the socket delivers only to the target
//! user.

use deadpool_redis::Pool;
use sqlx::PgPool;
use uuid::Uuid;

use crate::infra::events::{publish, Event};
use crate::AppResult;

fn is_handle_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Extract `@handle` mentions from text. Handles are 3–32 chars of
/// `[A-Za-z0-9_]`. An `@` glued to a preceding word char (e.g. inside an email
/// address) is ignored. Results are lowercased and de-duplicated, preserving
/// first-seen order.
pub fn parse_mentions(body: &str) -> Vec<String> {
    let chars: Vec<char> = body.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '@' && (i == 0 || !is_handle_char(chars[i - 1])) {
            let mut j = i + 1;
            let mut handle = String::new();
            while j < chars.len() && is_handle_char(chars[j]) {
                handle.push(chars[j]);
                j += 1;
            }
            if (3..=32).contains(&handle.len()) {
                let lower = handle.to_lowercase();
                if !out.contains(&lower) {
                    out.push(lower);
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }
    out
}

/// Mentions present in `new` but not in `old` — the set to notify when a
/// text is edited, so re-saving a description doesn't re-ping everyone
/// already mentioned in it.
pub fn new_mentions(old: &str, new: &str) -> Vec<String> {
    let before = parse_mentions(old);
    parse_mentions(new)
        .into_iter()
        .filter(|h| !before.contains(h))
        .collect()
}

/// Resolve mention handles (lowercased) to active users' ids.
pub async fn resolve_handles(db: &PgPool, handles: &[String]) -> AppResult<Vec<Uuid>> {
    if handles.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<Uuid> = sqlx::query_scalar(
        r#"SELECT id FROM users
           WHERE lower(handle) = ANY($1) AND deleted_at IS NULL AND status = 'active'
             AND kind = 'human'"#,
    )
    .bind(handles)
    .fetch_all(db)
    .await?;
    Ok(ids)
}

/// Create a notification for `recipient` and push a live event. No-op when the
/// recipient is the actor (you don't get notified about your own actions). The
/// DB write is authoritative; the WS push is best-effort.
#[allow(clippy::too_many_arguments)]
pub async fn notify(
    db: &PgPool,
    redis: &Pool,
    recipient: Uuid,
    actor: Uuid,
    kind: &str,
    title: &str,
    body: Option<&str>,
    link: Option<&str>,
    task_id: Option<Uuid>,
) -> AppResult<()> {
    if recipient == actor {
        return Ok(());
    }
    deliver(
        db,
        redis,
        recipient,
        Some(actor),
        kind,
        title,
        body,
        link,
        task_id,
    )
    .await
}

/// Write one notification and push its live event. `actor` is `None` when the
/// recipient must not learn who caused it — an anonymous retro note.
#[allow(clippy::too_many_arguments)]
async fn deliver(
    db: &PgPool,
    redis: &Pool,
    recipient: Uuid,
    actor: Option<Uuid>,
    kind: &str,
    title: &str,
    body: Option<&str>,
    link: Option<&str>,
    task_id: Option<Uuid>,
) -> AppResult<()> {
    let id = Uuid::now_v7();
    sqlx::query(
        r#"
        INSERT INTO notifications (id, user_id, actor_id, kind, title, body, link, task_id)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        "#,
    )
    .bind(id)
    .bind(recipient)
    .bind(actor)
    .bind(kind)
    .bind(title)
    .bind(body)
    .bind(link)
    .bind(task_id)
    .execute(db)
    .await?;

    // Hand the email off to the job queue rather than sending here: the HTTP
    // request shouldn't wait on a mail server, and the queue already gives us
    // retries with backoff and at-most-one-worker-per-row. The worker decides
    // whether to actually send, so a preference changed a second from now is
    // still respected.
    if let Err(e) = sqlx::query(
        r#"INSERT INTO jobs (id, kind, payload) VALUES ($1, 'send_notification_email', $2)"#,
    )
    .bind(Uuid::now_v7())
    .bind(serde_json::json!({ "notification_id": id }))
    .execute(db)
    .await
    {
        // A notification that exists in-app but never emails is a far better
        // outcome than a failed comment post, so this never propagates.
        tracing::warn!(error = %e, %recipient, "could not enqueue notification email");
    }

    publish(
        redis,
        &Event::NotificationCreated {
            user_id: recipient,
            notification_id: id,
        },
    )
    .await;
    Ok(())
}

/// Tell the people a retrospective's text names that they were mentioned
/// (QA report 7). `handles` come from [`parse_mentions`] or [`new_mentions`].
///
/// Only people who can open the retro hear about it — the project's members
/// and global admins; a notification that links to a page its reader cannot
/// see is noise. The author is never notified about their own text. With
/// `anonymous`, the notification carries no actor: an anonymous note must not
/// name its writer through the inbox either.
///
/// Best-effort, like every other fan-out: the note or summary is already
/// saved, and a notification that fails must not undo it.
pub async fn notify_retro_mentions(
    db: &PgPool,
    redis: &Pool,
    sprint_id: Uuid,
    author: Uuid,
    anonymous: bool,
    handles: &[String],
    text: &str,
) {
    if handles.is_empty() {
        return;
    }
    let found: Result<Option<(Uuid, String)>, sqlx::Error> =
        sqlx::query_as("SELECT project_id, name FROM sprints WHERE id = $1")
            .bind(sprint_id)
            .fetch_optional(db)
            .await;
    let Ok(Some((project_id, sprint_name))) = found else {
        return;
    };
    let recipients: Vec<Uuid> = sqlx::query_scalar(
        r#"SELECT u.id FROM users u
           WHERE lower(u.handle) = ANY($1) AND u.deleted_at IS NULL
             AND u.status = 'active' AND u.kind = 'human'
             AND (u.role = 'admin' OR EXISTS (
                    SELECT 1 FROM project_members pm
                    WHERE pm.project_id = $2 AND pm.user_id = u.id))"#,
    )
    .bind(handles)
    .bind(project_id)
    .fetch_all(db)
    .await
    .unwrap_or_default();

    let title = format!("You were mentioned in the {sprint_name} retrospective");
    let link = format!("/sprints/{sprint_id}/retro");
    let snippet: String = text.chars().take(140).collect();
    for recipient in recipients {
        if recipient == author {
            continue;
        }
        let actor = if anonymous { None } else { Some(author) };
        if let Err(e) = deliver(
            db,
            redis,
            recipient,
            actor,
            "mention",
            &title,
            Some(&snippet),
            Some(&link),
            None,
        )
        .await
        {
            tracing::warn!(error = %e, %recipient, "could not notify a retro mention");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_simple_mentions() {
        assert_eq!(
            parse_mentions("hey @alice and @bob_2"),
            vec!["alice", "bob_2"]
        );
    }

    #[test]
    fn dedupes_case_insensitively_keeps_order() {
        assert_eq!(
            parse_mentions("@Alice @alice @ALICE @carol"),
            vec!["alice", "carol"]
        );
    }

    #[test]
    fn ignores_emails_and_short_handles() {
        // glued to a word char (email) → ignored; "@ab" too short.
        assert_eq!(
            parse_mentions("mail me@example.com or @ab"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn stops_at_punctuation() {
        assert_eq!(parse_mentions("ping @dave, thanks!"), vec!["dave"]);
    }

    #[test]
    fn new_mentions_only_reports_added_handles() {
        assert_eq!(
            new_mentions("cc @alice", "cc @alice — also @bob_2 please"),
            vec!["bob_2"]
        );
    }

    #[test]
    fn new_mentions_ignores_case_and_removals() {
        // @Alice was already there (case-insensitively); dropping @carol
        // notifies no one.
        assert_eq!(
            new_mentions("@Alice and @carol", "@alice only"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn new_mentions_from_empty_is_all_of_them() {
        assert_eq!(new_mentions("", "@alice @bob_2"), vec!["alice", "bob_2"]);
    }
}
