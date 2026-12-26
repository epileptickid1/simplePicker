-- A made-up database of OpenCode with the tables and columns that are read, as in 1.19.6.
PRAGMA journal_mode = WAL;
CREATE TABLE session (id text PRIMARY KEY, project_id text NOT NULL, parent_id text, directory text NOT NULL, title text NOT NULL, version text NOT NULL, revert text, permission text, time_created integer NOT NULL, time_updated integer NOT NULL, time_archived integer);
CREATE TABLE message (id text PRIMARY KEY, session_id text NOT NULL, time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL);
CREATE INDEX message_session_time_created_id_idx ON message (session_id, time_created, id);
CREATE TABLE part (id text PRIMARY KEY, message_id text NOT NULL, session_id text NOT NULL, time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL);
CREATE INDEX part_message_id_id_idx ON part (message_id, id);

INSERT INTO session VALUES
('ses_1', 'global', NULL, 'C:/dev/simplePicker', 'Разбор opencode.db', '1.19.6', NULL, NULL, 1798000000000, 1798000060000, NULL),
('ses_1sub', 'global', 'ses_1', 'C:/dev/simplePicker', 'Find files (@explore subagent)', '1.19.6', NULL, '[{"permission":"task","pattern":"*","action":"deny"}]', 1798000020000, 1798000030000, NULL),
('ses_2', 'global', NULL, 'C:/dev/shop-api', 'New session - 2026-12-23T04:26:40.000Z', '1.19.6', '{"messageID":"msg_23"}', NULL, 1798000000000, 1798000050000, NULL),
('ses_archived', 'global', NULL, 'C:/dev/labs', 'Archived', '1.19.6', NULL, NULL, 1798000000000, 1798000000000, 1798000010000),
('ses_empty', 'global', NULL, 'C:/dev/labs', 'New session - 2026-12-23T04:26:40.000Z', '1.19.6', NULL, NULL, 1798000000000, 1798000000000, NULL),
('ses_run', 'global', NULL, 'C:/dev/labs', 'Without interface', '1.19.6', NULL, '[{"permission":"question","pattern":"*","action":"deny"},{"permission":"plan_enter","pattern":"*","action":"deny"}]', 1798000000000, 1798000000000, NULL);

INSERT INTO message VALUES
('msg_11', 'ses_1', 1798000000000, 1798000000000, '{"role":"user","time":{"created":1798000000000},"agent":"build","summary":{"diffs":[]}}'),
('msg_12', 'ses_1', 1798000001000, 1798000001000, '{"parentID":"msg_11","role":"assistant","time":{"created":1798000001000,"completed":1798000040000},"finish":"stop"}'),
('msg_13', 'ses_1', 1798000050000, 1798000050000, '{"role":"user","time":{"created":1798000050000},"agent":"build"}'),
('msg_14', 'ses_1', 1798000051000, 1798000051000, '{"parentID":"msg_13","role":"assistant","time":{"created":1798000051000,"completed":1798000060000},"error":{"name":"MessageAbortedError"}}'),
('msg_s0', 'ses_1sub', 1798000020000, 1798000020000, '{"role":"user","time":{"created":1798000020000},"agent":"explore"}'),
('msg_s1', 'ses_1sub', 1798000021000, 1798000021000, '{"role":"assistant","time":{"created":1798000021000,"completed":1798000030000},"finish":"stop"}'),
('msg_21', 'ses_2', 1798000000000, 1798000000000, '{"role":"user","time":{"created":1798000000000},"agent":"build"}'),
('msg_22', 'ses_2', 1798000001000, 1798000001000, '{"role":"assistant","time":{"created":1798000001000,"completed":1798000002000},"finish":"stop"}'),
('msg_23', 'ses_2', 1798000040000, 1798000040000, '{"role":"user","time":{"created":1798000040000},"agent":"build"}'),
('msg_24', 'ses_2', 1798000041000, 1798000041000, '{"role":"assistant","time":{"created":1798000041000,"completed":1798000042000},"finish":"stop"}'),
('msg_a1', 'ses_archived', 1798000000000, 1798000000000, '{"role":"user","time":{"created":1798000000000}}'),
('msg_r1', 'ses_run', 1798000000000, 1798000000000, '{"role":"user","time":{"created":1798000000000}}');

INSERT INTO part VALUES
('prt_11', 'msg_11', 'ses_1', 0, 0, '{"type":"text","text":"разбери opencode.db"}'),
('prt_12', 'msg_12', 'ses_1', 0, 0, '{"type":"step-start"}'),
('prt_13', 'msg_12', 'ses_1', 0, 0, '{"type":"tool","tool":"task","state":{"status":"completed","input":{},"output":"the \"user\" said \"text\"","metadata":{"sessionId":"ses_1sub"}}}'),
('prt_14', 'msg_12', 'ses_1', 0, 0, '{"type":"text","text":"an answer"}'),
('prt_15', 'msg_13', 'ses_1', 0, 0, '{"type":"text","text":"посмотри @src/main.rs"}'),
('prt_16', 'msg_13', 'ses_1', 0, 0, '{"type":"text","synthetic":true,"text":"Called the Read tool"}'),
('prt_17', 'msg_13', 'ses_1', 0, 0, '{"type":"file","mime":"text/plain","filename":"src/main.rs","source":{"type":"file","text":{"value":"@src/main.rs"}}}'),
('prt_18', 'msg_13', 'ses_1', 0, 0, '{"type":"text","text":"и тесты"}'),
('prt_s0', 'msg_s0', 'ses_1sub', 0, 0, '{"type":"text","text":"a task from the agent"}'),
('prt_21', 'msg_21', 'ses_2', 0, 0, '{"type":"text","text":"почему падает\nзаказ?"}'),
('prt_23', 'msg_23', 'ses_2', 0, 0, '{"type":"text","text":"undone"}'),
('prt_a1', 'msg_a1', 'ses_archived', 0, 0, '{"type":"text","text":"old"}'),
('prt_r1', 'msg_r1', 'ses_run', 0, 0, '{"type":"text","text":"from a script"}');
