//! Auth endpoints.
//!
//!   POST /auth/register
//!   POST /auth/login
//!   POST /auth/logout
//!   POST /auth/refresh
//!   POST /auth/password/reset/request
//!   POST /auth/password/reset/confirm
//!
//! Cookies in play:
//!   sprintly_access  — JWT, HttpOnly, SameSite=Lax, ~15min TTL.
//!   sprintly_refresh — opaque, HttpOnly, SameSite=Lax, ~30d TTL, path=/api/v1/auth.
//!
//! Both are marked Secure when SPRINTLY_PUBLIC_URL starts with https://.

use std::net::SocketAddr;

use axum::{
    extract::{ConnectInfo, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use base64::Engine as _;
use chrono::{Duration, Utc};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;
use validator::Validate;

use crate::{
    config::Config,
    domain::{oidc, password, sessions, tokens, totp, two_factor},
    infra::AppState,
    middleware::{client_ip, csrf, rate_limit, CurrentUser},
    AppError, AppResult,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/auth/register", post(register))
        .route("/auth/login", post(login))
        .route("/auth/2fa", post(two_factor_login))
        .route("/auth/logout", post(logout))
        .route("/auth/refresh", post(refresh))
        .route("/auth/password/reset/request", post(password_reset_request))
        .route("/auth/password/reset/confirm", post(password_reset_confirm))
        // Force-reset: spend the challenge from a must-change-password login.
        .route("/auth/password/change", post(password_change))
        // OIDC SSO (F10).
        .route("/auth/oidc/status", get(oidc_status))
        .route("/auth/oidc/start", get(oidc_start))
        .route("/auth/oidc/callback", get(oidc_callback))
}

// ─── DTOs ────────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, Validate)]
pub struct RegisterReq {
    #[validate(email)]
    pub email: String,
    #[validate(length(min = 3, max = 32))]
    pub handle: String,
    #[validate(length(min = 1, max = 80))]
    pub display_name: String,
    #[validate(length(min = 10, max = 200))]
    pub password: String,
    /// Required after the first user, unless SPRINTLY_OPEN_SIGNUP=true.
    pub invite_token: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
pub struct LoginReq {
    #[validate(email)]
    pub email: String,
    #[validate(length(min = 1))]
    pub password: String,
}

#[derive(Debug, Serialize)]
pub struct AuthResponse {
    pub access_token: String,
    pub user: UserDto,
}

#[derive(Debug, Serialize)]
pub struct UserDto {
    pub id: Uuid,
    pub email: String,
    pub handle: String,
    pub display_name: String,
    pub role: String,
}

#[derive(Debug, Deserialize)]
pub struct PasswordResetRequestReq {
    pub email: String,
}

#[derive(Debug, Deserialize, Validate)]
pub struct PasswordResetConfirmReq {
    pub token: String,
    #[validate(length(min = 10, max = 200))]
    pub new_password: String,
}

// ─── handlers ───────────────────────────────────────────────────────────────

async fn register(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RegisterReq>,
) -> AppResult<impl IntoResponse> {
    req.validate()
        .map_err(|e| AppError::Validation(e.to_string()))?;

    // Decide whether registration is allowed for THIS request.
    //   1. If there are no users yet, anyone can register and becomes admin.
    //   2. Else, if SPRINTLY_OPEN_SIGNUP=true, anyone can register as member.
    //   3. Else, an invite token is required.
    let presented_token = req
        .invite_token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());

    // Cheap early refusal, before the (deliberately expensive) password hash:
    // this endpoint isn't rate-limited, so a closed instance shouldn't burn an
    // Argon2 hash per rejected attempt. Advisory only — the authoritative
    // decision is re-made under the lock below.
    if presented_token.is_none() && !state.cfg.open_signup {
        let any_user: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE deleted_at IS NULL)")
                .fetch_one(&state.db)
                .await?;
        if any_user {
            return Err(AppError::Forbidden);
        }
    }

    let hash = password::hash(&state.cfg.auth, &req.password)?;
    let user_id = Uuid::now_v7();

    // Everything from here is one transaction, serialized across concurrent
    // registrations by an advisory lock. Before, two racing requests could
    // both see "no users yet" and both become admin, or both pass the
    // invite check and spend one single-use invite twice (its role
    // included). A failure anywhere — e.g. a taken handle — rolls the
    // invite consumption back with the user row.
    let mut tx = state.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(REGISTRATION_LOCK)
        .execute(&mut *tx)
        .await?;

    let user_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE deleted_at IS NULL")
        .fetch_one(&mut *tx)
        .await?;
    let (assigned_role, consumed_invite_id): (String, Option<Uuid>) = if user_count == 0 {
        ("admin".into(), None)
    } else if let Some(token) = presented_token {
        // An explicit invite wins even when open signup is on: it carries the
        // role an admin chose, and a single-use token someone pasted must be
        // consumed (or rejected if stale) — never silently ignored.
        let (role, invite_id) = consume_invite(&mut tx, token).await?;
        (role, Some(invite_id))
    } else if state.cfg.open_signup {
        ("member".into(), None)
    } else {
        return Err(AppError::Forbidden);
    };

    // Insert user. Friendly conflict errors for duplicate email/handle.
    let insert = sqlx::query(
        r#"
        INSERT INTO users (id, email, handle, display_name, password_hash, role)
        VALUES ($1, $2, $3, $4, $5, $6)
        "#,
    )
    .bind(user_id)
    .bind(&req.email)
    .bind(&req.handle)
    .bind(&req.display_name)
    .bind(&hash)
    .bind(&assigned_role)
    .execute(&mut *tx)
    .await;

    if let Err(sqlx::Error::Database(db_err)) = &insert {
        if db_err.is_unique_violation() {
            return Err(AppError::Conflict(
                "that email or handle is already taken".into(),
            ));
        }
    }
    insert?;

    // Spend the invite in the same transaction. Under the lock nothing else
    // can have consumed it since `consume_invite` checked, but the row count
    // is still verified rather than assumed.
    if let Some(invite_id) = consumed_invite_id {
        let stamped = sqlx::query(
            r#"
            UPDATE invite_tokens
               SET consumed_by = $1, consumed_at = now()
             WHERE id = $2 AND consumed_at IS NULL
            "#,
        )
        .bind(user_id)
        .bind(invite_id)
        .execute(&mut *tx)
        .await?;
        if stamped.rows_affected() != 1 {
            return Err(AppError::Forbidden);
        }
    }
    tx.commit().await?;

    // Auto-login: mint a session immediately so the UX is "register → in".
    issue_session_response(&state, user_id, &assigned_role, &headers).await
}

async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    info: ConnectInfo<SocketAddr>,
    Json(req): Json<LoginReq>,
) -> AppResult<Response> {
    req.validate()
        .map_err(|e| AppError::Validation(e.to_string()))?;

    // When the org runs SSO-only, the password door is bolted shut (F10).
    if state.cfg.local_login_disabled {
        return Err(AppError::Forbidden);
    }

    // Throttle credential guessing — by source IP and by target email.
    let ip = client_ip(&headers, info);
    rate_limit::hit(
        &state,
        &format!("sprintly:rl:login:ip:{ip}"),
        rate_limit::login_ip_per_min(),
        60,
    )
    .await?;
    rate_limit::hit(
        &state,
        &format!("sprintly:rl:login:email:{}", req.email.to_lowercase()),
        rate_limit::login_email_per_min(),
        60,
    )
    .await?;

    let row = sqlx::query!(
        r#"
        SELECT id                   AS "id!: Uuid",
               password_hash        AS "password_hash!: String",
               role                 AS "role!: String",
               status               AS "status!: String",
               must_change_password AS "must_change_password!: bool",
               totp_enrolled_at     AS "totp_enrolled_at?: chrono::DateTime<chrono::Utc>"
        FROM   users
        WHERE  email = $1 AND deleted_at IS NULL AND kind = 'human'
        "#,
        req.email
    )
    .fetch_optional(&state.db)
    .await?;

    // Always run a verify, even on a miss, against a hash with the same
    // configured cost as a real account's — so "no such email" and "wrong
    // password" take the same time and timing can't enumerate accounts.
    let (matched, user) = match row {
        Some(u) => {
            let ok = password::verify(&u.password_hash, &req.password)?;
            (ok, Some(u))
        }
        None => {
            let _ = password::verify(password::dummy_hash(&state.cfg.auth), &req.password);
            (false, None)
        }
    };

    if !matched {
        return Err(AppError::Unauthorized);
    }
    let user = user.expect("matched implies Some");

    if user.status != "active" {
        return Err(AppError::Forbidden);
    }

    // Force-reset step-up: a provisioned account (e.g. from a Jira import) must
    // set its own password before it gets a session. Hand back a short-lived
    // challenge the client spends at POST /auth/password/change.
    if user.must_change_password {
        let challenge = tokens::mint_pwchange_challenge(&state.cfg.auth, user.id, &user.role)?;
        return Ok(Json(json!({
            "must_change_password_required": true,
            "challenge": challenge,
        }))
        .into_response());
    }

    // 2FA step-up: if the account has a confirmed second factor, the password
    // alone doesn't get a session. Hand back a short-lived signed challenge the
    // client spends at POST /auth/2fa with a TOTP or recovery code.
    if user.totp_enrolled_at.is_some() {
        let challenge = tokens::mint_2fa_challenge(&state.cfg.auth, user.id, &user.role)?;
        return Ok(Json(json!({
            "two_factor_required": true,
            "challenge": challenge,
        }))
        .into_response());
    }

    Ok(
        issue_session_response(&state, user.id, &user.role, &headers)
            .await?
            .into_response(),
    )
}

