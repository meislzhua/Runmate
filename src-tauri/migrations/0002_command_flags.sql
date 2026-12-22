-- 0002_command_flags: inherit_env / auto_start（doc/06-数据库设计.md §2）
ALTER TABLE commands ADD COLUMN inherit_env INTEGER NOT NULL DEFAULT 1;
ALTER TABLE commands ADD COLUMN auto_start  INTEGER NOT NULL DEFAULT 0;
