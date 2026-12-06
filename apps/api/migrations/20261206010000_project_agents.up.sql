-- F19-B: the agent's identity and its key.
--
-- An agent acts as a user row of its own (`kind = 'agent'`), so the activity
-- feed, comments and avatars need nothing new. It is not a person: it cannot
-- log in, is no project member, and stays out of people lists and payroll.
--
-- `project_agents` is the one-agent-per-project record: who it is, the hash of
-- its key, and the last thing it told us about itself. The key is `sla_` +
-- base64url(32 random bytes), shown once; only sha256 of the raw bytes is
-- stored. It opens `/agent/*` for this one project and nothing else — the
-- ordinary auth path never looks at this table.

ALTER TABLE users
    ADD COLUMN kind TEXT NOT NULL DEFAULT 'human'
        CHECK (kind IN ('human', 'agent'));

CREATE TABLE project_agents (
    project_id        UUID PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    user_id           UUID NOT NULL UNIQUE REFERENCES users(id) ON DELETE CASCADE,
    name              TEXT NOT NULL DEFAULT 'autoloop',

    -- NULL = revoked (or never issued): the agent, its board and its history
    -- stay; nothing can write to them until a lead issues a new key.
    key_hash          BYTEA UNIQUE,
    key_created_at    TIMESTAMPTZ,
    key_created_by    UUID REFERENCES users(id) ON DELETE SET NULL,
    key_last_used_at  TIMESTAMPTZ,

    -- What the agent last reported (written by the ingest, F19-C). "Live" is
    -- not stored: it is the age of `last_heartbeat_at`, judged at read time.
    last_heartbeat_at TIMESTAMPTZ,
    last_sync_at      TIMESTAMPTZ,
    loop_status       TEXT CHECK (loop_status IN (
                          'running', 'blocked', 'waiting_merge',
                          'sleeping', 'stopped', 'finished')),
    milestone         TEXT,
    stage             TEXT,
    detail            TEXT,
    branch            TEXT,
    pr_url            TEXT,
    questions         JSONB NOT NULL DEFAULT '[]'::jsonb,

    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TRIGGER project_agents_touch_updated_at
    BEFORE UPDATE ON project_agents
    FOR EACH ROW EXECUTE FUNCTION sprintly_touch_updated_at();
