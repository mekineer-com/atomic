ALTER TABLE chat_citations ADD COLUMN IF NOT EXISTS memory_ref BIGINT;
INSERT INTO schema_version (version) VALUES (22);
