DROP INDEX IF EXISTS epics_project_external_ref_idx;
ALTER TABLE epics
    DROP COLUMN IF EXISTS external_ref,
    DROP COLUMN IF EXISTS is_agent;

DROP TRIGGER IF EXISTS tasks_set_is_agent ON tasks;
DROP FUNCTION IF EXISTS sprintly_tasks_set_is_agent();
ALTER TABLE tasks DROP CONSTRAINT IF EXISTS tasks_agent_not_in_sprint;
ALTER TABLE tasks
    DROP COLUMN IF EXISTS agent_meta,
    DROP COLUMN IF EXISTS is_agent;

ALTER TABLE boards DROP CONSTRAINT IF EXISTS boards_agent_not_default;
DROP INDEX IF EXISTS boards_agent_per_project_idx;
ALTER TABLE boards DROP COLUMN IF EXISTS kind;
