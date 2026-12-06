-- F19-A: the agent board — a second board in the same project that mirrors an
-- autonomous agent's roadmap (workstreams = epics, tasks = cards). Humans read
-- it; only the agent's ingest path writes it.
--
-- Nearly every aggregate in Sprintly (backlog, dashboard, metrics, search)
-- scans tasks by project, not by board, so "which board" has to be answerable
-- without a join. `tasks.is_agent` is that answer: denormalised from
-- `boards.kind` by a trigger, never set by hand.

ALTER TABLE boards
    ADD COLUMN kind TEXT NOT NULL DEFAULT 'human'
        CHECK (kind IN ('human', 'agent'));

-- One agent per project, so one agent board per project. An agent board is
-- never the default board: `is_default` is what every human surface opens.
CREATE UNIQUE INDEX boards_agent_per_project_idx
    ON boards (project_id) WHERE kind = 'agent' AND deleted_at IS NULL;
ALTER TABLE boards
    ADD CONSTRAINT boards_agent_not_default CHECK (kind <> 'agent' OR is_default = false);

ALTER TABLE tasks
    ADD COLUMN is_agent   BOOLEAN NOT NULL DEFAULT false,
    -- What the agent knows that Sprintly has no column for: the reopened
    -- flag, the verify note, the model that ran it.
    ADD COLUMN agent_meta JSONB   NOT NULL DEFAULT '{}'::jsonb;

-- The agent's own id for a task ("M14.T3") goes in `tasks.external_ref`, the
-- column the Jira import added for the same job: the ingest upserts on it, and
-- `tasks_external_ref_uniq` already keeps it unique per project. Jira keys
-- carry no dot, so the two sources cannot collide.

-- Sprints are the humans' commitment. An agent task in one would count toward
-- burndown and velocity, so the database refuses it outright.
ALTER TABLE tasks
    ADD CONSTRAINT tasks_agent_not_in_sprint CHECK (NOT is_agent OR sprint_id IS NULL);

CREATE OR REPLACE FUNCTION sprintly_tasks_set_is_agent() RETURNS trigger AS $$
BEGIN
    NEW.is_agent := COALESCE(
        (SELECT b.kind = 'agent' FROM boards b WHERE b.id = NEW.board_id), false);
    RETURN NEW;
END
$$ LANGUAGE plpgsql;

CREATE TRIGGER tasks_set_is_agent
    BEFORE INSERT OR UPDATE OF board_id ON tasks
    FOR EACH ROW EXECUTE FUNCTION sprintly_tasks_set_is_agent();

-- A workstream is an epic the agent owns. `external_ref` keeps the roadmap's
-- own identifier ("M14") so references in code and reports still resolve.
ALTER TABLE epics
    ADD COLUMN is_agent     BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN external_ref TEXT;

CREATE UNIQUE INDEX epics_project_external_ref_idx
    ON epics (project_id, external_ref) WHERE external_ref IS NOT NULL;
