use anyhow::{Result, ensure};
use rusqlite::Connection;

pub const VERSION: i64 = 4;

pub(super) fn migrate(db: &Connection, from: i64) -> Result<()> {
    ensure!(from <= VERSION, "数据库来自更新版本，请先更新 TokTakenWin");
    if from == VERSION { return Ok(()); }
    if from == 0 { db.execute_batch("PRAGMA journal_mode=WAL;")?; }
    let tx = db.unchecked_transaction()?;
    if from == 0 {
        tx.execute_batch("
            CREATE TABLE secrets(name TEXT PRIMARY KEY, value BLOB NOT NULL);
            CREATE TABLE projects(id TEXT PRIMARY KEY, path TEXT NOT NULL UNIQUE, alias TEXT NOT NULL);
            CREATE TABLE turns(
                id TEXT PRIMARY KEY, project TEXT REFERENCES projects(id), harness TEXT NOT NULL,
                ended INTEGER NOT NULL, input INTEGER NOT NULL, output INTEGER NOT NULL,
                cache INTEGER NOT NULL, requests INTEGER NOT NULL, payload TEXT NOT NULL);
            CREATE INDEX turns_ended ON turns(ended);
            CREATE TABLE settled(id TEXT PRIMARY KEY);
            CREATE TABLE live(
                id TEXT PRIMARY KEY, project TEXT REFERENCES projects(id), harness TEXT NOT NULL,
                ended INTEGER NOT NULL, input INTEGER NOT NULL, output INTEGER NOT NULL,
                cache INTEGER NOT NULL, payload TEXT NOT NULL);
            CREATE TABLE activity(at INTEGER NOT NULL,kind TEXT NOT NULL,n INTEGER NOT NULL,
                duplicates INTEGER NOT NULL,status INTEGER NOT NULL,error TEXT);
            CREATE VIEW usage AS
                SELECT project,harness,ended,input,output,cache,requests,1 AS turns FROM turns
                UNION ALL SELECT project,harness,ended,input,output,cache,1,0 FROM live
                    WHERE ended >= unixepoch()-1800;")?;
    }
    if from < 2 { crate::profiles::migrate(&tx)?; }
    if from < 3 {
        tx.execute_batch("
            ALTER TABLE activity ADD COLUMN sources TEXT NOT NULL DEFAULT '[]';
            ALTER TABLE turns ADD COLUMN hook_event TEXT;
            ALTER TABLE live ADD COLUMN hook_event TEXT;
            ALTER TABLE turns ADD COLUMN project_conflict INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE live ADD COLUMN project_conflict INTEGER NOT NULL DEFAULT 0;
            CREATE TABLE agy_offsets(file BLOB PRIMARY KEY, position INTEGER NOT NULL, anchor BLOB NOT NULL);")?;
    }
    if from > 0 {
        tx.execute_batch("
            DROP INDEX IF EXISTS turns_project;
            ALTER TABLE projects DROP COLUMN allowed;
            ALTER TABLE turns DROP COLUMN sent;
            ALTER TABLE live DROP COLUMN sent;")?;
    }
    // 本机保留范围独立于项目授权。目标设备变更时，显式放行的记录随设备一起失效。
    tx.execute_batch("
        ALTER TABLE targets ADD COLUMN retry_at INTEGER NOT NULL DEFAULT 0;
        ALTER TABLE turns ADD COLUMN local_only INTEGER NOT NULL DEFAULT 0;
        ALTER TABLE settled ADD COLUMN turn_id TEXT;
        CREATE INDEX turns_project ON turns(project);
        CREATE TABLE releases(
            target TEXT NOT NULL REFERENCES targets(name) ON DELETE CASCADE,
            record TEXT NOT NULL REFERENCES turns(id) ON DELETE CASCADE,
            PRIMARY KEY(target,record));
        CREATE VIEW eligible_history AS
            SELECT a.target,a.wire,t.id,t.ended,t.payload,t.hook_event FROM turns t
            JOIN access a ON a.project=t.project AND a.allowed=1
            WHERE t.project_conflict=0 AND (t.local_only=0 OR EXISTS(
                SELECT 1 FROM releases x WHERE x.target=a.target AND x.record=t.id));
        CREATE TABLE evidence(id TEXT PRIMARY KEY,project TEXT REFERENCES projects(id),conflict INTEGER NOT NULL);
        INSERT INTO evidence SELECT id,project,project_conflict FROM live;
        INSERT OR REPLACE INTO settled(id,turn_id)
            SELECT json_extract(j.value,'$.requestId'),t.id FROM turns t,json_each(t.payload,'$.requests') j;
        CREATE TABLE agy_legacy(id TEXT NOT NULL,harness TEXT NOT NULL,PRIMARY KEY(id,harness));
        INSERT OR IGNORE INTO agy_legacy SELECT json_extract(payload,'$.sessionId'),harness FROM turns
            WHERE harness IN ('antigravity-app','antigravity-cli');
        INSERT OR IGNORE INTO agy_legacy SELECT id,harness FROM live
            WHERE harness IN ('antigravity-app','antigravity-cli');
        CREATE TABLE codex_offsets(file BLOB PRIMARY KEY, position INTEGER NOT NULL, anchor BLOB NOT NULL,
            line INTEGER NOT NULL, state BLOB NOT NULL);
        CREATE TABLE hook_seen(harness TEXT NOT NULL,event TEXT NOT NULL,at INTEGER NOT NULL,
            PRIMARY KEY(harness,event));
        CREATE TABLE preferences(key TEXT PRIMARY KEY,value TEXT NOT NULL);
        CREATE TABLE scans(id INTEGER PRIMARY KEY CHECK(id=1), phase TEXT NOT NULL,app TEXT,
            added INTEGER NOT NULL,error TEXT,at INTEGER NOT NULL);
        ALTER TABLE activity ADD COLUMN target TEXT;
        CREATE INDEX receipts_record ON receipts(record,kind);")?;
    if from > 0 {
        tx.execute("INSERT INTO preferences VALUES('welcome','done')", [])?;
    }
    tx.pragma_update(None, "user_version", VERSION)?;
    tx.commit()?;
    Ok(())
}
