ALTER TABLE epics
    DROP COLUMN IF EXISTS agent_status,
    DROP COLUMN IF EXISTS agent_position;