#[derive(Debug, Deserialize, Validate)]
pub struct TwoFactorLoginReq {
    /// The challenge token returned by /auth/login.
    #[validate(length(min = 1))]
    pub challenge: String,
    /// A TOTP code or a recovery code.
    #[validate(length(min = 1))]
    pub code: String,
}

/// Complete a login that required a second factor. Verifies the challenge
/// token, then a TOTP code (with ±1 step skew) or a single-use recovery code,
/// rate-limited per user. On success, issues a normal session.
async fn two_factor_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    info: ConnectInfo<SocketAddr>,
    Json(req): Json<TwoFactorLoginReq>,
) -> AppResult<Response> {
    req.validate()
        .map_err(|e| AppError::Validation(e.to_string()))?;

    let claims = tokens::verify_2fa_challenge(&state.cfg.auth, &req.challenge)?;

    // Throttle code guessing by user (from the verified challenge) and IP.
    let ip = client_ip(&headers, info);
    rate_limit::hit(
        &state,
        &format!("sprintly:rl:2fa:{}", claims.sub),
        rate_limit::twofa_per_min(),
        60,
    )
    .await?;
    rate_limit::hit(
        &state,
        &format!("sprintly:rl:2fa:ip:{ip}"),
        rate_limit::login_ip_per_min(),
        60,
    )
    .await?;

    // The challenge proves the password step passed for an enabled account, but
    // re-check that 2FA is still on (it could have been disabled in the window).
    let secret = two_factor::secret_if_enabled(&state.db, claims.sub)
        .await?
        .ok_or(AppError::Unauthorized)?;

    // A TOTP code is good once: its time step must be newer than the last
    // accepted one, or it's a replay (RFC 6238 §5.2). Recovery codes are
    // single-use by construction.
    let now = Utc::now().timestamp() as u64;
    let ok = match totp::verify_step(&secret, &req.code, now, 1) {
        Some(step) => two_factor::accept_totp_step(&state.db, claims.sub, step).await?,
        None => two_factor::consume_recovery_code(&state.db, claims.sub, &req.code).await?,
    };
    if !ok {
        return Err(AppError::Unauthorized);
    }

    Ok(
        issue_session_response(&state, claims.sub, &claims.role, &headers)
            .await?
            .into_response(),
    )
}

