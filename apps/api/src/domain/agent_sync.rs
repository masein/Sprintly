//! The agent's ingest (F19-C): one snapshot in, the agent board made to match.
//!
//! The agent's own files are the source of truth, so the contract is a
//! snapshot, not a stream of changes: "here is the loop's state, here are the
//! workstreams in roadmap order, here are the tasks of the ones I have open".
//! Sending the same snapshot twice changes no task and no workstream the
//! second time — no row touched, no activity logged — only the "last synced"
//! clock moves.
//!
//! A workstream's `tasks` is either absent or authoritative:
//!   • absent — "I am not telling you about this one's tasks": they are left
//!     exactly as they are. That is every milestone but the current one in an
//!     ordinary sync (the agent only holds detail for what it is working on).
//!   • present — the complete list, in order. Tasks we hold under that
//!     workstream that are not in it are removed (soft-deleted).
//! Backfilling finished milestones is therefore not a second endpoint: it is
//! a snapshot where the archived workstreams carry their tasks too.
//!
//! Workstreams that a snapshot does not mention are left alone.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{
    domain::{agents::AgentIdentity, tasks as task_domain},
    infra::events::Event,
    AppError, AppResult,
};

pub const LOOP_STATUSES: [&str; 6] = [
    "running",
    "blocked",
    "waiting_merge",
    "sleeping",
    "stopped",
    "finished",
];
/// Workstream statuses and task states share one vocabulary — the agent
/// board's four columns.
pub const STATES: [&str; 4] = ["planned", "in_progress", "verification", "done"];

pub const MAX_WORKSTREAMS: usize = 200;
pub const MAX_TASKS_PER_WORKSTREAM: usize = 500;
pub const MAX_QUESTIONS: usize = 50;

