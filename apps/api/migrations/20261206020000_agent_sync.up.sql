-- F19-C: what a workstream needs beyond an epic's columns. The agent sends
-- its workstreams in roadmap order with a status of its own (a workstream in
-- `verification` has a pull request open — not something task counts show).

ALTER TABLE epics
    ADD COLUMN agent_position INTEGER,
    ADD COLUMN agent_status   TEXT
        CHECK (agent_status IN ('planned', 'in_progress', 'verification', 'done'));