async fn logout(State(state): State<AppState>, user: CurrentUser) -> AppResult<impl IntoResponse> {
    // API tokens have no session to revoke; they're managed in settings.
    let session_id = user.session_id.ok_or(AppError::BadRequest(
        "nothing to log out — API tokens are revoked from settings".into(),
    ))?;
    sessions::revoke(&state.db, session_id, "logout").await?;
    let headers = clear_auth_cookies(&state.cfg);
    Ok((StatusCode::NO_CONTENT, headers))
}

async fn refresh(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<impl IntoResponse> {
    // Refresh cookie ONLY — never accept a refresh token in the body. That
    // way it can't be CSRF-stolen out of a request log.
    let refresh_plain = read_cookie(&headers, "sprintly_refresh").ok_or(AppError::Unauthorized)?;

    let (session_id, user_id, role, refresh) =
        match sessions::rotate(&state.db, &state.cfg.auth, &refresh_plain).await? {
            sessions::RotateOutcome::Rotated {
                session_id,
                user_id,
                role,
                refresh,
            } => (session_id, user_id, role, refresh),
        };

    let access = tokens::mint_access(&state.cfg.auth, user_id, session_id, &role)?;
    let cookies = set_auth_cookies(&state.cfg, &access, &refresh.plaintext);

    let user = load_user_dto(&state.db, user_id).await?;
    Ok((
        StatusCode::OK,
        cookies,
        Json(AuthResponse {
            access_token: access,
            user,
        }),
    ))
}

async fn password_reset_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    info: ConnectInfo<SocketAddr>,
    Json(req): Json<PasswordResetRequestReq>,
) -> AppResult<impl IntoResponse> {
    // Throttle reset-spam by source IP and by target email. 429 reveals nothing
    // about account existence (same for any email).
    let ip = client_ip(&headers, info);
    rate_limit::hit(
        &state,
        &format!("sprintly:rl:reset:ip:{ip}"),
        rate_limit::reset_ip_per_hour(),
        3600,
    )
    .await?;
    rate_limit::hit(
        &state,
        &format!("sprintly:rl:reset:email:{}", req.email.to_lowercase()),
        rate_limit::reset_email_per_hour(),
        3600,
    )
    .await?;

    // We always respond 200 with a generic body — never reveal whether the
    // email exists. In v1 the actual token URL is rendered in the admin UI;
    // email delivery is out of scope.
    let user_id: Option<Uuid> = sqlx::query_scalar(
        r#"SELECT id FROM users WHERE email = $1 AND deleted_at IS NULL AND kind = 'human'"#,
    )
    .bind(&req.email)
    .fetch_optional(&state.db)
    .await?;

    let mut payload = serde_json::json!({
        "message": "If that account exists, a reset link has been generated."
    });

    if let Some(uid) = user_id {
        let (plain, hash) = random_token_pair();
        let expires_at = Utc::now() + Duration::minutes(30);
        sqlx::query(
            r#"
            INSERT INTO password_reset_tokens (id, user_id, token_hash, expires_at)
            VALUES ($1, $2, $3, $4)
            "#,
        )
        .bind(Uuid::now_v7())
        .bind(uid)
        .bind(hash.as_slice())
        .bind(expires_at)
        .execute(&state.db)
        .await?;

        // Email the reset link (best-effort; spawned so it never blocks the
        // response, and a down mail server can't 500 the request).
        crate::infra::email::spawn_send(
            state.mailer.clone(),
            crate::infra::email::password_reset(&state.cfg.public_url, &plain, &req.email),
        );

        // Also return the token in the response in dev — handy when no SMTP is
        // configured. In prod an admin can still surface it via the admin UI.
        if state.cfg.is_dev() {
            payload["dev_token"] = serde_json::Value::String(plain);
        }
    }
    Ok(Json(payload))
}

