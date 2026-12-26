-- A made-up conversation_summaries.db with the columns that are read, as in agy 1.6.4.
PRAGMA journal_mode = WAL;
CREATE TABLE conversation_summaries (conversation_id text PRIMARY KEY, parent_conversation_id text NOT NULL DEFAULT "", status text NOT NULL DEFAULT "", not_fully_idle numeric NOT NULL DEFAULT false, killed numeric NOT NULL DEFAULT false, has_waiting_steps NUMERIC NOT NULL DEFAULT 0);
INSERT INTO conversation_summaries VALUES
('idle', '', 'CASCADE_RUN_STATUS_IDLE', 0, 0, 0),
('works', '', 'CASCADE_RUN_STATUS_RUNNING', 1, 0, 0),
('stops', '', 'CASCADE_RUN_STATUS_CANCELING', 0, 0, 0),
('killed', '', 'CASCADE_RUN_STATUS_RUNNING', 1, 1, 0),
('asks', '', 'CASCADE_RUN_STATUS_RUNNING', 1, 0, 1),
('has a subagent', '', 'CASCADE_RUN_STATUS_IDLE', 1, 0, 0),
('subagent', 'has a subagent', 'CASCADE_RUN_STATUS_RUNNING', 1, 0, 0),
('its subagent asks', 'subagent', 'CASCADE_RUN_STATUS_RUNNING', 1, 0, 1),
('is over', '', 'CASCADE_RUN_STATUS_IDLE', 0, 0, 0),
('has asked', 'is over', 'CASCADE_RUN_STATUS_RUNNING', 1, 0, 1),
('loop 1', 'loop 2', 'CASCADE_RUN_STATUS_RUNNING', 1, 0, 1),
('loop 2', 'loop 1', 'CASCADE_RUN_STATUS_RUNNING', 1, 0, 0);
