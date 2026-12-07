# Sprintly Roadmap

Self-hosted, developer-themed project management for small software teams.
This file is the **single source of truth** for planned work. Each item is a
checkbox with a complete, self-contained spec — enough to implement it well
from this document alone.

## How we work

- **One item → one branch → one PR.** Branch names: `feat/<id>-slug` or
  `chore/<id>-slug` (e.g. `feat/f1-git-integration`, `chore/h1-rate-limit`).
- The PR that implements an item **ticks that item's checkbox** in this file
  and fills in its **PR:** link.
- `main` is protected: PRs require the `api · fmt · clippy · test` and
  `web · lint · build` checks to pass and the branch to be up to date.
- Work top-to-bottom within a milestone; respect the **Depends on** field.

## Global Definition of Done (applies to every item)

An item is `[x]` only when **all** of these hold:

1. Acceptance criteria met.
2. Tests written per the item's **Test plan** and green locally + in CI.
3. `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
   and `cargo test --workspace` pass (backend); `pnpm lint`/`typecheck`/`build`
   pass (web).
4. If queries changed: `apps/api/.sqlx` regenerated and committed.
5. If schema changed: reversible migration (`*.up.sql` + `*.down.sql`) added.
6. User-facing behaviour documented (in-app `/docs` and/or `README.md`).
7. Personality respected (see `docs/PERSONALITY.md`): dry voice, no manager
   surveillance of personal signals, color never the only cue.
8. This file updated: box checked, **PR:** link filled.

## Testing conventions

- **Rust unit tests:** in-module `#[cfg(test)]`, pure logic (no DB).
- **Rust integration tests:** `apps/api/tests/*.rs` using
  `#[sqlx::test(migrations = "./migrations")]` (isolated per-test database).
  Reuse the existing `make_user` / `make_project` helpers; derive unique
  emails/handles from `id.simple()`.
- **Web e2e:** Playwright specs in `apps/e2e/tests/*.spec.ts`, driven through
  Caddy at `:8080`. Each new top-level surface gets at least one smoke spec.
- **Acceptance tests** below are written so they map 1:1 to an integration or
  e2e test case.

## Status legend

`[ ]` not started · `[~]` in progress (PR open) · `[x]` done (merged).

---

# M11 — Harden

> Stabilize security, reproducibility, and CI before building new surface area.

### `[x]` H1 — Auth rate limiting
**PR:** #4 · **Depends on:** none · **Size:** S

**Goal:** Throttle credential-guessing on `POST /auth/login` and reset abuse on
`POST /auth/password/reset/request`.

**Why:** Vault reveal is already rate-limited (`routes/vault.rs`,
`REVEAL_LIMIT_PER_HOUR`), but auth endpoints have none — `middleware/mod.rs`
explicitly defers it. Brute force and reset-spam are open today.

**Design:** Reuse the vault reveal token-bucket pattern (Redis). Add a small
`middleware::rate_limit` helper: `check(redis, key, limit, window) -> Result<()>`
returning `AppError::TooManyRequests` (HTTP 429) when exceeded.
- Login key: `rl:login:{ip}` and `rl:login:{email_lower}` — both checked; e.g.
  10/min/IP and 5/min/email. On success, optionally reset the email counter.
- Reset-request key: `rl:reset:{ip}` and `rl:reset:{email_lower}`, e.g. 5/hour.
- Use the X-Forwarded-For-aware client IP resolver (`middleware::client_ip`).

**Surface changes:** add `AppError::TooManyRequests` → 429 with
`{ "error": { "code": "rate_limited", "message": "Slow down. Try again in a bit." } }`
and a `Retry-After` header.

**Acceptance criteria:**
1. ≤ N login attempts/min from one IP succeed-or-fail normally; the (N+1)th
   returns 429 with `Retry-After`.
2. Per-email throttle triggers independent of IP.
3. Reset-request endpoint throttles per IP and per email; response body stays
   the neutral "if that account exists…" message (no enumeration).
4. Limits are configurable via env with sane defaults; documented.
5. 429 copy matches the personality guide.

**Test plan:**
- Unit: token-bucket helper (allows up to limit, denies after, refills after window — use injected clock/window).
- Integration (`tests/auth_sessions.rs`): loop login attempts past the limit, assert 429 + `Retry-After`; assert a different IP/email is unaffected.
- e2e: optional — login form shows the rate-limit message.