async fn password_reset_confirm(
    State(state): State<AppState>,
    Json(req): Json<PasswordResetConfirmReq>,
) -> AppResult<impl IntoResponse> {
    req.validate()
        .map_err(|e| AppError::Validation(e.to_string()))?;

    let presented = hash_token(&req.token);
    let row = sqlx::query!(
        r#"
        SELECT id        AS "id!: Uuid",
               user_id   AS "user_id!: Uuid",
               consumed_at,
               expires_at AS "expires_at!: chrono::DateTime<chrono::Utc>"
        FROM   password_reset_tokens
        WHERE  token_hash = $1
        "#,
        presented.as_slice()
    )
    .fetch_optional(&state.db)
    .await?;

    let Some(row) = row else {
        return Err(AppError::Unauthorized);
    };
    if row.consumed_at.is_some() || row.expires_at <= Utc::now() {
        return Err(AppError::Unauthorized);
    }

    let new_hash = password::hash(&state.cfg.auth, &req.new_password)?;
    let mut tx = state.db.begin().await?;
    sqlx::query("UPDATE users SET password_hash = $1 WHERE id = $2")
        .bind(&new_hash)
        .bind(row.user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE password_reset_tokens SET consumed_at = now() WHERE id = $1")
        .bind(row.id)
        .execute(&mut *tx)
        .await?;
    // Belt-and-suspenders: kill all the user's sessions so a stolen reset
    // link can't coexist with the attacker's prior session.
    sqlx::query("UPDATE sessions SET revoked_at = now(), revoked_reason = 'password_reset' WHERE user_id = $1 AND revoked_at IS NULL")
        .bind(row.user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE refresh_tokens SET revoked_at = now() WHERE user_id = $1 AND revoked_at IS NULL",
    )
    .bind(row.user_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize, Validate)]
pub struct PasswordChangeReq {
    /// The challenge token returned by /auth/login for a must-change account.
    #[validate(length(min = 1))]
    pub challenge: String,
    #[validate(length(min = 10, max = 200))]
    pub new_password: String,
}

/// Spend a force-reset challenge: set a fresh password, clear the flag, and hand
/// back a normal session. This is the only way a provisioned must-change account
/// gets in.
async fn password_change(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<PasswordChangeReq>,
) -> AppResult<Response> {
    req.validate()
        .map_err(|e| AppError::Validation(e.to_string()))?;

    let claims = tokens::verify_pwchange_challenge(&state.cfg.auth, &req.challenge)?;
    let hash = password::hash(&state.cfg.auth, &req.new_password)?;
    let updated = sqlx::query(
        r#"UPDATE users SET password_hash = $1, must_change_password = false
            WHERE id = $2 AND deleted_at IS NULL"#,
    )
    .bind(&hash)
    .bind(claims.sub)
    .execute(&state.db)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(AppError::Unauthorized);
    }

    Ok(
        issue_session_response(&state, claims.sub, &claims.role, &headers)
            .await?
            .into_response(),
    )
}

