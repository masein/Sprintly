//! Everything the task detail page needs:
//!
//!   Comments       — GET/POST /tasks/:key/comments, PATCH/DELETE /comments/:id
//!   Reactions      — POST/DELETE /reactions  (on task XOR comment)
//!   Activity feed  — GET /tasks/:key/activity
//!   Watchers       — GET/POST/DELETE /tasks/:key/watchers[/:user_id]
//!   Links          — POST /tasks/:key/links, DELETE /tasks/:key/links
//!   Attachments    — POST /tasks/:key/attachments (presign PUT),
//!                    POST /attachments/:id/complete,
//!                    GET  /tasks/:key/attachments (presigned GETs),
//!                    DELETE /attachments/:id

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{delete, get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;
use validator::Validate;

use crate::{
    domain::{
        permissions::Role as GlobalRole,
        permissions::{can, Action},
        projects as project_ctx,
    },
    infra::{events::Event, s3::Presigner, AppState},
    middleware::CurrentUser,
    AppError, AppResult,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/tasks/:task_key/comments",
            get(list_comments).post(create_comment),
        )
        .route(
            "/comments/:id",
            axum::routing::patch(edit_comment).delete(delete_comment),
        )
        .route("/reactions", post(add_reaction))
        .route("/reactions/:id", delete(remove_reaction))
        .route("/tasks/:task_key/activity", get(list_activity))
        .route(
            "/tasks/:task_key/watchers",
            get(list_watchers).post(add_watcher),
        )
        .route("/tasks/:task_key/watchers/:user_id", delete(remove_watcher))
        .route(
            "/tasks/:task_key/links",
            get(list_links).post(add_link).delete(remove_link),
        )
        .route("/tasks/:task_key/subtasks", get(list_subtasks))
        .route(
            "/tasks/:task_key/subtasks/order",
            axum::routing::put(reorder_subtasks),
        )
        .route("/tasks/:task_key/parent", axum::routing::put(set_parent))
        .route(
            "/tasks/:task_key/attachments",
            post(create_attachment).get(list_attachments),
        )
        .route("/attachments/:id", delete(delete_attachment))
        .route("/attachments/:id/complete", post(complete_attachment))
        .route("/attachments/:id/download", get(download_attachment))
}

// ─── DTOs ───────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct CommentDto {
    pub id: Uuid,
    pub task_id: Uuid,
    pub author_id: Option<Uuid>,
    pub author_handle: Option<String>,
    pub author_avatar_url: Option<String>,
    pub author_avatar_style: Option<String>,
    pub author_avatar_seed: Option<String>,
    pub parent_comment_id: Option<Uuid>,
    pub body: String,
    pub created_at: DateTime<Utc>,
    pub edited_at: Option<DateTime<Utc>>,
    pub reactions: Vec<ReactionGroupDto>,
}

#[derive(Debug, Serialize)]
pub struct ReactionGroupDto {
    pub emoji: String,
    pub count: i64,
    pub user_reacted: bool,
}

#[derive(Debug, Deserialize, Validate)]
pub struct CreateCommentReq {
    #[validate(length(min = 1, max = 10_000))]
    pub body: String,
    pub parent_comment_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, Validate)]
pub struct EditCommentReq {
    #[validate(length(min = 1, max = 10_000))]
    pub body: String,
}

#[derive(Debug, Deserialize)]
pub struct ReactionTarget {
    pub task_key: Option<String>,
    pub comment_id: Option<Uuid>,
    pub emoji: String,
}

