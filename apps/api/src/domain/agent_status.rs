//! What people are told about the agent (F19-D): its status, and a report.
//!
//! Two different questions, kept apart on purpose:
//!   • is it there? — `liveness`, judged from the age of the last heartbeat:
//!     `live`, `stale`, or `never`;
//!   • what does it say it is doing? — the loop's own status, as last reported.
//! A loop that said "running" and then lost power is `stale` + `running`. Both
//! are shown; neither is inferred from the other.
//!
//! The report is three paragraphs — completed, in progress, remaining — built
//! from the board by `compose`, a pure function. No model writes it: the same
//! board gives the same words.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::AppResult;

/// How many titles a sentence lists before it says "and N more".
const LIST_MAX: usize = 5;

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct Workstream {
    pub id: Uuid,
    #[serde(rename = "ref")]
    #[sqlx(rename = "external_ref")]
    pub r#ref: String,
    pub title: String,
    pub status: String,
    pub planned: i64,
    pub in_progress: i64,
    pub verification: i64,
    pub done: i64,
    pub tasks: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LoopView {
    pub status: Option<String>,
    pub milestone: Option<String>,
    pub stage: Option<String>,
    pub detail: Option<String>,
    pub branch: Option<String>,
    pub pr_url: Option<String>,
    pub questions: Value,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Counts {
    pub planned: i64,
    pub in_progress: i64,
    pub verification: i64,
    pub done: i64,
    pub tasks: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub name: String,
    pub handle: String,
    pub has_key: bool,
    pub board_id: Option<Uuid>,
    /// `live` | `stale` | `never`.
    pub liveness: &'static str,
    pub last_seen: Option<DateTime<Utc>>,
    /// Seconds since the last heartbeat, by the database's clock.
    #[serde(skip)]
    pub silent_s: Option<f64>,
    pub stale_after_s: i64,
    pub last_sync_at: Option<DateTime<Utc>>,
    #[serde(rename = "loop")]
    pub loop_view: LoopView,
    pub counts: Counts,
    pub workstreams: Vec<Workstream>,
}

pub fn liveness(silent_s: Option<f64>, stale_after_s: i64) -> &'static str {
    match silent_s {
        None => "never",
        Some(s) if s < stale_after_s as f64 => "live",
        Some(_) => "stale",
    }
}

#[derive(FromRow)]
struct AgentRow {
    name: String,
    handle: String,
    has_key: bool,
    board_id: Option<Uuid>,
    last_heartbeat_at: Option<DateTime<Utc>>,
    last_sync_at: Option<DateTime<Utc>>,
    silent_s: Option<f64>,
    loop_status: Option<String>,
    milestone: Option<String>,
    stage: Option<String>,
    detail: Option<String>,
    branch: Option<String>,
    pr_url: Option<String>,
    questions: Value,
}

/// None when the project has no agent at all.
pub async fn load(db: &PgPool, project_id: Uuid, stale_after_s: i64) -> AppResult<Option<Status>> {
    let Some(a) = sqlx::query_as::<_, AgentRow>(
        r#"SELECT a.name, u.handle, a.key_hash IS NOT NULL AS has_key,
                  (SELECT b.id FROM boards b
                    WHERE b.project_id = a.project_id AND b.kind = 'agent'
                      AND b.deleted_at IS NULL) AS board_id,
                  a.last_heartbeat_at, a.last_sync_at,
                  EXTRACT(EPOCH FROM (now() - a.last_heartbeat_at))::float8 AS silent_s,
                  a.loop_status, a.milestone, a.stage, a.detail, a.branch, a.pr_url,
                  a.questions
           FROM project_agents a
           JOIN users u ON u.id = a.user_id
           WHERE a.project_id = $1"#,
    )
    .bind(project_id)
    .fetch_optional(db)
    .await?
    else {
        return Ok(None);
    };

    let workstreams: Vec<Workstream> = sqlx::query_as(
        r#"SELECT e.id, e.external_ref, e.name AS title,
                  COALESCE(e.agent_status, 'planned') AS status,
                  count(t.id) FILTER (WHERE c.category = 'todo')        AS planned,
                  count(t.id) FILTER (WHERE c.category = 'in_progress') AS in_progress,
                  count(t.id) FILTER (WHERE c.category = 'review')      AS verification,
                  count(t.id) FILTER (WHERE c.category = 'done')        AS done,
                  count(t.id)                                           AS tasks
           FROM epics e
           LEFT JOIN tasks t ON t.epic_id = e.id AND t.is_agent AND t.deleted_at IS NULL
           LEFT JOIN board_columns c ON c.id = t.column_id
           WHERE e.project_id = $1 AND e.is_agent AND e.external_ref IS NOT NULL
           GROUP BY e.id
           ORDER BY e.agent_position NULLS LAST, e.created_at"#,
    )
    .bind(project_id)
    .fetch_all(db)
    .await?;

    let mut counts = Counts::default();
    for w in &workstreams {
        counts.planned += w.planned;
        counts.in_progress += w.in_progress;
        counts.verification += w.verification;
        counts.done += w.done;
        counts.tasks += w.tasks;
    }

    Ok(Some(Status {
        name: a.name,
        handle: a.handle,
        has_key: a.has_key,
        board_id: a.board_id,
        liveness: liveness(a.silent_s, stale_after_s),
        last_seen: a.last_heartbeat_at,
        silent_s: a.silent_s,
        stale_after_s,
        last_sync_at: a.last_sync_at,
        loop_view: LoopView {
            status: a.loop_status,
            milestone: a.milestone,
            stage: a.stage,
            detail: a.detail,
            branch: a.branch,
            pr_url: a.pr_url,
            questions: a.questions,
        },
        counts,
        workstreams,
    }))
}

/// One task of the workstream the report is about.
#[derive(Debug, Clone, FromRow)]
pub struct ReportTask {
    pub external_ref: String,
    pub title: String,
    /// The column's category: todo | in_progress | review | done.
    pub category: String,
    pub reopened: bool,
}

pub async fn tasks_of(db: &PgPool, epic_id: Uuid) -> AppResult<Vec<ReportTask>> {
    let rows = sqlx::query_as(
        r#"SELECT t.external_ref, t.title, c.category,
                  COALESCE((t.agent_meta->>'reopened')::boolean, false) AS reopened
           FROM tasks t
           JOIN board_columns c ON c.id = t.column_id
           WHERE t.epic_id = $1 AND t.is_agent AND t.deleted_at IS NULL
             AND t.external_ref IS NOT NULL
           ORDER BY t.order_in_column, t.created_at"#,
    )
    .bind(epic_id)
    .fetch_all(db)
    .await?;
    Ok(rows)
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ReportWorkstream {
    #[serde(rename = "ref")]
    pub r#ref: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Report {
    pub generated_at: DateTime<Utc>,
    /// The workstream the detail is about; None when there is none to speak of.
    pub workstream: Option<ReportWorkstream>,
    pub completed: String,
    pub in_progress: String,
    pub remaining: String,
    pub markdown: String,
}

/// The workstream a report details: the one the agent has open; failing that
/// the next planned one; failing that — everything is done — the last.
pub fn focus(workstreams: &[Workstream]) -> Option<&Workstream> {
    workstreams
        .iter()
        .find(|w| w.status == "in_progress" || w.status == "verification")
        .or_else(|| workstreams.iter().find(|w| w.status == "planned"))
        .or_else(|| workstreams.last())
}

fn plural(n: i64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// "a, b and c" — at most `LIST_MAX` items, then "and N more".
fn list(items: &[String]) -> String {
    let shown = &items[..items.len().min(LIST_MAX)];
    let more = items.len() - shown.len();
    match (shown.len(), more) {
        (0, _) => String::new(),
        (1, 0) => shown[0].clone(),
        (_, 0) => format!(
            "{} and {}",
            shown[..shown.len() - 1].join(", "),
            shown[shown.len() - 1]
        ),
        _ => format!("{} and {more} more", shown.join(", ")),
    }
}

/// `M14.T3` → `T3`: inside a sentence about M14 the prefix is noise.
fn short_ref<'a>(task_ref: &'a str, ws_ref: &str) -> &'a str {
    task_ref
        .strip_prefix(ws_ref)
        .and_then(|r| r.strip_prefix('.'))
        .filter(|r| !r.is_empty())
        .unwrap_or(task_ref)
}

fn titles(tasks: &[&ReportTask], ws_ref: &str) -> String {
    list(
        &tasks
            .iter()
            .map(|t| {
                // Only a task in hand can be "reopened": a check failed and it came back.
                let again = if t.reopened && t.category == "in_progress" {
                    " (reopened after a failed check)"
                } else {
                    ""
                };
                format!(
                    "{} {}{again}",
                    short_ref(&t.external_ref, ws_ref),
                    t.title.trim()
                )
            })
            .collect::<Vec<_>>(),
    )
}

/// End a sentence, unless what it ends with already did.
fn stop(sentence: String) -> String {
    if sentence.ends_with(['.', '?', '!']) {
        sentence
    } else {
        format!("{sentence}.")
    }
}

fn silence(silent_s: f64) -> String {
    let m = (silent_s / 60.0).floor() as i64;
    if m < 60 {
        plural(m.max(1), "minute", "minutes")
    } else if m < 60 * 48 {
        plural(m / 60, "hour", "hours")
    } else {
        plural(m / (60 * 24), "day", "days")
    }
}

/// What the loop says about itself, and whether it is still saying it.
fn loop_sentence(name: &str, lv: &LoopView, liveness: &str, silent_s: Option<f64>) -> String {
    let questions = lv.questions.as_array().map_or(0, Vec::len) as i64;
    let stage = lv.stage.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let said = match lv.status.as_deref() {
        None => return format!("{name} has not reported yet."),
        Some("running") => match stage {
            Some(s) => format!("{name} is running ({s})"),
            None => format!("{name} is running"),
        },
        Some("blocked") if questions > 0 => format!(
            "{name} is blocked on {}",
            plural(questions, "open question", "open questions")
        ),
        Some("blocked") => format!("{name} is blocked"),
        Some("waiting_merge") => format!("{name} is waiting for its pull request to be merged"),
        Some("sleeping") => format!("{name} is sleeping"),
        Some("stopped") => format!("{name} is stopped"),
        Some("finished") => format!("{name} has finished its roadmap"),
        Some(other) => format!("{name} reports \"{other}\""),
    };
    match (liveness, silent_s) {
        ("stale", Some(s)) => format!(
            "{said} — that was its last word; nothing heard for {}.",
            silence(s)
        ),
        _ => format!("{said}."),
    }
}

/// Build the report. `tasks` are the focus workstream's, in board order.
pub fn compose(status: &Status, tasks: &[ReportTask], now: DateTime<Utc>) -> Report {
    let all = &status.workstreams;
    let focus = focus(all);
    let ws_done = all.iter().filter(|w| w.status == "done").count() as i64;
    let ws_total = all.len() as i64;
    let label = focus.map(|w| format!("{} — {}", w.r#ref, w.title.trim()));
    let fref = focus.map_or("", |w| w.r#ref.as_str());

    let by =
        |cat: &str| -> Vec<&ReportTask> { tasks.iter().filter(|t| t.category == cat).collect() };
    let (done, doing, verifying, planned) =
        (by("done"), by("in_progress"), by("review"), by("todo"));

    // Completed.
    let mut completed = Vec::new();
    if ws_total == 0 {
        completed.push("Nothing has been reported yet.".to_string());
    } else {
        completed.push(format!(
            "{ws_done} of {} done.",
            plural(ws_total, "workstream", "workstreams")
        ));
        if let (Some(label), Some(w)) = (&label, focus) {
            if w.status != "done" && !tasks.is_empty() {
                if done.is_empty() {
                    completed.push(format!("In {label}, no task is done yet."));
                } else {
                    completed.push(format!(
                        "In {label}, {} of {} done: {}.",
                        done.len(),
                        plural(tasks.len() as i64, "task is", "tasks are"),
                        titles(&done, fref)
                    ));
                }
            }
        }
    }

    // In progress.
    let mut progress = vec![loop_sentence(
        &status.name,
        &status.loop_view,
        status.liveness,
        status.silent_s,
    )];
    if !doing.is_empty() {
        progress.push(format!("In progress: {}.", titles(&doing, fref)));
    }
    if !verifying.is_empty() {
        progress.push(format!(
            "Awaiting verification: {}.",
            titles(&verifying, fref)
        ));
    }
    if let Some(qs) = status.loop_view.questions.as_array() {
        let asked: Vec<String> = qs
            .iter()
            .filter_map(|q| {
                let id = q["id"].as_str().unwrap_or("?");
                let first = q["text"].as_str()?.lines().next().unwrap_or("").trim();
                // An agent may lead its question with the id; say it once.
                let first = first.strip_prefix(id).map_or(first, str::trim_start);
                (!first.is_empty()).then(|| format!("{id} {first}"))
            })
            .collect();
        if !asked.is_empty() {
            progress.push(stop(format!("Waiting on an answer: {}", list(&asked))));
        }
    }

    // Remaining.
    let mut remaining = Vec::new();
    if !planned.is_empty() {
        remaining.push(format!(
            "{} planned in {}: {}.",
            plural(planned.len() as i64, "task", "tasks"),
            fref,
            titles(&planned, fref)
        ));
    }
    let later: Vec<String> = all
        .iter()
        .filter(|w| w.status == "planned" && Some(w.id) != focus.map(|f| f.id))
        .map(|w| format!("{} {}", w.r#ref, w.title.trim()))
        .collect();
    if !later.is_empty() {
        remaining.push(format!(
            "{} not started: {}.",
            plural(later.len() as i64, "workstream", "workstreams"),
            list(&later)
        ));
    }
    if remaining.is_empty() {
        remaining.push(if ws_total > 0 && ws_done == ws_total {
            "Nothing. Every workstream is done.".to_string()
        } else {
            "Nothing is planned beyond what is in progress.".to_string()
        });
    }

    let (completed, in_progress, remaining) =
        (completed.join(" "), progress.join(" "), remaining.join(" "));
    let markdown = format!(
        "## {} — status, {}\n\n**Completed.** {completed}\n\n**In progress.** {in_progress}\n\n**Remaining.** {remaining}\n",
        status.name,
        now.format("%Y-%m-%d %H:%M UTC"),
    );
    Report {
        generated_at: now,
        workstream: focus.map(|w| ReportWorkstream {
            r#ref: w.r#ref.clone(),
            title: w.title.clone(),
        }),
        completed,
        in_progress,
        remaining,
        markdown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ws(r: &str, title: &str, status: &str) -> Workstream {
        Workstream {
            id: Uuid::now_v7(),
            r#ref: r.into(),
            title: title.into(),
            status: status.into(),
            planned: 0,
            in_progress: 0,
            verification: 0,
            done: 0,
            tasks: 0,
        }
    }

    fn task(r: &str, title: &str, category: &str) -> ReportTask {
        ReportTask {
            external_ref: r.into(),
            title: title.into(),
            category: category.into(),
            reopened: false,
        }
    }

    fn status(
        loop_status: Option<&str>,
        liveness: &'static str,
        workstreams: Vec<Workstream>,
    ) -> Status {
        Status {
            name: "autoloop".into(),
            handle: "agent-demo".into(),
            has_key: true,
            board_id: None,
            liveness,
            last_seen: None,
            silent_s: None,
            stale_after_s: 300,
            last_sync_at: None,
            loop_view: LoopView {
                status: loop_status.map(Into::into),
                milestone: None,
                stage: Some("build".into()),
                detail: None,
                branch: None,
                pr_url: None,
                questions: json!([]),
            },
            counts: Counts::default(),
            workstreams,
        }
    }

    fn now() -> DateTime<Utc> {
        "2026-12-06T10:30:00Z".parse().unwrap()
    }

    #[test]
    fn liveness_is_the_heartbeats_age() {
        assert_eq!(liveness(None, 300), "never");
        assert_eq!(liveness(Some(0.0), 300), "live");
        assert_eq!(liveness(Some(299.9), 300), "live");
        assert_eq!(liveness(Some(300.0), 300), "stale");
    }

    #[test]
    fn focus_is_the_open_workstream_then_the_next_then_the_last() {
        let a = vec![
            ws("M1", "a", "done"),
            ws("M2", "b", "in_progress"),
            ws("M3", "c", "planned"),
        ];
        assert_eq!(focus(&a).unwrap().r#ref, "M2");
        let b = vec![ws("M1", "a", "done"), ws("M2", "b", "planned")];
        assert_eq!(focus(&b).unwrap().r#ref, "M2");
        let c = vec![ws("M1", "a", "done"), ws("M2", "b", "done")];
        assert_eq!(focus(&c).unwrap().r#ref, "M2");
        assert!(focus(&[]).is_none());
    }

    #[test]
    fn lists_stop_at_five() {
        let items: Vec<String> = (1..=7).map(|i| format!("t{i}")).collect();
        assert_eq!(list(&items[..1]), "t1");
        assert_eq!(list(&items[..2]), "t1 and t2");
        assert_eq!(list(&items[..3]), "t1, t2 and t3");
        assert_eq!(list(&items), "t1, t2, t3, t4, t5 and 2 more");
    }

    #[test]
    fn an_empty_list_is_silence() {
        assert_eq!(list(&[]), "");
    }

    #[test]
    fn a_sentence_ends_once() {
        assert_eq!(
            stop("Waiting on an answer: Q1 Which region?".into()),
            "Waiting on an answer: Q1 Which region?"
        );
        assert_eq!(
            stop("Waiting on an answer: Q1 the region".into()),
            "Waiting on an answer: Q1 the region."
        );
    }

    #[test]
    fn silence_is_said_in_the_largest_whole_unit() {
        assert_eq!(silence(30.0), "1 minute");
        assert_eq!(silence(90.0), "1 minute");
        assert_eq!(silence(600.0), "10 minutes");
        assert_eq!(silence(3600.0), "1 hour");
        assert_eq!(silence(47.0 * 3600.0), "47 hours");
        assert_eq!(silence(48.0 * 3600.0), "2 days");
        assert_eq!(silence(10.0 * 86400.0), "10 days");
    }

    #[test]
    fn every_loop_state_has_its_sentence() {
        let view = |status: Option<&str>, stage: Option<&str>| LoopView {
            status: status.map(Into::into),
            milestone: None,
            stage: stage.map(Into::into),
            detail: None,
            branch: None,
            pr_url: None,
            questions: json!([]),
        };
        let say = |status: Option<&str>, stage: Option<&str>| {
            loop_sentence("autoloop", &view(status, stage), "live", None)
        };
        assert_eq!(say(Some("running"), None), "autoloop is running.");
        assert_eq!(say(Some("running"), Some("  ")), "autoloop is running.");
        assert_eq!(say(Some("blocked"), None), "autoloop is blocked.");
        assert_eq!(
            say(Some("waiting_merge"), None),
            "autoloop is waiting for its pull request to be merged."
        );
        assert_eq!(say(Some("sleeping"), None), "autoloop is sleeping.");
        assert_eq!(say(Some("stopped"), None), "autoloop is stopped.");
        assert_eq!(
            say(Some("thinking"), None),
            "autoloop reports \"thinking\"."
        );
        // Stale, but with no record of when it went quiet: no duration to give.
        assert_eq!(
            loop_sentence("autoloop", &view(Some("stopped"), None), "stale", None),
            "autoloop is stopped."
        );
    }

    #[test]
    fn a_running_loop_reads_in_three_parts() {
        let s = status(
            Some("running"),
            "live",
            vec![
                ws("M1", "Foundations", "done"),
                ws("M2", "Ingest", "in_progress"),
                ws("M3", "Reports", "planned"),
            ],
        );
        let tasks = vec![
            task("M2.T1", "Schema", "done"),
            task("M2.T2", "Endpoint", "review"),
            task("M2.T3", "Tests", "in_progress"),
            task("M2.T4", "Docs", "todo"),
        ];
        let r = compose(&s, &tasks, now());
        assert_eq!(
            r.completed,
            "1 of 3 workstreams done. In M2 — Ingest, 1 of 4 tasks are done: T1 Schema."
        );
        assert_eq!(
            r.in_progress,
            "autoloop is running (build). In progress: T3 Tests. Awaiting verification: T2 Endpoint."
        );
        assert_eq!(
            r.remaining,
            "1 task planned in M2: T4 Docs. 1 workstream not started: M3 Reports."
        );
        assert_eq!(r.workstream.as_ref().unwrap().r#ref, "M2");
        assert!(r
            .markdown
            .starts_with("## autoloop — status, 2026-12-06 10:30 UTC\n"));
        assert!(r.markdown.contains("**Remaining.** 1 task planned"));
        // Same board, same words.
        assert_eq!(compose(&s, &tasks, now()), r);
    }

    #[test]
    fn stale_blocked_and_reopened_are_said_plainly() {
        let mut s = status(
            Some("blocked"),
            "stale",
            vec![ws("M2", "Ingest", "in_progress")],
        );
        s.loop_view.questions = json!([{ "id": "Q3", "text": "Q3 Which region?\nmore detail" }]);
        let mut t = task("M2.T3", "Tests", "in_progress");
        t.reopened = true;
        s.silent_s = Some(7200.0);
        let r = compose(&s, &[t], now());
        assert_eq!(
            r.in_progress,
            "autoloop is blocked on 1 open question — that was its last word; nothing heard for 2 hours. \
             In progress: T3 Tests (reopened after a failed check). \
             Waiting on an answer: Q3 Which region?"
        );
        assert_eq!(
            r.completed,
            "0 of 1 workstream done. In M2 — Ingest, no task is done yet."
        );
        assert_eq!(
            r.remaining,
            "Nothing is planned beyond what is in progress."
        );
    }

    #[test]
    fn empty_and_finished_boards() {
        let r = compose(&status(None, "never", vec![]), &[], now());
        assert_eq!(r.completed, "Nothing has been reported yet.");
        assert_eq!(r.in_progress, "autoloop has not reported yet.");
        assert!(r.workstream.is_none());

        let s = status(
            Some("finished"),
            "live",
            vec![ws("M1", "a", "done"), ws("M2", "b", "done")],
        );
        let r = compose(&s, &[task("M2.T1", "x", "done")], now());
        assert_eq!(r.completed, "2 of 2 workstreams done.");
        assert_eq!(r.in_progress, "autoloop has finished its roadmap.");
        assert_eq!(r.remaining, "Nothing. Every workstream is done.");
    }
}