// ─── OIDC SSO (F10) ───────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
struct OidcStatusDto {
    enabled: bool,
    local_login_disabled: bool,
}

/// Public: lets the login page decide whether to show the SSO button and hide
/// the password form.
async fn oidc_status(State(state): State<AppState>) -> impl IntoResponse {
    Json(OidcStatusDto {
        enabled: state.cfg.oidc.is_some(),
        local_login_disabled: state.cfg.local_login_disabled,
    })
}

/// Begin the auth-code+PKCE dance: stash state/nonce/verifier in a signed
/// HttpOnly cookie and 302 to the IdP.
async fn oidc_start(State(state): State<AppState>) -> AppResult<Response> {
    let cfg = state
        .cfg
        .oidc
        .as_ref()
        .ok_or_else(|| AppError::BadRequest("single sign-on is not configured".into()))?;

    let disco = oidc::fetch_discovery(&cfg.issuer).await?;
    let flow = oidc::new_flow();
    let url = oidc::authorize_url(&disco, &cfg.client_id, &cfg.redirect_uri, &flow);
    let cookie_val = oidc::encode_flow(&state.cfg.auth.jwt_secret, &flow)?;

    let mut headers = HeaderMap::new();
    headers.append(
        header::SET_COOKIE,
        HeaderValue::from_str(&flow_cookie(&state.cfg, &cookie_val)).expect("ascii"),
    );
    headers.append(
        header::LOCATION,
        HeaderValue::from_str(&url)
            .map_err(|_| AppError::Internal(anyhow::anyhow!("bad authorize url")))?,
    );
    Ok((StatusCode::FOUND, headers).into_response())
}

#[derive(Debug, Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// Finish the dance. On any failure we bounce back to /login with a reason
/// rather than dumping a JSON error on a top-level navigation.
async fn oidc_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<CallbackQuery>,
) -> Response {
    match oidc_callback_inner(&state, &headers, q).await {
        Ok(resp) => resp,
        Err(reason) => redirect_to_login(&state.cfg, reason),
    }
}