#[derive(Debug, Serialize)]
pub struct ActivityDto {
    pub id: Uuid,
    pub task_id: Uuid,
    pub actor_id: Option<Uuid>,
    pub actor_handle: Option<String>,
    pub kind: String,
    pub payload: serde_json::Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct WatcherDto {
    pub user_id: Uuid,
    pub handle: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub avatar_style: Option<String>,
    pub avatar_seed: Option<String>,
    pub added_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct AddWatcherReq {
    pub user_id: Uuid,
}

#[derive(Debug, Deserialize)]
pub struct LinkReq {
    pub to_task_key: String,
    pub kind: String,
}

#[derive(Debug, Deserialize, Validate)]
pub struct CreateAttachmentReq {
    #[validate(length(min = 1, max = 255))]
    pub filename: String,
    #[validate(length(min = 1, max = 200))]
    pub mime_type: String,
}

#[derive(Debug, Serialize)]
pub struct AttachmentInitDto {
    pub id: Uuid,
    pub upload_url: String,
    pub storage_key: String,
    pub expires_in: u32,
}

#[derive(Debug, Deserialize)]
pub struct CompleteAttachmentReq {
    pub size_bytes: i64,
    pub checksum: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AttachmentDto {
    pub id: Uuid,
    pub task_id: Uuid,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: Option<i64>,
    pub status: String,
    pub download_url: Option<String>,
    pub uploader_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

// ─── handlers: comments ─────────────────────────────────────────────────────

async fn list_comments(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(task_key): Path<String>,
) -> AppResult<impl IntoResponse> {
    let task = resolve_task(&state.db, &task_key).await?;
    let ctx = project_ctx::load_by_id(&state.db, task.project_id, user.id).await?;
    if !can(&user.as_actor(), Action::ViewBoard, ctx.as_resource()) {
        return Err(AppError::Forbidden);
    }

    let rows = sqlx::query!(
        r#"
        SELECT c.id            AS "id!: Uuid",
               c.task_id       AS "task_id!: Uuid",
               c.author_id,
               u.handle        AS "author_handle?: String",
               u.avatar_url    AS "author_avatar_url?: String",
               u.avatar_style  AS "author_avatar_style?: String",
               u.avatar_seed   AS "author_avatar_seed?: String",
               c.parent_comment_id,
               c.body          AS "body!: String",
               c.created_at    AS "created_at!: DateTime<Utc>",
               c.edited_at
        FROM   task_comments c
        LEFT JOIN users u ON u.id = c.author_id
        WHERE  c.task_id = $1 AND c.deleted_at IS NULL
        ORDER BY c.created_at ASC
        "#,
        task.id
    )
    .fetch_all(&state.db)
    .await?;

    // Fetch reactions for all comments in one shot to avoid N+1.
    let comment_ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let reactions = if comment_ids.is_empty() {
        Vec::new()
    } else {
        sqlx::query!(
            r#"
            SELECT comment_id  AS "comment_id!: Uuid",
                   emoji       AS "emoji!: String",
                   COUNT(*)    AS "count!: i64",
                   bool_or(user_id = $2) AS "user_reacted!: bool"
            FROM   task_reactions
            WHERE  comment_id = ANY($1)
            GROUP  BY comment_id, emoji
            ORDER  BY emoji
            "#,
            &comment_ids,
            user.id
        )
        .fetch_all(&state.db)
        .await?
    };

    let items: Vec<CommentDto> = rows
        .into_iter()
        .map(|r| CommentDto {
            id: r.id,
            task_id: r.task_id,
            author_id: r.author_id,
            author_handle: r.author_handle,
            author_avatar_url: r.author_avatar_url,
            author_avatar_style: r.author_avatar_style,
            author_avatar_seed: r.author_avatar_seed,
            parent_comment_id: r.parent_comment_id,
            body: r.body,
            created_at: r.created_at,
            edited_at: r.edited_at,
            reactions: reactions
                .iter()
                .filter(|x| x.comment_id == r.id)
                .map(|x| ReactionGroupDto {
                    emoji: x.emoji.clone(),
                    count: x.count,
                    user_reacted: x.user_reacted,
                })
                .collect(),
        })
        .collect();
    Ok(Json(serde_json::json!({ "items": items })))
}

async fn create_comment(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(task_key): Path<String>,
    Json(req): Json<CreateCommentReq>,
) -> AppResult<impl IntoResponse> {
    req.validate()
        .map_err(|e| AppError::Validation(e.to_string()))?;
    let task = resolve_task(&state.db, &task_key).await?;
    let ctx = project_ctx::load_by_id(&state.db, task.project_id, user.id).await?;
    if !can(&user.as_actor(), Action::EditTask, ctx.as_resource()) {
        // Leads & contributors comment; watcher-role members and viewers
        // read. (This said so for years while checking a leads-only action.)
        return Err(AppError::Forbidden);
    }

    let id = Uuid::now_v7();
    let mut tx = state.db.begin().await?;
    let insert = sqlx::query(
        r#"
        INSERT INTO task_comments (id, task_id, author_id, parent_comment_id, body)
        VALUES ($1, $2, $3, $4, $5)
        "#,
    )
    .bind(id)
    .bind(task.id)
    .bind(user.id)
    .bind(req.parent_comment_id)
    .bind(&req.body)
    .execute(&mut *tx)
    .await;

    if let Err(sqlx::Error::Database(db)) = &insert {
        // Threading trigger raises a generic exception.
        if let Some(msg) = db.message().split('\n').next() {
            if msg.contains("one level deep") {
                return Err(AppError::BadRequest(
                    "replies can be one level deep only".into(),
                ));
            }
        }
    }
    insert?;

    crate::domain::tasks::log_activity(
        &mut tx,
        task.id,
        Some(user.id),
        "commented",
        &serde_json::json!({
            "comment_id": id,
        }),
    )
    .await?;
    tx.commit().await?;

    crate::infra::events::publish(
        &state.redis,
        &Event::CommentCreated {
            project_id: task.project_id,
            task_id: task.id,
            comment_id: id,
        },
    )
    .await;

    // Fan-out notifications: @mentions first, then watchers (minus anyone
    // already mentioned). All best-effort; notify() skips the author.
    {
        use crate::domain::notifications as notif;
        let link = format!("/tasks/{task_key}");
        let snippet: String = req.body.chars().take(140).collect();

        let mentioned = notif::resolve_handles(&state.db, &notif::parse_mentions(&req.body))
            .await
            .unwrap_or_default();
        for uid in &mentioned {
            let _ = notif::notify(
                &state.db,
                &state.redis,
                *uid,
                user.id,
                "mention",
                &format!("You were mentioned on {task_key}"),
                Some(&snippet),
                Some(&link),
                Some(task.id),
            )
            .await;
        }

        let watchers: Vec<Uuid> =
            sqlx::query_scalar(r#"SELECT user_id FROM task_watchers WHERE task_id = $1"#)
                .bind(task.id)
                .fetch_all(&state.db)
                .await
                .unwrap_or_default();
        for uid in watchers {
            if !mentioned.contains(&uid) {
                let _ = notif::notify(
                    &state.db,
                    &state.redis,
                    uid,
                    user.id,
                    "comment",
                    &format!("New comment on {task_key}"),
                    Some(&snippet),
                    Some(&link),
                    Some(task.id),
                )
                .await;
            }
        }
    }

    // Outbound webhooks (best-effort).
    let _ = crate::domain::webhooks::dispatch(
        &state.db,
        task.project_id,
        "comment.created",
        serde_json::json!({ "task_id": task.id, "comment_id": id, "task_key": task_key }),
    )
    .await;

    let dto = fetch_one_comment(&state.db, id, user.id).await?;
    Ok((StatusCode::CREATED, Json(dto)))
}

async fn edit_comment(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(req): Json<EditCommentReq>,
) -> AppResult<impl IntoResponse> {
    req.validate()
        .map_err(|e| AppError::Validation(e.to_string()))?;
    let c = sqlx::query!(
        r#"
        SELECT task_id   AS "task_id!: Uuid",
               author_id
        FROM   task_comments WHERE id = $1 AND deleted_at IS NULL
        "#,
        id
    )
    .fetch_optional(&state.db)
    .await?
    .ok_or(AppError::NotFound)?;

    if user.role != GlobalRole::Admin && c.author_id != Some(user.id) {
        return Err(AppError::Forbidden);
    }

    sqlx::query(r#"UPDATE task_comments SET body = $1, edited_at = now() WHERE id = $2"#)
        .bind(&req.body)
        .bind(id)
        .execute(&state.db)
        .await?;

    let dto = fetch_one_comment(&state.db, id, user.id).await?;
    Ok(Json(dto))
}

async fn delete_comment(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    let c = sqlx::query!(
        r#"SELECT author_id FROM task_comments WHERE id = $1 AND deleted_at IS NULL"#,
        id
    )
    .fetch_optional(&state.db)
    .await?
    .ok_or(AppError::NotFound)?;

    if user.role != GlobalRole::Admin && c.author_id != Some(user.id) {
        return Err(AppError::Forbidden);
    }

    sqlx::query("UPDATE task_comments SET deleted_at = now() WHERE id = $1")
        .bind(id)
        .execute(&state.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ─── handlers: reactions ────────────────────────────────────────────────────

async fn add_reaction(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(req): Json<ReactionTarget>,
) -> AppResult<impl IntoResponse> {
    // Must specify exactly one target.
    let (task_id, comment_id, project_id) = match (req.task_key.as_deref(), req.comment_id) {
        (Some(k), None) => {
            let t = resolve_task(&state.db, k).await?;
            (Some(t.id), None, t.project_id)
        }
        (None, Some(cid)) => {
            let project_id: Uuid = sqlx::query_scalar(
                r#"SELECT t.project_id
                     FROM task_comments c
                     JOIN tasks t ON t.id = c.task_id AND t.deleted_at IS NULL
                    WHERE c.id = $1 AND c.deleted_at IS NULL"#,
            )
            .bind(cid)
            .fetch_optional(&state.db)
            .await?
            .ok_or(AppError::NotFound)?;
            (None, Some(cid), project_id)
        }
        _ => {
            return Err(AppError::BadRequest(
                "target task_key XOR comment_id".into(),
            ))
        }
    };
    // Reacting follows commenting's rule (EditTask: leads and contributors of
    // a live project). It used to have no check at all — any signed-in user,
    // member or not, could react anywhere, and 201-vs-404 confirmed which
    // task keys exist in projects they can't see. Outsiders get the same 404
    // as a missing target.
    let ctx = project_ctx::load_by_id(&state.db, project_id, user.id).await?;
    if !can(&user.as_actor(), Action::ViewBoard, ctx.as_resource()) {
        return Err(AppError::NotFound);
    }
    if !can(&user.as_actor(), Action::EditTask, ctx.as_resource()) {
        return Err(AppError::Forbidden);
    }

    if !is_emoji_ok(&req.emoji) {
        return Err(AppError::BadRequest("emoji invalid".into()));
    }

    let insert = sqlx::query(
        r#"
        INSERT INTO task_reactions (id, task_id, comment_id, user_id, emoji)
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT DO NOTHING
        "#,
    )
    .bind(Uuid::now_v7())
    .bind(task_id)
    .bind(comment_id)
    .bind(user.id)
    .bind(&req.emoji)
    .execute(&state.db)
    .await?;

    if insert.rows_affected() == 0 {
        return Ok(StatusCode::OK); // already reacted; idempotent
    }
    Ok(StatusCode::CREATED)
}

async fn remove_reaction(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    let n = sqlx::query("DELETE FROM task_reactions WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user.id)
        .execute(&state.db)
        .await?;
    if n.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

// ─── handlers: activity ─────────────────────────────────────────────────────

async fn list_activity(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(task_key): Path<String>,
) -> AppResult<impl IntoResponse> {
    let task = resolve_task(&state.db, &task_key).await?;
    let ctx = project_ctx::load_by_id(&state.db, task.project_id, user.id).await?;
    if !can(&user.as_actor(), Action::ViewBoard, ctx.as_resource()) {
        return Err(AppError::Forbidden);
    }
    let rows = sqlx::query!(
        r#"
        SELECT a.id          AS "id!: Uuid",
               a.task_id     AS "task_id!: Uuid",
               a.actor_id,
               u.handle      AS "actor_handle?: String",
               a.kind        AS "kind!: String",
               a.payload     AS "payload!: serde_json::Value",
               a.created_at  AS "created_at!: DateTime<Utc>"
        FROM   task_activity a
        LEFT JOIN users u ON u.id = a.actor_id
        WHERE  a.task_id = $1
        ORDER  BY a.created_at DESC
        LIMIT  200
        "#,
        task.id
    )
    .fetch_all(&state.db)
    .await?;
    let items: Vec<ActivityDto> = rows
        .into_iter()
        .map(|r| ActivityDto {
            id: r.id,
            task_id: r.task_id,
            actor_id: r.actor_id,
            actor_handle: r.actor_handle,
            kind: r.kind,
            payload: r.payload,
            created_at: r.created_at,
        })
        .collect();
    Ok(Json(serde_json::json!({ "items": items })))
}

// ─── handlers: watchers ─────────────────────────────────────────────────────

/// Adding or removing *someone else* as a watcher. The team does this — leads
/// and contributors — not just leads: telling a teammate "keep an eye on this"
/// is everyday collaboration, not project administration (QA report 6). Read-
/// only `watcher`-role members can still watch and unwatch themselves.
fn may_manage_watchers(user: &CurrentUser, ctx: &project_ctx::ProjectContext) -> bool {
    use crate::domain::permissions::ProjectRole;
    can(&user.as_actor(), Action::EditProject, ctx.as_resource())
        || (!ctx.archived
            && ctx.actor_role == Some(ProjectRole::Contributor)
            && user.role != crate::domain::permissions::Role::Viewer)
}

async fn list_watchers(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(task_key): Path<String>,
) -> AppResult<impl IntoResponse> {
    let task = resolve_task(&state.db, &task_key).await?;
    let ctx = project_ctx::load_by_id(&state.db, task.project_id, user.id).await?;
    if !can(&user.as_actor(), Action::ViewBoard, ctx.as_resource()) {
        return Err(AppError::Forbidden);
    }
    let rows = sqlx::query!(
        r#"
        SELECT w.user_id      AS "user_id!: Uuid",
               u.handle       AS "handle!: String",
               u.display_name AS "display_name!: String",
               u.avatar_url,
               u.avatar_style,
               u.avatar_seed,
               w.added_at     AS "added_at!: DateTime<Utc>"
        FROM   task_watchers w
        JOIN   users u ON u.id = w.user_id
        WHERE  w.task_id = $1 AND u.deleted_at IS NULL
        ORDER  BY u.handle
        "#,
        task.id
    )
    .fetch_all(&state.db)
    .await?;
    let items: Vec<WatcherDto> = rows
        .into_iter()
        .map(|r| WatcherDto {
            user_id: r.user_id,
            handle: r.handle,
            display_name: r.display_name,
            avatar_url: r.avatar_url,
            avatar_style: r.avatar_style,
            avatar_seed: r.avatar_seed,
            added_at: r.added_at,
        })
        .collect();
    Ok(Json(serde_json::json!({ "items": items })))
}

async fn add_watcher(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(task_key): Path<String>,
    Json(req): Json<AddWatcherReq>,
) -> AppResult<impl IntoResponse> {
    let task = resolve_task(&state.db, &task_key).await?;
    let ctx = project_ctx::load_by_id(&state.db, task.project_id, user.id).await?;
    // Self-add is always allowed (if you can view, you can watch yourself).
    let actor_can_view = can(&user.as_actor(), Action::ViewBoard, ctx.as_resource());
    let adding_self = req.user_id == user.id;
    if !actor_can_view || (!adding_self && !may_manage_watchers(&user, &ctx)) {
        return Err(AppError::Forbidden);
    }
    // Only people on the project can watch it: a watcher who can't open the
    // task would get notifications about work they're not allowed to see.
    // (Also turns an unknown user id into a clear 400 instead of an FK 500.)
    if !adding_self {
        let member: bool = sqlx::query_scalar(
            r#"SELECT EXISTS (
                   SELECT 1 FROM project_members pm
                   JOIN users u ON u.id = pm.user_id
                   WHERE pm.project_id = $1 AND pm.user_id = $2 AND u.deleted_at IS NULL
               )"#,
        )
        .bind(task.project_id)
        .bind(req.user_id)
        .fetch_one(&state.db)
        .await?;
        if !member {
            return Err(AppError::BadRequest(
                "only members of this project can watch its tasks".into(),
            ));
        }
    }
    sqlx::query(
        r#"
        INSERT INTO task_watchers (task_id, user_id) VALUES ($1, $2)
        ON CONFLICT DO NOTHING
        "#,
    )
    .bind(task.id)
    .bind(req.user_id)
    .execute(&state.db)
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_watcher(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((task_key, target)): Path<(String, Uuid)>,
) -> AppResult<impl IntoResponse> {
    let task = resolve_task(&state.db, &task_key).await?;
    let ctx = project_ctx::load_by_id(&state.db, task.project_id, user.id).await?;
    let removing_self = target == user.id;
    if !removing_self && !may_manage_watchers(&user, &ctx) {
        return Err(AppError::Forbidden);
    }
    sqlx::query("DELETE FROM task_watchers WHERE task_id = $1 AND user_id = $2")
        .bind(task.id)
        .bind(target)
        .execute(&state.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ─── handlers: links ────────────────────────────────────────────────────────

async fn add_link(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(task_key): Path<String>,
    Json(req): Json<LinkReq>,
) -> AppResult<impl IntoResponse> {
    if !matches!(
        req.kind.as_str(),
        "blocks" | "relates_to" | "duplicates" | "parent_of"
    ) {
        return Err(AppError::BadRequest("kind invalid".into()));
    }
    let from = resolve_task(&state.db, &task_key).await?;
    let ctx = project_ctx::load_by_id(&state.db, from.project_id, user.id).await?;
    if !can(&user.as_actor(), Action::EditTask, ctx.as_resource()) {
        return Err(AppError::Forbidden);
    }
    crate::domain::agent_board::forbid_task(&state.db, from.id).await?;
    // The target must be a task the caller can see. Otherwise linking to
    // `OTHER-7` and reading the link list back would disclose another
    // project's titles and statuses. Hidden and missing both answer 404, so
    // this isn't an existence oracle either.
    let to = resolve_task(&state.db, &req.to_task_key).await?;
    if to.project_id != from.project_id {
        let to_ctx = project_ctx::load_by_id(&state.db, to.project_id, user.id).await?;
        if !can(&user.as_actor(), Action::ViewBoard, to_ctx.as_resource()) {
            return Err(AppError::NotFound);
        }
    }
    if from.id == to.id {
        return Err(AppError::BadRequest("cannot link a task to itself".into()));
    }
    sqlx::query(
        r#"
        INSERT INTO task_links (from_task_id, to_task_id, kind) VALUES ($1, $2, $3)
        ON CONFLICT DO NOTHING
        "#,
    )
    .bind(from.id)
    .bind(to.id)
    .bind(&req.kind)
    .execute(&state.db)
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_link(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(task_key): Path<String>,
    Json(req): Json<LinkReq>,
) -> AppResult<impl IntoResponse> {
    let from = resolve_task(&state.db, &task_key).await?;
    let ctx = project_ctx::load_by_id(&state.db, from.project_id, user.id).await?;
    if !can(&user.as_actor(), Action::EditTask, ctx.as_resource()) {
        return Err(AppError::Forbidden);
    }
    crate::domain::agent_board::forbid_task(&state.db, from.id).await?;
    let to = resolve_task(&state.db, &req.to_task_key).await?;
    sqlx::query(
        r#"DELETE FROM task_links
           WHERE from_task_id = $1 AND to_task_id = $2 AND kind = $3"#,
    )
    .bind(from.id)
    .bind(to.id)
    .bind(&req.kind)
    .execute(&state.db)
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ─── handlers: links list + subtasks list ──────────────────────────────────

#[derive(Debug, Serialize)]
pub struct LinkDto {
    pub kind: String,
    pub direction: String, // "outgoing" | "incoming"
    pub other_task_key: String,
    pub other_task_title: String,
    pub other_status: String,
}

async fn list_links(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(task_key): Path<String>,
) -> AppResult<impl IntoResponse> {
    let task = resolve_task(&state.db, &task_key).await?;
    let ctx = project_ctx::load_by_id(&state.db, task.project_id, user.id).await?;
    if !can(&user.as_actor(), Action::ViewBoard, ctx.as_resource()) {
        return Err(AppError::Forbidden);
    }
    let rows = sqlx::query!(
        r#"
        SELECT l.kind         AS "kind!: String",
               'outgoing'     AS "direction!: String",
               t2.key         AS "other_key!: String",
               t2.title       AS "other_title!: String",
               t2.status      AS "other_status!: String"
        FROM   task_links l
        JOIN   tasks t2 ON t2.id = l.to_task_id
        WHERE  l.from_task_id = $1 AND t2.deleted_at IS NULL
        UNION ALL
        SELECT l.kind,
               'incoming',
               t1.key,
               t1.title,
               t1.status
        FROM   task_links l
        JOIN   tasks t1 ON t1.id = l.from_task_id
        WHERE  l.to_task_id = $1 AND t1.deleted_at IS NULL
        "#,
        task.id
    )
    .fetch_all(&state.db)
    .await?;
    // Links can cross projects (and could be created before the visibility
    // check in `add_link` existed), so only show the ones whose other end
    // the caller may see.
    let visible = visible_task_keys(
        &state.db,
        &user,
        rows.iter().map(|r| r.other_key.clone()).collect(),
    )
    .await?;
    let items: Vec<LinkDto> = rows
        .into_iter()
        .filter(|r| visible.contains(&r.other_key))
        .map(|r| LinkDto {
            kind: r.kind,
            direction: r.direction,
            other_task_key: r.other_key,
            other_task_title: r.other_title,
            other_status: r.other_status,
        })
        .collect();
    Ok(Json(serde_json::json!({ "items": items })))
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct SubtaskDto {
    pub key: String,
    pub title: String,
    pub status: String,
    /// Shown, and editable, on the parent's subtask list (QA report 7).
    pub priority: String,
    pub assignee_id: Option<Uuid>,
    /// Surfaced so the parent's detail panel can roll estimates up — QA's
    /// "the parent never notices its children's estimates".
    pub estimate_minutes: Option<i32>,
}

async fn list_subtasks(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(task_key): Path<String>,
) -> AppResult<impl IntoResponse> {
    let task = resolve_task(&state.db, &task_key).await?;
    let ctx = project_ctx::load_by_id(&state.db, task.project_id, user.id).await?;
    if !can(&user.as_actor(), Action::ViewBoard, ctx.as_resource()) {
        return Err(AppError::Forbidden);
    }
    let items: Vec<SubtaskDto> = sqlx::query_as(
        r#"
        SELECT key, title, status, priority, assignee_id, estimate_minutes
        FROM   tasks
        WHERE  parent_task_id = $1 AND deleted_at IS NULL
        -- Hand-arranged first; never-arranged (new) ones after, oldest first.
        ORDER BY subtask_position ASC NULLS LAST, created_at ASC, id ASC
        "#,
    )
    .bind(task.id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(serde_json::json!({ "items": items })))
}

#[derive(Debug, Deserialize)]
pub struct ReorderSubtasksReq {
    /// Every live subtask's key, in the wanted order.
    pub keys: Vec<String>,
}

/// Put a task's subtasks in the given order (QA report 6: drag-and-drop
/// reordering). The list must name exactly the current live subtasks — not a
/// subset, no strangers. A list that disagrees means someone added, removed,
/// or moved a subtask since the client loaded it, and applying a stale order
/// would silently shuffle work the dragger never saw: 409, reload, try again.
async fn reorder_subtasks(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(task_key): Path<String>,
    Json(req): Json<ReorderSubtasksReq>,
) -> AppResult<impl IntoResponse> {
    let task = resolve_task(&state.db, &task_key).await?;
    let ctx = project_ctx::load_by_id(&state.db, task.project_id, user.id).await?;
    if !can(&user.as_actor(), Action::EditTask, ctx.as_resource()) {
        return Err(AppError::Forbidden);
    }
    crate::domain::agent_board::forbid_task(&state.db, task.id).await?;
    if req.keys.len() > 500 {
        return Err(AppError::BadRequest(
            "too many subtasks in one reorder".into(),
        ));
    }

    let mut tx = state.db.begin().await?;
    // Lock the family so two simultaneous drags serialise instead of
    // interleaving their positions.
    let mut current: Vec<String> = sqlx::query_scalar(
        r#"SELECT key FROM tasks
           WHERE parent_task_id = $1 AND deleted_at IS NULL
           FOR UPDATE"#,
    )
    .bind(task.id)
    .fetch_all(&mut *tx)
    .await?;
    let mut wanted = req.keys.clone();
    current.sort();
    wanted.sort();
    if current != wanted {
        return Err(AppError::Conflict(
            "the subtask list changed since you loaded it — reload and try again".into(),
        ));
    }

    sqlx::query(
        r#"
        UPDATE tasks t
        SET    subtask_position = o.n
        FROM   unnest($2::text[]) WITH ORDINALITY AS o(key, n)
        WHERE  t.parent_task_id = $1 AND t.key = o.key AND t.deleted_at IS NULL
        "#,
    )
    .bind(task.id)
    .bind(&req.keys)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct SetParentReq {
    /// A task key to become a subtask of, or null to promote to top-level.
    pub parent_key: Option<String>,
}

/// Convert a task into a subtask, promote a subtask back to a task, or move a
/// subtask to a different parent — one endpoint, `parent_key` decides.
///
/// The hierarchy stays one level deep on purpose (that's all the panel and
/// the rollups understand), so: the parent can't itself be a subtask, and a
/// task with subtasks of its own can't be demoted. Becoming a subtask also
/// drops the task from its sprint — subtasks roll up under their parent
/// everywhere else, so leaving a stale sprint membership behind would count
/// it twice.
async fn set_parent(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(task_key): Path<String>,
    Json(req): Json<SetParentReq>,
) -> AppResult<impl IntoResponse> {
    let task = resolve_task(&state.db, &task_key).await?;
    let ctx = project_ctx::load_by_id(&state.db, task.project_id, user.id).await?;
    if !can(&user.as_actor(), Action::EditTask, ctx.as_resource()) {
        return Err(AppError::Forbidden);
    }
    crate::domain::agent_board::forbid_task(&state.db, task.id).await?;
    if let Some(parent_key) = req.parent_key.as_deref() {
        crate::domain::agent_board::forbid_task_key(&state.db, task.project_id, parent_key).await?;
    }

    match req.parent_key.as_deref() {
        None => {
            // Promote to a top-level task. Its column/board were never
            // cleared, so it simply reappears where it last lived.
            sqlx::query(
                "UPDATE tasks SET parent_task_id = NULL, subtask_position = NULL WHERE id = $1",
            )
            .bind(task.id)
            .execute(&state.db)
            .await?;
        }
        Some(parent_key) => {
            let parent = sqlx::query!(
                r#"
                SELECT id             AS "id!: Uuid",
                       project_id     AS "project_id!: Uuid",
                       parent_task_id
                FROM   tasks WHERE key = $1 AND deleted_at IS NULL
                "#,
                parent_key
            )
            .fetch_optional(&state.db)
            .await?
            .ok_or(AppError::NotFound)?;
            if parent.id == task.id {
                return Err(AppError::BadRequest(
                    "a task can't be its own parent".into(),
                ));
            }
            if parent.project_id != task.project_id {
                return Err(AppError::BadRequest(
                    "parent must be in the same project".into(),
                ));
            }
            if parent.parent_task_id.is_some() {
                return Err(AppError::BadRequest(
                    "that parent is itself a subtask — subtasks go one level deep".into(),
                ));
            }
            let children: i64 = sqlx::query_scalar(
                r#"SELECT COUNT(*) FROM tasks
                   WHERE parent_task_id = $1 AND deleted_at IS NULL"#,
            )
            .bind(task.id)
            .fetch_one(&state.db)
            .await?;
            if children > 0 {
                return Err(AppError::Conflict(
                    "this task has subtasks of its own — promote or move them first".into(),
                ));
            }
            // A new family: take the slot after the new parent's last
            // subtask, rather than keeping a position from the old family
            // that would collide with a sibling's.
            sqlx::query(
                r#"UPDATE tasks
                   SET parent_task_id = $2, sprint_id = NULL,
                       subtask_position = (
                           SELECT COALESCE(MAX(subtask_position), 0) + 1 FROM tasks
                           WHERE parent_task_id = $2 AND deleted_at IS NULL AND id <> $1
                       )
                   WHERE id = $1"#,
            )
            .bind(task.id)
            .bind(parent.id)
            .execute(&state.db)
            .await?;
        }
    }

    let mut tx = state.db.begin().await?;
    crate::domain::tasks::log_activity(
        &mut tx,
        task.id,
        Some(user.id),
        "reparented",
        &serde_json::json!({ "parent_key": req.parent_key }),
    )
    .await?;
    tx.commit().await?;

    crate::infra::events::publish(
        &state.redis,
        &Event::TaskUpdated {
            project_id: task.project_id,
            task_id: task.id,
            key: task_key.clone(),
        },
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

// ─── handlers: attachments ──────────────────────────────────────────────────

/// The host the browser reached us on, as the reverse proxy reports it —
/// `X-Forwarded-Host` (Caddy sets it to the incoming `Host`), else `Host`.
/// That is also the `Host` MinIO will see on the `/s3` request, since both go
/// through the same proxies. No scheme: presigned links are relative, so the
/// browser supplies the page's own. `None` when nothing usable is present; the
/// presigner then falls back to the public URL's host.
fn request_host(headers: &HeaderMap) -> Option<String> {
    let get = |k: &str| {
        headers
            .get(k)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.split(',').next().unwrap_or(v).trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let host = get("x-forwarded-host").or_else(|| get("host"))?;
    // A Host header can't carry a scheme, so it can't carry an injection —
    // but it can carry junk; keep it to what a hostname looks like.
    if !host
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
    {
        return None;
    }
    Some(host)
}

/// Presigner for a browser-facing URL: signs for the host the caller actually
/// used when `MINIO_PUBLIC_ENDPOINT` is a path, verbatim otherwise.
pub(crate) fn presigner_for<'a>(state: &'a AppState, headers: &HeaderMap) -> Presigner<'a> {
    let host = request_host(headers);
    Presigner::for_request(&state.cfg.minio, host.as_deref(), &state.cfg.public_url)
}

/// Where the UI sends people to download a file: a stable, same-origin API
/// link instead of the presigned URL itself. A presigned URL is a bearer
/// token with a ten-minute life baked into the page — leave the task open,
/// click later, and the browser gets an `AccessDenied: Request has expired`
/// XML page. This link checks access at click time and only then redirects
/// to a freshly signed (short-lived) one.
fn download_path(id: Uuid) -> String {
    format!("/api/v1/attachments/{id}/download")
}

async fn download_attachment(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    let row = sqlx::query!(
        r#"
        SELECT a.filename    AS "filename!: String",
               a.storage_key AS "storage_key!: String",
               a.status      AS "status!: String",
               t.project_id  AS "project_id!: Uuid"
        FROM   task_attachments a
        JOIN   tasks t ON t.id = a.task_id
        WHERE  a.id = $1 AND a.deleted_at IS NULL AND t.deleted_at IS NULL
        "#,
        id
    )
    .fetch_optional(&state.db)
    .await?
    .ok_or(AppError::NotFound)?;
    let ctx = project_ctx::load_by_id(&state.db, row.project_id, user.id).await?;
    if !can(&user.as_actor(), Action::ViewBoard, ctx.as_resource()) {
        return Err(AppError::Forbidden);
    }
    if row.status != "ready" {
        return Err(AppError::Conflict("that upload never finished".into()));
    }
    let url = presigner_for(&state, &headers).get(&row.storage_key, Some(&row.filename), 120);
    Ok((
        StatusCode::FOUND,
        [
            (axum::http::header::LOCATION, url),
            // The redirect target is a signed bearer URL: keep it out of caches.
            (axum::http::header::CACHE_CONTROL, "no-store".to_string()),
        ],
    ))
}

async fn create_attachment(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Path(task_key): Path<String>,
    Json(req): Json<CreateAttachmentReq>,
) -> AppResult<impl IntoResponse> {
    req.validate()
        .map_err(|e| AppError::Validation(e.to_string()))?;
    let task = resolve_task(&state.db, &task_key).await?;
    let ctx = project_ctx::load_by_id(&state.db, task.project_id, user.id).await?;
    if !can(&user.as_actor(), Action::EditTask, ctx.as_resource()) {
        return Err(AppError::Forbidden);
    }
    crate::domain::agent_board::forbid_task(&state.db, task.id).await?;

    let id = Uuid::now_v7();
    let storage_key = format!("tasks/{}/{}", task.id, id);
    sqlx::query(
        r#"
        INSERT INTO task_attachments (
            id, task_id, uploader_id, filename, mime_type, storage_key, status
        ) VALUES ($1, $2, $3, $4, $5, $6, 'pending')
        "#,
    )
    .bind(id)
    .bind(task.id)
    .bind(user.id)
    .bind(&req.filename)
    .bind(&req.mime_type)
    .bind(&storage_key)
    .execute(&state.db)
    .await?;

    let signer = presigner_for(&state, &headers);
    let upload_url = signer.put(&storage_key, &req.mime_type, 600);

    Ok((
        StatusCode::CREATED,
        Json(AttachmentInitDto {
            id,
            upload_url,
            storage_key,
            expires_in: 600,
        }),
    ))
}

async fn complete_attachment(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(req): Json<CompleteAttachmentReq>,
) -> AppResult<impl IntoResponse> {
    let row = sqlx::query!(
        r#"
        SELECT task_id     AS "task_id!: Uuid",
               uploader_id,
               status      AS "status!: String"
        FROM   task_attachments WHERE id = $1 AND deleted_at IS NULL
        "#,
        id
    )
    .fetch_optional(&state.db)
    .await?
    .ok_or(AppError::NotFound)?;

    // Only the uploader (or an admin) can complete.
    if user.role != GlobalRole::Admin && row.uploader_id != Some(user.id) {
        return Err(AppError::Forbidden);
    }
    if row.status != "pending" {
        return Err(AppError::Conflict("attachment already finalized".into()));
    }
    sqlx::query(
        r#"
        UPDATE task_attachments
           SET status = 'ready', size_bytes = $2, checksum = $3
         WHERE id = $1
        "#,
    )
    .bind(id)
    .bind(req.size_bytes)
    .bind(req.checksum.as_deref())
    .execute(&state.db)
    .await?;

    // Activity stamp.
    let mut tx = state.db.begin().await?;
    crate::domain::tasks::log_activity(
        &mut tx,
        row.task_id,
        Some(user.id),
        "attached",
        &serde_json::json!({ "attachment_id": id }),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_attachments(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(task_key): Path<String>,
) -> AppResult<impl IntoResponse> {
    let task = resolve_task(&state.db, &task_key).await?;
    let ctx = project_ctx::load_by_id(&state.db, task.project_id, user.id).await?;
    if !can(&user.as_actor(), Action::ViewBoard, ctx.as_resource()) {
        return Err(AppError::Forbidden);
    }

    let rows = sqlx::query!(
        r#"
        SELECT id          AS "id!: Uuid",
               task_id     AS "task_id!: Uuid",
               filename    AS "filename!: String",
               mime_type   AS "mime_type!: String",
               size_bytes,
               storage_key AS "storage_key!: String",
               status      AS "status!: String",
               uploader_id,
               created_at  AS "created_at!: DateTime<Utc>"
        FROM   task_attachments
        WHERE  task_id = $1 AND deleted_at IS NULL
        ORDER  BY created_at DESC
        "#,
        task.id
    )
    .fetch_all(&state.db)
    .await?;

    let items: Vec<AttachmentDto> = rows
        .into_iter()
        .map(|r| AttachmentDto {
            id: r.id,
            task_id: r.task_id,
            filename: r.filename.clone(),
            mime_type: r.mime_type,
            size_bytes: r.size_bytes,
            status: r.status.clone(),
            download_url: if r.status == "ready" {
                Some(download_path(r.id))
            } else {
                None
            },
            uploader_id: r.uploader_id,
            created_at: r.created_at,
        })
        .collect();

    Ok(Json(serde_json::json!({ "items": items })))
}

async fn delete_attachment(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    let row = sqlx::query!(
        r#"
        SELECT a.task_id     AS "task_id!: Uuid",
               a.uploader_id,
               b.project_id  AS "project_id!: Uuid"
        FROM   task_attachments a
        JOIN   tasks t ON t.id = a.task_id
        JOIN   boards b ON b.id = t.board_id
        WHERE  a.id = $1 AND a.deleted_at IS NULL
        "#,
        id
    )
    .fetch_optional(&state.db)
    .await?
    .ok_or(AppError::NotFound)?;

    let ctx = project_ctx::load_by_id(&state.db, row.project_id, user.id).await?;
    let is_uploader = row.uploader_id == Some(user.id);
    let can_admin_delete = can(&user.as_actor(), Action::EditProject, ctx.as_resource());
    if !is_uploader && !can_admin_delete {
        return Err(AppError::Forbidden);
    }
    sqlx::query("UPDATE task_attachments SET deleted_at = now() WHERE id = $1")
        .bind(id)
        .execute(&state.db)
        .await?;
    // TODO(sprintly): a background job removes the underlying MinIO object.
    Ok(StatusCode::NO_CONTENT)
}

// ─── shared helpers ─────────────────────────────────────────────────────────

struct TaskRef {
    id: Uuid,
    project_id: Uuid,
}

/// The subset of `keys` naming live tasks the caller may view: tasks in a
/// (non-deleted) project they're a member of — any role, as for
/// `Action::ViewBoard` — or any task at all for a global admin.
async fn visible_task_keys(
    db: &PgPool,
    user: &CurrentUser,
    keys: Vec<String>,
) -> AppResult<std::collections::HashSet<String>> {
    if keys.is_empty() || user.role == GlobalRole::Admin {
        return Ok(keys.into_iter().collect());
    }
    let visible: Vec<String> = sqlx::query_scalar(
        r#"SELECT t.key
             FROM tasks t
             JOIN projects p ON p.id = t.project_id AND p.deleted_at IS NULL
             JOIN project_members pm ON pm.project_id = t.project_id AND pm.user_id = $2
            WHERE t.key = ANY($1) AND t.deleted_at IS NULL"#,
    )
    .bind(&keys)
    .bind(user.id)
    .fetch_all(db)
    .await?;
    Ok(visible.into_iter().collect())
}

async fn resolve_task(db: &PgPool, task_key: &str) -> AppResult<TaskRef> {
    let row = sqlx::query!(
        r#"
        SELECT id         AS "id!: Uuid",
               project_id AS "project_id!: Uuid"
        FROM   tasks
        WHERE  key = $1 AND deleted_at IS NULL
        "#,
        task_key
    )
    .fetch_optional(db)
    .await?
    .ok_or(AppError::NotFound)?;
    Ok(TaskRef {
        id: row.id,
        project_id: row.project_id,
    })
}

async fn fetch_one_comment(db: &PgPool, id: Uuid, viewer: Uuid) -> AppResult<CommentDto> {
    let r = sqlx::query!(
        r#"
        SELECT c.id            AS "id!: Uuid",
               c.task_id       AS "task_id!: Uuid",
               c.author_id,
               u.handle        AS "author_handle?: String",
               u.avatar_url    AS "author_avatar_url?: String",
               u.avatar_style  AS "author_avatar_style?: String",
               u.avatar_seed   AS "author_avatar_seed?: String",
               c.parent_comment_id,
               c.body          AS "body!: String",
               c.created_at    AS "created_at!: DateTime<Utc>",
               c.edited_at
        FROM   task_comments c
        LEFT JOIN users u ON u.id = c.author_id
        WHERE  c.id = $1 AND c.deleted_at IS NULL
        "#,
        id
    )
    .fetch_one(db)
    .await?;
    let reactions = sqlx::query!(
        r#"
        SELECT emoji      AS "emoji!: String",
               COUNT(*)   AS "count!: i64",
               bool_or(user_id = $2) AS "user_reacted!: bool"
        FROM   task_reactions
        WHERE  comment_id = $1
        GROUP  BY emoji
        ORDER  BY emoji
        "#,
        id,
        viewer
    )
    .fetch_all(db)
    .await?;
    Ok(CommentDto {
        id: r.id,
        task_id: r.task_id,
        author_id: r.author_id,
        author_handle: r.author_handle,
        author_avatar_url: r.author_avatar_url,
        author_avatar_style: r.author_avatar_style,
        author_avatar_seed: r.author_avatar_seed,
        parent_comment_id: r.parent_comment_id,
        body: r.body,
        created_at: r.created_at,
        edited_at: r.edited_at,
        reactions: reactions
            .into_iter()
            .map(|x| ReactionGroupDto {
                emoji: x.emoji,
                count: x.count,
                user_reacted: x.user_reacted,
            })
            .collect(),
    })
}

/// Minimal allowlist — we accept basic unicode emoji and short shortcode
/// strings (e.g. `:+1:`). Reject anything with line breaks or > 16 bytes.
fn is_emoji_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 16 && !s.contains(['\n', '\r', '\t'])
}

#[cfg(test)]
mod tests {
    use super::request_host;
    use axum::http::HeaderMap;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, v.parse().unwrap());
        }
        h
    }

    #[test]
    fn request_host_prefers_the_proxy_header() {
        assert_eq!(
            request_host(&headers(&[
                ("x-forwarded-host", "sprintly.example"),
                ("host", "caddy:80"),
            ])),
            Some("sprintly.example".into())
        );
        // First hop of a proxy chain.
        assert_eq!(
            request_host(&headers(&[("x-forwarded-host", "a.example, b.internal")])),
            Some("a.example".into())
        );
        // Dev without a proxy: plain Host.
        assert_eq!(
            request_host(&headers(&[("host", "localhost:8080")])),
            Some("localhost:8080".into())
        );
    }

    #[test]
    fn request_host_rejects_junk() {
        assert_eq!(
            request_host(&headers(&[("x-forwarded-host", "evil.example/../")])),
            None
        );
        assert_eq!(request_host(&headers(&[("host", "a b")])), None);
        assert_eq!(request_host(&HeaderMap::new()), None);
    }
}