---

### `[x]` H2 — Fail-loud config + secret hygiene
**PR:** #5 · **Depends on:** none · **Size:** S

**Goal:** Make `Config::from_env()` failures visible and inputs forgiving.

**Why:** Config is parsed before the tracing subscriber initialises, so a bad
env var exits 1 with **no log** (a stray `%` in a base64 secret cost real debug
time). Base64 decode is also strict about surrounding whitespace.

**Design:**
- In `main.rs`, if `Config::from_env()` returns `Err`, `eprintln!` a clear
  message to stderr **before** any logging init, then exit non-zero.
- In `config.rs`, trim ASCII whitespace/control chars from base64 inputs before
  decoding; on failure, name the offending var and the expected shape.
- Add a `sprintly-api check-config` subcommand that validates env and prints a
  redacted summary (lengths, not values), exit 0/1.

**Acceptance criteria:**
1. Booting with a malformed `SPRINTLY_JWT_SECRET` prints a specific stderr line
   naming the var; exit code ≠ 0.
2. A secret with trailing whitespace/newline still boots.
3. `sprintly-api check-config` exits 0 on a valid env and prints redacted info;
   exits 1 and explains on an invalid one.

**Test plan:**
- Unit (`config.rs`): `from_env`-style helper over a map fixture — valid,
  whitespace-padded (ok), malformed (named error), too-short key (named error).
- Manual/integration: run the binary with a bad env in CI-like shell; assert
  stderr contains the var name.

---

### `[x]` H3 — Commit `pnpm-lock.yaml`
**PR:** #6 · **Depends on:** none · **Size:** S

**Goal:** Reproducible web builds and cacheable CI installs.

**Why:** No lockfile exists; web builds float, and CI couldn't use `cache: pnpm`.

**Design:** Generate `pnpm-lock.yaml` at the workspace root, commit it, flip
Docker/web install to `--frozen-lockfile=true`, restore `cache: pnpm` (with
`cache-dependency-path: pnpm-lock.yaml`) in `ci.yml`, and un-ignore the lockfile
in `.gitignore` if needed.

**Acceptance criteria:**
1. `pnpm-lock.yaml` committed; `pnpm install --frozen-lockfile` succeeds.
2. Web Docker build and CI use the frozen lockfile; CI restores the pnpm cache.
3. Clean `pnpm build` still passes.

**Test plan:** CI is the test — both jobs green with cache restored.

---

### `[x]` H4 — `just test` / `just lint` work against the running stack
**PR:** #7 · **Depends on:** none · **Size:** S

**Goal:** The documented test/lint recipes actually run.

**Why:** They `docker compose exec api cargo …`, but the prod `runtime` image
has no Rust toolchain — only the `dev` target does, and `just up` excludes the
override. So `just test` fails against a `just up` stack.

**Design:** Add a `test` compose profile (or a dedicated one-shot service built
from the `dev` target with the source mounted and a Postgres test DB) and point
`just test`/`just lint`/`just sqlx-prepare` at it. Document the flow.

**Acceptance criteria:**
1. From a fresh `just up`, `just test` runs the full backend suite to green.
2. `just lint` runs fmt + clippy + web lint without manual setup.
3. README "Quickstart" updated.

**Test plan:** Manual: documented commands run clean on a fresh checkout.

---

### `[x]` H5 — CI hardening
**PR:** #8 · **Depends on:** H3 · **Size:** M

**Goal:** Catch regressions the current CI can't.

**Design / scope:**
- `cargo sqlx prepare --check` step — fail if `.sqlx` is stale vs queries.
- `cargo audit` (RUSTSEC) and `pnpm audit` (non-blocking → warn first, then
  enforce) for dependency CVEs.
- Dependabot config for cargo + npm + GitHub Actions.
- Wire the Playwright e2e job: boot the stack (compose) and run `apps/e2e`.
- Bump pinned actions off Node-20 deprecation.

**Acceptance criteria:**
1. A deliberately stale `.sqlx` fails CI.
2. Audit jobs run and surface advisories.
3. Dependabot opens dependency PRs.
4. e2e job runs the smoke spec against a live stack and passes.

**Test plan:** CI is the test; verify each new job on the PR.

---

### `[x]` H6 — Correct the Rust MSRV
**PR:** #12 · **Depends on:** none · **Size:** S