async fn oidc_callback_inner(
    state: &AppState,
    headers: &HeaderMap,
    q: CallbackQuery,
) -> Result<Response, &'static str> {
    if q.error.is_some() {
        return Err("denied");
    }
    let cfg = state.cfg.oidc.as_ref().ok_or("failed")?;
    let code = q.code.ok_or("failed")?;
    let state_param = q.state.ok_or("failed")?;

    // Recover the browser-bound flow state and bind the returned `state` to it.
    let raw = read_cookie(headers, "sprintly_oidc_flow").ok_or("expired")?;
    let flow = oidc::decode_flow(&state.cfg.auth.jwt_secret, &raw).map_err(|_| "expired")?;
    if !ct_eq(&flow.state, &state_param) {
        return Err("failed");
    }

    let disco = oidc::fetch_discovery(&cfg.issuer)
        .await
        .map_err(|_| "failed")?;
    let id_token = oidc::exchange_code(
        &disco.token_endpoint,
        &cfg.client_id,
        &cfg.client_secret,
        &code,
        &cfg.redirect_uri,
        &flow.verifier,
    )
    .await
    .map_err(|_| "failed")?;
    let jwks = oidc::fetch_jwks(&disco.jwks_uri)
        .await
        .map_err(|_| "failed")?;
    let claims =
        oidc::validate_id_token(&jwks, &id_token, &cfg.issuer, &cfg.client_id, &flow.nonce)
            .map_err(|_| "failed")?;

    // Domain allowlist gates both linking and creation.
    if let Some(email) = claims.email.as_deref() {
        if !oidc::email_allowed(email, &cfg.allowed_domains) {
            return Err("denied");
        }
    }

    let (user_id, role) = oidc::upsert_user(&state.db, &state.cfg.auth, &cfg.issuer, &claims)
        .await
        .map_err(|_| "denied")?;

    let (mut cookies, _access) = session_cookies(state, user_id, &role, headers)
        .await
        .map_err(|_| "failed")?;
    cookies.append(
        header::SET_COOKIE,
        HeaderValue::from_str(&clear_flow_cookie(&state.cfg)).expect("ascii"),
    );
    let dest = format!("{}/", state.cfg.public_url.trim_end_matches('/'));
    cookies.append(
        header::LOCATION,
        HeaderValue::from_str(&dest).map_err(|_| "failed")?,
    );
    Ok((StatusCode::FOUND, cookies).into_response())
}

fn flow_cookie(cfg: &Config, token: &str) -> String {
    format!(
        "sprintly_oidc_flow={token}; Path=/api/v1/auth/oidc; HttpOnly; SameSite=Lax; Max-Age=600{}",
        cookie_secure(cfg)
    )
}

fn clear_flow_cookie(cfg: &Config) -> String {
    format!(
        "sprintly_oidc_flow=; Path=/api/v1/auth/oidc; HttpOnly; SameSite=Lax; Max-Age=0{}",
        cookie_secure(cfg)
    )
}

fn redirect_to_login(cfg: &Config, reason: &str) -> Response {
    let dest = format!(
        "{}/login?sso_error={reason}",
        cfg.public_url.trim_end_matches('/')
    );
    let mut headers = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&dest) {
        headers.append(header::LOCATION, v);
    }
    // Clear any half-finished flow cookie on the way out.
    if let Ok(v) = HeaderValue::from_str(&clear_flow_cookie(cfg)) {
        headers.append(header::SET_COOKIE, v);
    }
    (StatusCode::FOUND, headers).into_response()
}

/// Constant-time string compare (lengths may differ → not equal).
fn ct_eq(a: &str, b: &str) -> bool {
    use subtle::ConstantTimeEq;
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

// ─── helpers ────────────────────────────────────────────────────────────────

/// Create a session and return the auth cookies plus the minted access token.
/// Shared by password login, 2FA login, and the OIDC callback.
async fn session_cookies(
    state: &AppState,
    user_id: Uuid,
    role: &str,
    headers: &HeaderMap,
) -> AppResult<(HeaderMap, String)> {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let issued = sessions::create(&state.db, &state.cfg.auth, user_id, ua.as_deref(), None).await?;
    let access = tokens::mint_access(&state.cfg.auth, user_id, issued.session_id, role)?;
    // Stamp last_seen so the user list shows "active now".
    sqlx::query("UPDATE users SET last_seen_at = now() WHERE id = $1")
        .bind(user_id)
        .execute(&state.db)
        .await?;

    Ok((
        set_auth_cookies(&state.cfg, &access, &issued.refresh.plaintext),
        access,
    ))
}

async fn issue_session_response(
    state: &AppState,
    user_id: Uuid,
    role: &str,
    headers: &HeaderMap,
) -> AppResult<(StatusCode, HeaderMap, Json<AuthResponse>)> {
    let (cookies, access) = session_cookies(state, user_id, role, headers).await?;
    let user = load_user_dto(&state.db, user_id).await?;

    Ok((
        StatusCode::OK,
        cookies,
        Json(AuthResponse {
            access_token: access,
            user,
        }),
    ))
}

async fn load_user_dto(db: &PgPool, user_id: Uuid) -> AppResult<UserDto> {
    let u = sqlx::query!(
        r#"
        SELECT id           AS "id!: Uuid",
               email        AS "email!: String",
               handle       AS "handle!: String",
               display_name AS "display_name!: String",
               role         AS "role!: String"
        FROM   users WHERE id = $1
        "#,
        user_id
    )
    .fetch_one(db)
    .await?;
    Ok(UserDto {
        id: u.id,
        email: u.email,
        handle: u.handle,
        display_name: u.display_name,
        role: u.role,
    })
}

/// Advisory-lock key serializing registrations (see `register`). Arbitrary
/// but fixed; only this code path takes it.
const REGISTRATION_LOCK: i64 = 0x5350_5249_4e54_0001; // "SPRINT" + 1

async fn consume_invite(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    token_plain: &str,
) -> AppResult<(String, Uuid)> {
    let presented = hash_token(token_plain);
    let row = sqlx::query!(
        r#"
        SELECT id              AS "id!: Uuid",
               suggested_role  AS "suggested_role!: String",
               expires_at      AS "expires_at!: chrono::DateTime<chrono::Utc>",
               consumed_at
        FROM   invite_tokens
        WHERE  token_hash = $1
        "#,
        presented.as_slice()
    )
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(AppError::Forbidden)?;

    if row.consumed_at.is_some() || row.expires_at <= Utc::now() {
        return Err(AppError::Forbidden);
    }
    Ok((row.suggested_role, row.id))
}

fn random_token_pair() -> (String, [u8; 32]) {
    let mut raw = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut raw);
    let mut h = Sha256::new();
    h.update(raw);
    (
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw),
        h.finalize().into(),
    )
}

