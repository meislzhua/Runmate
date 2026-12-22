-- 0001_init: commands / runs / settings（doc/06-数据库设计.md）
CREATE TABLE commands (
  id            INTEGER PRIMARY KEY,
  name          TEXT    NOT NULL UNIQUE,
  command       TEXT    NOT NULL,
  workdir       TEXT,
  env           TEXT,
  auto_restart  INTEGER NOT NULL DEFAULT 0,
  remark        TEXT,
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL
);

CREATE TABLE runs (
  id            TEXT    PRIMARY KEY,
  command_id    INTEGER NOT NULL,
  command_name  TEXT    NOT NULL,
  status        TEXT    NOT NULL,
  exit_code     INTEGER,
  error         TEXT,
  started_at    INTEGER NOT NULL,
  stopped_at    INTEGER
);
CREATE INDEX idx_runs_command_id ON runs(command_id);
CREATE INDEX idx_runs_status     ON runs(status);
CREATE INDEX idx_runs_started_at ON runs(started_at);

CREATE TABLE settings (
  key         TEXT PRIMARY KEY,
  value       TEXT NOT NULL,
  updated_at  INTEGER NOT NULL
);