**Goal:** Declared `rust-version` matches reality.

**Why:** `Cargo.toml` says `1.85`, but locked deps require `1.88` (Docker/CI use
1.88). The comment is misleading.

**Design:** Set `rust-version = "1.88"` and update the explanatory comment.

**Acceptance criteria:** Build/clippy/test still green on 1.88; comment accurate.

**Test plan:** CI green.

---

### `[x]` H7 — Slim the `migrate` subcommand
**PR:** #23 · **Depends on:** none · **Size:** S

**Goal:** `migrate` should need only `DATABASE_URL`.

**Why:** `cmd_migrate` builds the full `Config`, so the compose `migrate` service
needs the entire app env (worked around by duplicating env). A migration step
shouldn't need the JWT/vault secrets.

**Design:** Make `cmd_migrate` read `DATABASE_URL` directly (and `RUST_LOG`)
instead of `Config::from_env()`; trim the compose `migrate` env back to the DB
URL.

**Acceptance criteria:**
1. `migrate` runs with only `DATABASE_URL` + `RUST_LOG` set.
2. `just up` migrate one-shot still completes successfully.

**Test plan:** Integration/manual: run the migrate container with a minimal env;
assert exit 0 and schema applied.

---

# M12 — Comms backbone

> Reach users. Everything later (mentions, PR events, digests) rides this.

### `[x]` F4 — Transactional email
**PR:** #24 · **Depends on:** none · **Size:** M

**Goal:** Send real email for password reset, invites, and (later) notifications.