/// The column category a state lands in.
pub fn category_of(state: &str) -> &'static str {
    match state {
        "in_progress" => "in_progress",
        "verification" => "review",
        "done" => "done",
        _ => "todo",
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Question {
    pub id: String,
    pub text: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LoopState {
    pub status: String,
    pub milestone: Option<String>,
    pub stage: Option<String>,
    pub detail: Option<String>,
    pub branch: Option<String>,
    pub pr_url: Option<String>,
    #[serde(default)]
    pub questions: Vec<Question>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TaskIn {
    #[serde(rename = "ref")]
    pub r#ref: String,
    pub title: String,
    pub state: String,
    #[serde(default)]
    pub reopened: bool,
    pub description: Option<String>,
    pub notes: Option<String>,
    pub model: Option<String>,
    pub verified: Option<String>,
}

impl TaskIn {
    /// What the agent knows that has no column of its own. Empty fields are
    /// left out so two snapshots that mean the same thing compare equal.
    fn meta(&self) -> Value {
        let mut m = serde_json::Map::new();
        if self.reopened {
            m.insert("reopened".into(), json!(true));
        }
        for (k, v) in [
            ("notes", &self.notes),
            ("model", &self.model),
            ("verified", &self.verified),
        ] {
            if let Some(v) = v.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                m.insert(k.into(), json!(v));
            }
        }
        Value::Object(m)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct WorkstreamIn {
    #[serde(rename = "ref")]
    pub r#ref: String,
    pub title: String,
    pub status: String,
    /// Absent = leave this workstream's tasks alone. Present = the full list.
    pub tasks: Option<Vec<TaskIn>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Snapshot {
    #[serde(rename = "loop")]
    pub loop_state: LoopState,
    #[serde(default)]
    pub workstreams: Vec<WorkstreamIn>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Heartbeat {
    pub status: String,
    pub milestone: Option<String>,
    pub stage: Option<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct SyncResult {
    pub workstreams: usize,
    pub created: usize,
    pub updated: usize,
    pub moved: usize,
    pub removed: usize,
    pub unchanged: usize,
}

fn invalid(msg: impl Into<String>) -> AppError {
    AppError::Validation(msg.into())
}

/// A ref is the agent's own identifier: `M14`, `M14.T3`. Letters, digits and
/// `. _ -`, starting with a letter or digit, at most 40 characters.
pub fn valid_ref(r: &str) -> bool {
    let mut chars = r.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && r.len() <= 40
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn check_text(what: &str, v: &Option<String>, max: usize) -> AppResult<()> {
    if v.as_ref().is_some_and(|s| s.chars().count() > max) {
        return Err(invalid(format!("{what} is longer than {max} characters")));
    }
    Ok(())
}

fn check_title(what: &str, title: &str) -> AppResult<()> {
    let n = title.trim().chars().count();
    if n == 0 || n > 200 {
        return Err(invalid(format!("{what}: title must be 1–200 characters")));
    }
    Ok(())
}

pub fn validate_loop(l: &LoopState) -> AppResult<()> {
    if !LOOP_STATUSES.contains(&l.status.as_str()) {
        return Err(invalid(format!(
            "loop.status must be one of: {}",
            LOOP_STATUSES.join(", ")
        )));
    }
    check_text("loop.milestone", &l.milestone, 40)?;
    check_text("loop.stage", &l.stage, 40)?;
    check_text("loop.detail", &l.detail, 2000)?;
    check_text("loop.branch", &l.branch, 200)?;
    check_text("loop.pr_url", &l.pr_url, 500)?;
    if l.pr_url
        .as_deref()
        .is_some_and(|u| !(u.starts_with("https://") || u.starts_with("http://")))
    {
        return Err(invalid("loop.pr_url must be an http(s) URL"));
    }
    if l.questions.len() > MAX_QUESTIONS {
        return Err(invalid("too many questions"));
    }
    for q in &l.questions {
        if q.id.is_empty() || q.id.len() > 20 || q.text.chars().count() > 4000 {
            return Err(invalid("a question needs an id (≤20) and text (≤4000)"));
        }
    }
    Ok(())
}

pub fn validate(s: &Snapshot) -> AppResult<()> {
    validate_loop(&s.loop_state)?;
    if s.workstreams.len() > MAX_WORKSTREAMS {
        return Err(invalid("too many workstreams"));
    }
    let mut ws_refs = HashSet::new();
    let mut task_refs = HashSet::new();
    for ws in &s.workstreams {
        if !valid_ref(&ws.r#ref) {
            return Err(invalid(format!(
                "workstream ref '{}' is not valid",
                ws.r#ref
            )));
        }
        if !ws_refs.insert(ws.r#ref.as_str()) {
            return Err(invalid(format!(
                "workstream ref '{}' appears twice",
                ws.r#ref
            )));
        }
        check_title(&ws.r#ref, &ws.title)?;
        if !STATES.contains(&ws.status.as_str()) {
            return Err(invalid(format!(
                "{}: status must be one of: {}",
                ws.r#ref,
                STATES.join(", ")
            )));
        }
        let Some(tasks) = &ws.tasks else { continue };
        if tasks.len() > MAX_TASKS_PER_WORKSTREAM {
            return Err(invalid(format!("{}: too many tasks", ws.r#ref)));
        }
        for t in tasks {
            if !valid_ref(&t.r#ref) {
                return Err(invalid(format!("task ref '{}' is not valid", t.r#ref)));
            }
            if !task_refs.insert(t.r#ref.as_str()) {
                return Err(invalid(format!("task ref '{}' appears twice", t.r#ref)));
            }
            check_title(&t.r#ref, &t.title)?;
            if !STATES.contains(&t.state.as_str()) {
                return Err(invalid(format!(
                    "{}: state must be one of: {}",
                    t.r#ref,
                    STATES.join(", ")
                )));
            }
            check_text("description", &t.description, 100_000)?;
            check_text("notes", &t.notes, 20_000)?;
            check_text("verified", &t.verified, 20_000)?;
            check_text("model", &t.model, 60)?;
        }
    }
    Ok(())
}

#[derive(FromRow)]
struct EpicRow {
    id: Uuid,
    external_ref: String,
    name: String,
    agent_status: Option<String>,
    agent_position: Option<i32>,
}

#[derive(FromRow)]
struct TaskRow {
    id: Uuid,
    key: String,
    external_ref: String,
    epic_id: Option<Uuid>,
    column_id: Uuid,
    title: String,
    description: String,
    agent_meta: Value,
    order_in_column: f64,
}

/// Apply a validated snapshot. Returns what changed and the events to publish
/// once the caller knows the transaction committed.
pub async fn apply(
    db: &PgPool,
    agent: &AgentIdentity,
    snap: &Snapshot,
) -> AppResult<(SyncResult, Vec<Event>)> {
    let pid = agent.project_id;
    let mut out = SyncResult {
        workstreams: snap.workstreams.len(),
        ..Default::default()
    };
    let mut events = Vec::new();
    let mut tx = db.begin().await?;

    // One sync at a time per project.
    sqlx::query("SELECT 1 FROM project_agents WHERE project_id = $1 FOR UPDATE")
        .bind(pid)
        .execute(&mut *tx)
        .await?;

    let cols: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
        r#"SELECT bc.board_id, bc.id, bc.category FROM board_columns bc
           JOIN boards b ON b.id = bc.board_id
           WHERE b.project_id = $1 AND b.kind = 'agent'
             AND b.deleted_at IS NULL AND bc.deleted_at IS NULL
           ORDER BY bc.sort_order"#,
    )
    .bind(pid)
    .fetch_all(&mut *tx)
    .await?;
    let board_id = cols
        .first()
        .map(|c| c.0)
        .ok_or_else(|| AppError::Conflict("this project has no agent board".into()))?;
    // First column of each category, left to right.
    let mut column_of: HashMap<&str, Uuid> = HashMap::new();
    for (_, id, category) in &cols {
        column_of.entry(category.as_str()).or_insert(*id);
    }
    let category_by_column: HashMap<Uuid, &str> =
        cols.iter().map(|(_, id, c)| (*id, c.as_str())).collect();

    let mut epics: HashMap<String, EpicRow> = sqlx::query_as::<_, EpicRow>(
        r#"SELECT id, external_ref, name, agent_status, agent_position FROM epics
           WHERE project_id = $1 AND is_agent AND external_ref IS NOT NULL"#,
    )
    .bind(pid)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|e| (e.external_ref.clone(), e))
    .collect();

    let mut tasks: HashMap<String, TaskRow> = sqlx::query_as::<_, TaskRow>(
        r#"SELECT id, key, external_ref, epic_id, column_id, title, description,
                  agent_meta, order_in_column
           FROM tasks
           WHERE project_id = $1 AND is_agent AND external_ref IS NOT NULL
             AND deleted_at IS NULL"#,
    )
    .bind(pid)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|t| (t.external_ref.clone(), t))
    .collect();

    // A task named anywhere in this snapshot is not "gone" from the workstream
    // it used to sit under — it moved.
    let named: HashSet<&str> = snap
        .workstreams
        .iter()
        .flat_map(|ws| ws.tasks.iter().flatten())
        .map(|t| t.r#ref.as_str())
        .collect();

    for (i, ws) in snap.workstreams.iter().enumerate() {
        let position = i as i32;
        let title = ws.title.trim();
        let epic_id = match epics.remove(&ws.r#ref) {
            Some(e) => {
                if e.name != title
                    || e.agent_status.as_deref() != Some(ws.status.as_str())
                    || e.agent_position != Some(position)
                {
                    sqlx::query(
                        r#"UPDATE epics SET name = $2, agent_status = $3, agent_position = $4,
                                  updated_at = now() WHERE id = $1"#,
                    )
                    .bind(e.id)
                    .bind(title)
                    .bind(&ws.status)
                    .bind(position)
                    .execute(&mut *tx)
                    .await?;
                }
                e.id
            }
            None => {
                let id = Uuid::now_v7();
                sqlx::query(
                    r#"INSERT INTO epics (id, project_id, name, is_agent, external_ref,
                                          agent_status, agent_position)
                       VALUES ($1, $2, $3, true, $4, $5, $6)"#,
                )
                .bind(id)
                .bind(pid)
                .bind(title)
                .bind(&ws.r#ref)
                .bind(&ws.status)
                .bind(position)
                .execute(&mut *tx)
                .await?;
                id
            }
        };

        let Some(incoming) = &ws.tasks else { continue };
        for (j, t) in incoming.iter().enumerate() {
            let category = category_of(&t.state);
            let column = *column_of.get(category).ok_or_else(|| {
                AppError::Conflict(format!("the agent board has no '{category}' column"))
            })?;
            let order = (j as f64 + 1.0) * 1024.0;
            let title = t.title.trim();
            let description = t.description.as_deref().unwrap_or("");
            let meta = t.meta();

            let Some(cur) = tasks.remove(&t.r#ref) else {
                let id = Uuid::now_v7();
                let (key, _) = task_domain::next_key(&mut tx, pid).await?;
                sqlx::query(
                    r#"INSERT INTO tasks (id, project_id, board_id, column_id, key, title,
                                          description, status, assignee_id, reporter_id, epic_id,
                                          external_ref, agent_meta, order_in_column,
                                          started_at, completed_at)
                       VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9, $10, $11, $12, $13,
                               CASE WHEN $8 <> 'todo' THEN now() END,
                               CASE WHEN $8 = 'done' THEN now() END)"#,
                )
                .bind(id)
                .bind(pid)
                .bind(board_id)
                .bind(column)
                .bind(&key)
                .bind(title)
                .bind(description)
                .bind(category)
                .bind(agent.user_id)
                .bind(epic_id)
                .bind(&t.r#ref)
                .bind(&meta)
                .bind(order)
                .execute(&mut *tx)
                .await
                .map_err(|e| match &e {
                    sqlx::Error::Database(d) if d.is_unique_violation() => AppError::Conflict(
                        format!("ref '{}' is already used by another task", t.r#ref),
                    ),
                    _ => e.into(),
                })?;
                task_domain::log_activity(
                    &mut tx,
                    id,
                    Some(agent.user_id),
                    "created",
                    &json!({ "title": title }),
                )
                .await?;
                events.push(Event::TaskCreated {
                    project_id: pid,
                    board_id,
                    task_id: id,
                    key,
                });
                out.created += 1;
                continue;
            };

            let moved = cur.column_id != column;
            let retitled = cur.title != title;
            let redescribed = cur.description != description;
            let edited = retitled
                || redescribed
                || cur.agent_meta != meta
                || cur.epic_id != Some(epic_id)
                || cur.order_in_column != order;
            if !moved && !edited {
                out.unchanged += 1;
                continue;
            }
            sqlx::query(
                r#"UPDATE tasks
                      SET column_id = $2, status = $3, title = $4, description = $5,
                          agent_meta = $6, epic_id = $7, order_in_column = $8,
                          completed_at = CASE WHEN $3 = 'done' THEN COALESCE(completed_at, now())
                                              ELSE NULL END,
                          started_at   = CASE WHEN $3 <> 'todo' THEN COALESCE(started_at, now())
                                              ELSE started_at END
                    WHERE id = $1"#,
            )
            .bind(cur.id)
            .bind(column)
            .bind(category)
            .bind(title)
            .bind(description)
            .bind(&meta)
            .bind(epic_id)
            .bind(order)
            .execute(&mut *tx)
            .await?;
            if moved {
                let was_done = category_by_column.get(&cur.column_id) == Some(&"done");
                task_domain::log_activity(
                    &mut tx,
                    cur.id,
                    Some(agent.user_id),
                    "moved",
                    &json!({ "from_column_id": cur.column_id, "to_column_id": column }),
                )
                .await?;
                if was_done {
                    task_domain::log_activity(
                        &mut tx,
                        cur.id,
                        Some(agent.user_id),
                        "reopened",
                        &json!({}),
                    )
                    .await?;
                }
                events.push(Event::TaskMoved {
                    project_id: pid,
                    board_id,
                    task_id: cur.id,
                    key: cur.key.clone(),
                    from_column_id: cur.column_id,
                    to_column_id: column,
                });
                out.moved += 1;
            }
            for (changed, kind) in [(retitled, "titled"), (redescribed, "described")] {
                if changed {
                    task_domain::log_activity(
                        &mut tx,
                        cur.id,
                        Some(agent.user_id),
                        kind,
                        &json!({}),
                    )
                    .await?;
                }
            }
            if edited {
                events.push(Event::TaskUpdated {
                    project_id: pid,
                    task_id: cur.id,
                    key: cur.key.clone(),
                });
                if !moved {
                    out.updated += 1;
                }
            }
        }

        // The list was authoritative: what we still hold under this
        // workstream and the agent did not send is gone on its side.
        let gone: Vec<String> = tasks
            .iter()
            .filter(|(r, t)| t.epic_id == Some(epic_id) && !named.contains(r.as_str()))
            .map(|(r, _)| r.clone())
            .collect();
        for r in gone {
            let t = tasks.remove(&r).expect("just listed");
            sqlx::query("UPDATE tasks SET deleted_at = now() WHERE id = $1")
                .bind(t.id)
                .execute(&mut *tx)
                .await?;
            events.push(Event::TaskDeleted {
                project_id: pid,
                task_id: t.id,
                key: t.key,
            });
            out.removed += 1;
        }
    }

    let l = &snap.loop_state;
    sqlx::query(
        r#"UPDATE project_agents
              SET loop_status = $2, milestone = $3, stage = $4, detail = $5, branch = $6,
                  pr_url = $7, questions = $8, last_sync_at = now(), last_heartbeat_at = now()
            WHERE project_id = $1"#,
    )
    .bind(pid)
    .bind(&l.status)
    .bind(&l.milestone)
    .bind(&l.stage)
    .bind(&l.detail)
    .bind(&l.branch)
    .bind(&l.pr_url)
    .bind(json!(l.questions))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    // The status strip shows the last sync time and the loop's state, so every
    // sync is news to it — one event, however many tasks moved.
    events.push(Event::AgentStatus { project_id: pid });
    Ok((out, events))
}

/// Record a heartbeat. Returns true when it is news — the loop's status,
/// stage or milestone changed, or the agent was silent long enough to have
/// been shown as stale — so the caller publishes one event instead of one a
/// minute.
pub async fn heartbeat(
    db: &PgPool,
    agent: &AgentIdentity,
    hb: &Heartbeat,
    stale_after_s: i64,
) -> AppResult<bool> {
    let news: bool = sqlx::query_scalar(
        r#"WITH old AS (
               SELECT loop_status, stage, milestone, last_heartbeat_at
               FROM project_agents WHERE project_id = $1 FOR UPDATE
           ), upd AS (
               UPDATE project_agents
                  SET loop_status = $2, milestone = COALESCE($3, milestone), stage = $4,
                      detail = $5, last_heartbeat_at = now()
                WHERE project_id = $1
           )
           SELECT loop_status IS DISTINCT FROM $2
               OR stage IS DISTINCT FROM $4
               OR ($3::text IS NOT NULL AND milestone IS DISTINCT FROM $3)
               OR last_heartbeat_at IS NULL
               OR last_heartbeat_at < now() - make_interval(secs => $6)
           FROM old"#,
    )
    .bind(agent.project_id)
    .bind(&hb.status)
    .bind(&hb.milestone)
    .bind(&hb.stage)
    .bind(&hb.detail)
    .bind(stale_after_s as f64)
    .fetch_one(db)
    .await?;
    Ok(news)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(v: Value) -> Snapshot {
        serde_json::from_value(v).unwrap()
    }

    fn ok_loop() -> Value {
        json!({ "status": "running", "milestone": "M14", "stage": "task" })
    }

    #[test]
    fn refs_are_identifiers() {
        for good in ["M14", "M14.T3", "m-1_a", "7"] {
            assert!(valid_ref(good), "{good}");
        }
        for bad in ["", ".M1", "M 1", "M1/2", "é1", &"x".repeat(41)] {
            assert!(!valid_ref(bad), "{bad}");
        }
    }

    #[test]
    fn states_map_to_the_four_columns() {
        let cats: Vec<&str> = STATES.iter().map(|s| category_of(s)).collect();
        assert_eq!(cats, vec!["todo", "in_progress", "review", "done"]);
    }

    #[test]
    fn absent_tasks_and_empty_tasks_are_different_things() {
        let s = snapshot(json!({ "loop": ok_loop(), "workstreams": [
            { "ref": "M1", "title": "Past", "status": "done" },
            { "ref": "M2", "title": "Now", "status": "in_progress", "tasks": [] },
        ]}));
        assert!(validate(&s).is_ok());
        assert!(s.workstreams[0].tasks.is_none());
        assert_eq!(s.workstreams[1].tasks.as_ref().map(Vec::len), Some(0));
    }

    #[test]
    fn a_snapshot_is_checked_before_anything_is_written() {
        let cases = [
            json!({ "loop": { "status": "napping" } }),
            json!({ "loop": { "status": "running", "pr_url": "javascript:alert(1)" } }),
            json!({ "loop": ok_loop(), "workstreams": [{ "ref": "M 1", "title": "x", "status": "done" }] }),
            json!({ "loop": ok_loop(), "workstreams": [
                { "ref": "M1", "title": "x", "status": "done" },
                { "ref": "M1", "title": "y", "status": "done" }] }),
            json!({ "loop": ok_loop(), "workstreams": [{ "ref": "M1", "title": " ", "status": "done" }] }),
            json!({ "loop": ok_loop(), "workstreams": [{ "ref": "M1", "title": "x", "status": "blocked" }] }),
            json!({ "loop": ok_loop(), "workstreams": [
                { "ref": "M1", "title": "x", "status": "done", "tasks": [
                    { "ref": "M1.T1", "title": "a", "state": "done" }] },
                { "ref": "M2", "title": "y", "status": "planned", "tasks": [
                    { "ref": "M1.T1", "title": "b", "state": "planned" }] }] }),
            json!({ "loop": ok_loop(), "workstreams": [{ "ref": "M1", "title": "x", "status": "done",
                "tasks": [{ "ref": "M1.T1", "title": "a", "state": "blocked" }] }] }),
        ];
        for c in cases {
            let s = snapshot(c.clone());
            assert!(matches!(validate(&s), Err(AppError::Validation(_))), "{c}");
        }
    }

    #[test]
    fn meta_keeps_only_what_was_said() {
        let t: TaskIn = serde_json::from_value(json!({
            "ref": "M1.T1", "title": "a", "state": "done", "notes": "  ", "model": "sonnet"
        }))
        .unwrap();
        assert_eq!(t.meta(), json!({ "model": "sonnet" }));
        let t: TaskIn = serde_json::from_value(json!({
            "ref": "M1.T1", "title": "a", "state": "in_progress", "reopened": true
        }))
        .unwrap();
        assert_eq!(t.meta(), json!({ "reopened": true }));
    }
}