fn hash_token(plain: &str) -> [u8; 32] {
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(plain)
        .unwrap_or_default();
    let mut h = Sha256::new();
    h.update(raw);
    h.finalize().into()
}

fn cookie_secure(cfg: &Config) -> &'static str {
    if cfg.public_url.starts_with("https://") {
        "; Secure"
    } else {
        ""
    }
}

fn set_auth_cookies(cfg: &Config, access: &str, refresh: &str) -> HeaderMap {
    let secure = cookie_secure(cfg);
    let access_cookie = format!(
        "sprintly_access={access}; Path=/; HttpOnly; SameSite=Lax; Max-Age={ttl}{secure}",
        ttl = cfg.auth.access_ttl_secs
    );
    // Refresh cookie scoped to /api/v1/auth so it's never sent on regular
    // API calls or page loads.
    let refresh_cookie = format!(
        "sprintly_refresh={refresh}; Path=/api/v1/auth; HttpOnly; SameSite=Lax; Max-Age={ttl}{secure}",
        ttl = cfg.auth.refresh_ttl_secs
    );
    // CSRF cookie is intentionally NOT HttpOnly — the browser JS needs to
    // read it and echo it as a header (double-submit pattern). Its lifetime
    // follows the REFRESH ttl, not the access ttl: if it died with the access
    // token, a write issued after 15 idle minutes would 403 (csrf) even
    // though the session is perfectly refreshable.
    let csrf_nonce = csrf::fresh_nonce();
    let csrf_cookie = format!(
        "sprintly_csrf={csrf_nonce}; Path=/; SameSite=Lax; Max-Age={ttl}{secure}",
        ttl = cfg.auth.refresh_ttl_secs
    );

    let mut h = HeaderMap::new();
    h.append(
        header::SET_COOKIE,
        HeaderValue::from_str(&access_cookie).expect("ascii"),
    );
    h.append(
        header::SET_COOKIE,
        HeaderValue::from_str(&refresh_cookie).expect("ascii"),
    );
    h.append(
        header::SET_COOKIE,
        HeaderValue::from_str(&csrf_cookie).expect("ascii"),
    );
    h
}

fn clear_auth_cookies(cfg: &Config) -> HeaderMap {
    let secure = cookie_secure(cfg);
    let mut h = HeaderMap::new();
    for c in [
        format!("sprintly_access=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{secure}"),
        format!("sprintly_refresh=; Path=/api/v1/auth; HttpOnly; SameSite=Lax; Max-Age=0{secure}"),
        format!("sprintly_csrf=; Path=/; SameSite=Lax; Max-Age=0{secure}"),
    ] {
        h.append(
            header::SET_COOKIE,
            HeaderValue::from_str(&c).expect("ascii"),
        );
    }
    h
}

fn read_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for kv in raw.split(';') {
        let kv = kv.trim();
        if let Some(rest) = kv.strip_prefix(&format!("{name}=")) {
            if !rest.is_empty() {
                return Some(rest.to_string());
            }
        }
    }
    None
}