**Design:**
- `infra::email` trait with an SMTP implementation (`lettre`) and a `log`
  implementation for dev (prints to stdout — preserves today's behaviour).
- Configurable via env (`SPRINTLY_SMTP_URL`, `SPRINTLY_MAIL_FROM`); when unset,
  fall back to the `log` sender.
- Templated plain-text + minimal HTML; templates live in `apps/api/templates`.
- Wire into: reset-request, invite creation. Sends are best-effort + logged;
  failures don't 500 the request.

**Acceptance criteria:**
1. With SMTP configured, a reset request delivers an email containing a working
   token link; without SMTP, the dev sender logs it (no 500 either way).
2. Invite emails send to the invitee.
3. Email never blocks the HTTP response path > a small timeout.

**Test plan:**
- Unit: template rendering (token interpolation, escaping).
- Integration: a mock/`log` sender records the payload; reset-request enqueues
  one mail to the right address with a valid token.

---

### `[x]` F5 — In-app notifications + `@mentions` + watcher fan-out
**PR:** #25 · **Depends on:** F4 · **Size:** L

**Goal:** Users get notified of mentions, assignments, and watched-task changes.

**Design:**
- `notifications` table (id, user_id, kind, payload jsonb, read_at, created_at).
- Producers: comment `@handle` parse, task assignment, watched-task activity,
  retro promote. Fan-out via the existing background worker / WS channel.
- `GET /me/notifications`, `POST /me/notifications/:id/read`,
  `POST /me/notifications/read-all`, unread count on WS.
- Frontend: header bell + dropdown center; mark-read; deep links.
- Optional email digest hook (uses F4); respect per-user prefs in settings.

**Acceptance criteria:**
1. `@handle` in a comment creates a notification for that user (not the author).
2. Assigning a task notifies the assignee; watchers get activity notifications.
3. Unread count updates live over WS; marking read clears it.
4. A user never notifies themselves for their own action.

**Test plan:**
- Unit: mention parser (handles, dedupe, unknown handles ignored, code spans skipped).
- Integration: comment with mention → row created for mentioned user only;
  assignment → assignee notified; read endpoints flip `read_at`.
- e2e: bell shows unread badge after a mention; clicking marks read.

---

### `[x]` F2 — Outbound webhook delivery + chat notifications
**PR:** #26 (generic signed+retried delivery) + #50 (ADR 0002 + Slack/Discord adapters, deliveries/test endpoints) + #51 (per-project webhook admin UI) · **Depends on:** F5 · **Size:** M

**Goal:** Actually deliver the webhooks that are currently only stored, plus
first-class Slack/Discord targets.

**Design:**
- Delivery worker: on domain events (task moved/created, sprint completed, etc.)
  enqueue `webhook_deliveries`; POST JSON with an HMAC-SHA256 signature header
  using the stored hashed secret; exponential backoff + max attempts; record
  status/response.
- Slack/Discord adapters format the event into their message JSON.
- `GET /projects/:key/webhooks/:id/deliveries` for debugging; "send test" action.

**Acceptance criteria:**
1. A subscribed event triggers a signed POST to the endpoint; signature verifies
   against the secret.
2. Failed deliveries retry with backoff and are visible with status.
3. Slack/Discord URLs receive a correctly-formatted message.
4. "Send test event" works from the admin UI.

**Test plan:**
- Unit: signature computation; event→payload mapping; Slack/Discord formatting.
- Integration: event enqueues delivery; a stub receiver asserts headers + body;
  forced failure schedules a retry.

---

# M13 — Dev integration ⭐

> The flagship differentiator: tie the board to the codebase.

### `[x]` F1 — Git provider integration (GitHub / GitLab / Gitea)
**PRs:** #27 (inbound webhook commit/PR → task linking), #28 (auto-transition on merge + linked-git panel), #46 (ADR 0001 + per-project connections + outbound commit status), #47 (connect/configure UI + per-connection webhooks), #48 (GitLab + Gitea inbound, branch linking, PR_WIZARD from merged PRs) · **Depends on:** F2, F5, F12 · **Size:** L

**Goal:** Link branches/PRs/commits to tasks, auto-transition on merge, surface
PR state on cards. Make `PR_WIZARD` mean something real.

**Design:**
- Per-project provider connection (`git_integrations`: provider, repo, secrets,
  webhook secret). Inbound webhook endpoint per provider verifying signatures.
- Parse smart references in branch names / commit messages / PR titles
  (`DEMO-1`); link to tasks (`task_git_links`).
- Events: PR opened/merged/closed → comment on task + optional column transition
  (configurable mapping, e.g. merged → Done); commit pushed → activity entry.
- Card badge shows PR status (open/merged/checks). Achievement `PR_WIZARD`
  recomputed from real merged PRs.
- Outbound (optional later): create branch / open PR from a task.

**Acceptance criteria:**
1. Connecting a repo and pushing a branch named `DEMO-1-foo` links it to DEMO-1.
2. Merging a linked PR moves the task per the configured mapping and comments.
3. Inbound webhook signatures are verified; bad signatures rejected.
4. `PR_WIZARD` reflects merged-PR count, not done-task count.

**Test plan:**
- Unit: reference parser (branch/commit/PR variants, multiple keys, false positives).
- Integration: simulated provider webhook payloads (GitHub + GitLab fixtures) →
  link created, transition applied, signature enforced.
- e2e: card shows a PR badge after a simulated merge.

> **Design spike first:** write a short ADR choosing the abstraction boundary
> between providers before coding (kept in `docs/adr/`).

---

### `[x]` F3 — CI/CD status on tasks & PRs
**PR:** #49 · **Depends on:** F1 · **Size:** M

**Goal:** Show build/check status from the provider on linked PRs/cards.

**Design:** Consume check/status webhook events from F1's provider connection;
store latest status per linked PR; render a pass/fail/pending chip (with icon +
label, never color-only).

**Acceptance criteria:**
1. A check event updates the linked PR's status chip.
2. Pending/passed/failed render with distinct icon + label.

**Test plan:** Integration: check-status webhook fixture updates stored status;
unit: status→chip mapping.

---

# M14 — Planning & views

> Scale beyond a single board.

### `[x]` F7 — Labels / tags + custom fields
**PR:** #40 (labels registry + colors) + #44 (custom fields) · **Depends on:** none · **Size:** M

**Goal:** Flexible categorisation and per-project custom fields on tasks.

**Design:** `labels` (per project, name+color) + `task_labels`; `custom_fields`
(project-scoped: text/number/select/date) + `task_field_values`. Filter chips +
search integration. CRUD endpoints + board filter support.

**Acceptance criteria:**
1. Create/assign labels; filter board + search by label.
2. Define a custom field; set it on a task; it persists and is filterable.
3. Color always paired with the label text.

**Test plan:** Integration: label CRUD + filter query; custom field set/read +
type validation. Unit: filter DSL parsing for labels/fields.

---

### `[x]` F8 — Saved filters / board views / swimlanes
**PR:** #53 · **Depends on:** F7 · **Size:** M

**Goal:** Named, shareable board views with grouping (swimlanes) and filters.

**Design:** `board_views` (owner/shared, filter json, group-by). Board renders
swimlanes by assignee/label/priority; quick-switch in the board header.

**Acceptance criteria:**
1. Save a filtered view; reopen restores filters + grouping.
2. Shared views are visible to project members.
3. Swimlane grouping by assignee/label/priority works.

**Test plan:** Integration: view CRUD + access scoping. e2e: switch views on the
board.

---

### `[x]` F6 — Roadmap / timeline
**PR:** #54 · **Depends on:** F7 · **Size:** L

**Goal:** Epics + milestones with a timeline (Gantt-lite) view.

**Design:** `epics` (project-scoped, name, dates, color); tasks reference an
epic; `milestones` (date + target). Timeline view renders epics/milestones over
a date axis; drag to reschedule (optional v2).

**Acceptance criteria:**
1. Create epics + milestones; assign tasks to an epic.
2. Timeline renders epics as bars and milestones as markers by date.
3. Epic progress = done/total of its tasks.

**Test plan:** Integration: epic/milestone CRUD + task→epic association +
progress rollup. e2e: timeline renders an epic bar.

---

### `[x]` F9 — Recurring tasks & templates + backlog/bulk ops
**PR:** #55 · **Depends on:** none · **Size:** M

**Goal:** Reduce repetitive setup; manage the backlog efficiently.

**Design:** `task_templates` (project-scoped task skeletons); recurrence rule on
a template (`recurrence`: none/daily/weekly/monthly) materialised by the worker.
Backlog view (unscheduled/no-sprint tasks) with multi-select bulk actions
(assign, label, move to sprint/column, delete).

**Acceptance criteria:**
1. Create a task from a template; fields prefill.
2. A weekly-recurring template materialises a task each week via the worker.
3. Bulk-select N backlog tasks and assign them to a sprint in one action.

**Test plan:** Integration: template→task instantiation; recurrence materialisation
(advance clock); bulk op applies to all selected. Unit: recurrence next-date calc.

---

# M15 — Identity

> Enterprise-ready self-hosting.

### `[x]` F12 — Personal API tokens
**PR:** #45 · **Depends on:** none · **Size:** M

**Goal:** Scriptable, scoped access to the REST API (also enables F1/F2 automation).

**Design:** `api_tokens` (user_id, name, hashed token, scopes, last_used_at,
expires_at). `Authorization: Bearer slt_…`. Auth middleware accepts either the
session cookie/JWT or a valid API token; tokens bypass CSRF (no cookie). Manage
in settings (create shows the secret once; revoke).

**Acceptance criteria:**
1. A created token authenticates API calls; scopes enforced.
2. Token shown once; stored only as a hash; revoke is immediate.
3. `last_used_at` updates; expired tokens reject.

**Test plan:** Integration: token auth path (valid/expired/revoked/scope-denied);
CSRF not required for token requests but still required for cookie requests.
Unit: token generation + hashing + scope check.

---

### `[x]` F10 — OIDC / SSO
**PR:** #57 · **Depends on:** none · **Size:** L

**Goal:** Log in via an external OIDC provider (Authentik, Keycloak, Google…).

**Design:** Standard OIDC auth-code + PKCE flow; configurable issuer/client.
Map claims → user (create/link on first login); optional domain allowlist;
session issued via the existing session machinery. Keep local login unless
disabled by config.

**Acceptance criteria:**
1. OIDC login creates/links a user and issues a normal session.
2. Domain allowlist enforced; state/nonce/PKCE validated.
3. Local login still works unless explicitly disabled.

**Test plan:** Integration with a mock OIDC issuer: happy path, tampered state
rejected, domain not allowed rejected. Unit: claim→user mapping.

---

### `[x]` F11 — Two-factor auth (TOTP, WebAuthn later)
**PR:** #56 · **Depends on:** none · **Size:** M

**Goal:** Optional TOTP second factor; recovery codes.

**Design:** `user_totp` (secret, enabled_at), `recovery_codes` (hashed). Enroll
flow (QR + verify), step-up at login when enabled, recovery-code fallback.
Admins can require 2FA org-wide (config).

**Acceptance criteria:**
1. Enroll → subsequent logins require a valid TOTP code.
2. Recovery code logs in and is single-use.
3. Wrong codes are rate-limited (reuses H1).

**Test plan:** Unit: TOTP verify (window tolerance), recovery-code hashing/consume.
Integration: login requires second factor when enabled; recovery path.

---

# M16 — Analytics, data & billing

### `[x]` F13 — Flow metrics
**PR:** #29 (lead time + throughput + WIP) + #52 (cycle time) · **Depends on:** none · **Size:** M

**Goal:** Cycle time, lead time, throughput, cumulative-flow diagram.

**Design:** Derive from task status-transition history (add a
`task_status_events` log if not already captured). New analytics endpoint +
charts (Recharts). Time windows + per-project scope.

**Acceptance criteria:**
1. Cycle/lead time computed from real transitions; throughput per week.
2. CFD renders status distribution over time.
3. Empty/low-data states use the personality copy.

**Test plan:** Unit: metric math over a synthetic transition series. Integration:
endpoint returns correct aggregates for seeded transitions.

---

### `[x]` F15 — Backup restore + scheduling + retention
**PR:** #58 · **Depends on:** none · **Size:** M

**Goal:** Close the backup loop: scheduled `pg_dump`, retention, and a restore path.

**Design:** Worker cron-like schedule for `create_backup`; retention policy
(keep N / N days, prune from MinIO + rows). Restore: documented, admin-triggered
`sprintly-api restore <key>` one-shot with strong confirmation guards (never
implicit/automatic).

**Acceptance criteria:**
1. Scheduled backups run on the configured interval; retention prunes old ones.
2. Restore from a chosen backup reproduces the data in a staging DB.
3. Restore requires explicit confirmation and is audit-logged.

**Test plan:** Integration: backup row lifecycle + retention prune logic. Manual:
documented restore drill on a throwaway DB.

---

### `[x]` F16 — Import / export
**PR:** #60 · **Depends on:** F7 · **Size:** M

**Goal:** Migrate in (Jira/Trello/CSV) and full data export out.

**Design:** Importers mapping external entities → projects/boards/tasks/labels;
dry-run + report. Export: per-project JSON bundle (tasks, comments, attachments
manifest) and CSV.

**Acceptance criteria:**
1. A Trello/CSV sample imports into a project with cards→tasks, lists→columns.
2. Import dry-run reports what would change without writing.
3. Project export round-trips key data.

**Test plan:** Unit: mapping of sample fixtures. Integration: import fixture →
expected rows; export contains expected entities.

**Native Jira import (follow-up · ADR 0004):** a first-class Jira source for the
"Export Excel CSV (all fields)" export, mapping assignee (email→name), priority,
type, sub-tasks, epics, sprints, story points (a number custom field),
comments, and worklogs (`Log Work` → `time_logs`, author-matched, deduped on
re-import). The Jira issue key is stored as `tasks.external_ref`, so a re-import
dedupes/updates instead of duplicating. CSV is shipped; the REST/JSON export is
the next slice (same `JiraPlan` model). Robust RFC-4180 reader (the `csv` crate)
handles multi-line cells; the `JIRA-TO-SPRINTLY.md` manual bridge is now
superseded. Tuned for a faithful **historical** migration: imported sprints land
`completed` (with real dates/state, the in-flight one left active), and an opt-in
provisions Sprintly users for unmatched assignees/reporters with a force-reset
temp password (`users.must_change_password`).

---

### `[x]` F14 — Invoicing / per-client billing
**PR:** #59 · **Depends on:** none · **Size:** M

**Goal:** Turn billable time + rates into client invoices.

**Design:** Build on payroll/time: `clients` + project→client; generate an
invoice (period, line items by project/task, totals) → PDF (reuse `infra::pdf`)
+ CSV; mark sent/paid.

**Acceptance criteria:**
1. Generate an invoice for a client/period from billable logs at configured rates.
2. Invoice PDF totals match the underlying time × rate.
3. Mark sent/paid lifecycle works; admin-only.

**Test plan:** Unit: invoice math (rounding, currency). Integration: seeded
billable logs → expected invoice totals + line items.

---

# M17 — Polish

### `[x]` F17 — Mobile / responsive + PWA
**PR:** #62 · **Depends on:** none · **Size:** M

**Goal:** Usable on phones; installable PWA with basic offline shell.

**Design:** Responsive board/task/detail layouts; touch-friendly DnD; PWA
manifest + service worker (app shell + read cache); offline indicator.

**Acceptance criteria:**
1. Board + task detail are usable at 375px width.
2. App is installable; the shell loads offline; clear offline state.

**Test plan:** e2e (mobile viewport): board renders + a task opens; Lighthouse
PWA check in CI (optional).

---

### `[x]` F18 — Public read-only status pages
**PR:** #61 · **Depends on:** none · **Size:** S

**Goal:** Shareable, unauthenticated read-only project status (opt-in per project).

**Design:** Per-project public token; a read-only page showing sprint progress +
selected board columns (no secrets, no vault, no private fields). Off by default.

**Acceptance criteria:**
1. Enabling produces a tokenised public URL showing sprint + board summary.
2. No authenticated/private data leaks; vault never exposed.
3. Disabling invalidates the URL.

**Test plan:** Integration: public endpoint returns only whitelisted fields;
disabled token 404s. e2e: public page renders without a session.

---

# M18 — Agents

> An autonomous agent (autoloop) reports its roadmap into the project it works
> on; people supervise from Sprintly. One way: the agent's own files stay the
> source of truth, Sprintly mirrors them. One agent per project.

### `[~]` F19 — Agent workstreams
**PR:** A [#228](https://github.com/masein/Sprintly/pull/228) · B [#229](https://github.com/masein/Sprintly/pull/229) · C [#230](https://github.com/masein/Sprintly/pull/230) · D [#231](https://github.com/masein/Sprintly/pull/231) · E [#232](https://github.com/masein/Sprintly/pull/232) · F [#233](https://github.com/masein/Sprintly/pull/233) · G [AreGone/autoloop#6](https://github.com/AreGone/autoloop/pull/6) · **Depends on:** F6, F12 · **Size:** L (seven parts, one PR each)

**Goal:** A second, read-only board in the project that mirrors the agent's
milestones (workstreams) and tasks, a status chip on the human board that says
whether the agent is live and what it is doing, and a three-section report
(completed · in progress · remaining) generated from that board.

**Design:**
- **A — agent board foundation.** `boards.kind` (`human` | `agent`, one agent
  board per project, never the default). `tasks.is_agent` denormalised from it
  by a trigger; `tasks.agent_meta`; agent tasks cannot enter a sprint (CHECK).
  `epics.is_agent` + `epics.external_ref` (`M14`); the agent's task id
  (`M14.T3`) reuses `tasks.external_ref`. Agent tasks keep ordinary `KEY-N`
  keys so git linking and `/tasks/:key` work unchanged. Human views that scan a
  whole project skip agent tasks (board, backlog, dashboard, metrics, project
  report, export, timeline epics); search and the query language keep them.
  People cannot edit, move, delete, schedule, link, re-parent or log time on
  agent tasks, nor reshape the agent board or its epics, nor move their own
  work onto it: `409` with a sentence. Comments stay open.
- **B — agent identity and key.** A non-login agent user per project; a
  project-scoped key (own prefix, shown once, rotate/revoke by leads) accepted
  only on `/agent/*` (`GET /agent/whoami` lets a setup check its key).
  Managed at `GET|POST|DELETE /projects/:key/agent/key`.
- **C — ingest.** `PUT /agent/sync` (idempotent snapshot: loop state,
  workstreams, tasks upserted by external ref; any number of workstreams may
  carry tasks, which is what backfilling finished milestones uses) and
  `POST /agent/heartbeat`.
- **D — status and report.** `GET /projects/:key/agent` (live | stale from the
  heartbeat age, plus the loop's own status) and
  `GET /projects/:key/agent/report` (deterministic text, no model).
- **E — workstreams page.** `/projects/:key/workstreams`: status strip,
  collapsible workstream rows, the board read-only; empty state and key dialog.
- **F — chip and report panel** on the human board; hidden only when no key
  exists.
- **G — autoloop reporter** (in the autoloop repository): `sprintly.py` with
  `sync`, `heartbeat`, `stopped` and `backfill` (archived milestones).

**Acceptance criteria (A):**
1. A task on the agent board is flagged by the database, and the database
   refuses to put it in a sprint; a project has at most one agent board.
2. Board, backlog, timeline epics, dashboard and metrics do not show agent
   tasks; `GET /projects/:key/tasks?board=agent` does.
3. Every human write on an agent task, its board, columns or epics answers
   `409`; so does moving human work onto the agent board. Comments succeed.

**Test plan (A):** Integration `apps/api/tests/agent_board.rs`, one test per
criterion, through the real router.

**Acceptance criteria (B):**
1. A lead with a session issues the key (shown once), rotates it (the old one
   dies) and revokes it; the first issue creates the agent's user and board,
   later ones create nothing.
2. Contributors, outsiders and personal API tokens cannot manage the key.
3. The key authenticates `/agent/*` only; every other route answers `401` to
   it, and `/agent/*` answers `401` to anything else.
4. The agent's user cannot sign in, cannot be made a member, and does not
   appear in people search.

**Test plan (B):** Integration `apps/api/tests/agents.rs`, one test per
criterion; unit tests for key shape and name rules in `domain::agents`.

**Acceptance criteria (C):**
1. A first sync fills the agent board: one epic per workstream, one card per
   task in the column its state maps to, written as the agent's user, with
   the agent's ref kept on the card.
2. Sending the same snapshot again changes nothing and records no activity.
3. A later snapshot moves, retitles and reopens cards, and removes the ones
   the agent dropped; a workstream sent without `tasks` keeps its cards.
4. A snapshot in which finished workstreams carry their tasks (a backfill)
   files them under the right workstreams, done.
5. Malformed snapshots answer `422` and change nothing; a revoked key answers
   `401`; an archived project answers `409`. A heartbeat updates the loop
   state without touching the board.

**Test plan (C):** Integration `apps/api/tests/agent_sync.rs`, one test per
criterion; unit tests for the state mapping and validation in
`domain::agent_sync`.

**Acceptance criteria (D):**
1. Before a key exists the status says so (`configured: false`); with a key
   and no report yet, liveness is `never`.
2. After a sync the agent is `live`, with the loop's own status, the
   workstreams in roadmap order and task counts per state; with no heartbeat
   for longer than the threshold it is `stale` while the loop's status stays
   what it last said; a heartbeat makes it `live` again.
3. The report has three paragraphs — completed, in progress, remaining — is
   about the open workstream, and reads the same each time for the same board.
4. Any project member can read both; outsiders and the agent's key cannot.

**Test plan (D):** Integration `apps/api/tests/agent_status.rs`, one test per
criterion; unit tests for liveness, focus and the wording in
`domain::agent_status`.

**Acceptance criteria (E):**
1. A project with no agent shows an empty state; a lead creates the key from
   it, sees it once with the two `autoloop.env` lines, and can rotate or
   revoke it later. Non-leads see no key control.
2. After a sync the page shows — without a reload — whether the agent is live,
   what the loop last said, open questions, progress, and the workstreams in
   roadmap order; the open workstream is expanded into its four columns.
3. Nothing on the page creates, edits or moves a task. An agent task's own
   page says who owns it, offers no edit controls, and keeps comments.
4. The team's board shows none of the agent's cards.

**Test plan (E):** Playwright `apps/e2e/tests/agent-workstreams-smoke.spec.ts`;
unit tests for the wording helpers in `apps/web/lib/agent.test.ts`.

**Acceptance criteria (F):**
1. The team's board shows no agent chip while the project has no agent key.
2. With a key, the chip sits at the right of the board's view bar and says
   live / stale / not seen yet in words, plus the loop's status; a blocked
   loop is marked and counts its questions.
3. The chip opens a panel that generates the report on request, shows its
   three sections, copies it as markdown, and links to the workstreams page.

**Test plan (F):** Playwright `apps/e2e/tests/agent-chip-report-smoke.spec.ts`.

**G** is built and tested in the autoloop repository: `sprintly.py` reads the
loop's files and calls `/agent/*`; its suite runs against a fake Sprintly.

---

## Changelog of this file

- _initial_ — roadmap created with M11–M17 (H1–H7, F1–F18).
- _2026-12-06_ — M18 added: F19 agent workstreams (parts A–G); part A in progress.
- _2026-12-06_ — F19: agent routes live at `/agent/*` under `/api/v1` (not `/agent/v1/*`); part B criteria added.
- _2026-12-06_ — F19: part C criteria added.
- _2026-12-06_ — F19: part D criteria added.
- _2026-12-06_ — F19: part E criteria added.
- _2026-12-06_ — F19: part F criteria added.
- _2026-12-06_ — F19: PR links for parts A–G.
