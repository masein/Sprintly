-- The agent users go with their record; their boards and tasks are F19-A's.
DELETE FROM users WHERE kind = 'agent';
DROP TABLE IF EXISTS project_agents;
ALTER TABLE users DROP COLUMN IF EXISTS kind;
