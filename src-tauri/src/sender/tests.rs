use super::{Delivery, Destination, PARALLEL, queue};
use crate::{Collection, client::Profile, profiles, sources, storage::{self, Import}, transport::Failure, usage};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{env, path::{Path, PathBuf}};
use uuid::Uuid;

fn add_destination(db: &mut Connection, name: &str) -> Result<Destination> {
    let credentials = Uuid::new_v4().simple().to_string();
    let device = Profile::new("https://127.0.0.1".into(), credentials)?;
    profiles::add_on(db, name, device, None, true)?;
    Destination::list(db, Some(name))?.pop().context("缺少同步目标")
}

fn turn(project: &Path) -> Value {
    let now = crate::now();
    let session = Uuid::new_v4();
    // 取自实际的 PLANNER_RESPONSE，仅包含计数字段。
    json!({
        "sessionId":session.to_string(),"turnId":format!("{session}:t:0"),
        "projectKey":project,"harness":"antigravity-app","startedAt":now,"endedAt":now,
        "status":"completed","requests":[{
            "requestId":format!("{session}:step:1"),"sequence":0,"startedAt":now,
            "type":"main","status":"ok","usage":usage::tokens(20644,151,11600,0,0,0)
        }]
    })
}

fn history(db: &mut Connection, row: &Value, mode: Import<'_>) -> Result<usize> {
    let key = storage::identity(db, None)?;
    let data = Collection { turns: vec![row.clone()], ..Default::default() };
    storage::insert(db, &key, data, mode)
}

fn pulse(db: &mut Connection, row: &Value, at: &str) -> Result<usize> {
    let key = storage::identity(db, None)?;
    let mut record = row.clone();
    record["requests"] = json!([usage::pulse(&row["requests"][0], json!(at))]);
    let data = Collection { pulses: vec![record], ..Default::default() };
    storage::insert(db, &key, data, Import::Hook("PostInvocation"))
}

#[test]
fn local_import_needs_explicit_scope_for_each_destination() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let row = turn(dir.path());
    let mut db = storage::isolated()?;
    let one = add_destination(&mut db, "one")?;
    let two = add_destination(&mut db, "two")?;
    assert_eq!(history(&mut db, &row, Import::History)?, 1);
    assert_eq!(profiles::pending(&db, &one.name)?, (0, 0));
    profiles::grant_on(&mut db, &one.name, None, true, &one.binding, false)?;
    assert_eq!(profiles::pending(&db, &one.name)?, (1, 0));
    let batch = queue::history_batches(&db, &one.name, false, 1, 1)?.remove(0);
    queue::authorize(&db, &one, &batch, false)?;
    assert_eq!(history(&mut db, &row, Import::Local)?, 0);
    assert!(queue::authorize(&db, &one, &batch, false).is_err());
    assert_eq!(history(&mut db, &row, Import::History)?, 0);
    assert_eq!(history(&mut db, &row, Import::Hook("Stop"))?, 0);
    for dest in [&one, &two] {
        profiles::grant_on(&mut db, &dest.name, None, true, &dest.binding, true)?;
        queue::scope(&db, dest, Delivery::default())?;
        assert_eq!(profiles::pending(&db, &dest.name)?, (0, 0));
        assert!(queue::history_batches(&db, &dest.name, false, 1, 1)?.is_empty());
    }
    let ids = [storage::identity(&db, None)?.turn_id(&row)?];
    let release = Delivery { ids: Some(&ids), release: Some(&one.binding), ..Default::default() };
    assert!(queue::scope(&db, &two, release).is_err());
    queue::scope(&db, &one, release)?;
    assert_eq!(profiles::pending(&db, &one.name)?, (1, 0));
    assert_eq!(profiles::pending(&db, &two.name)?, (0, 0));
    let batches = queue::history_batches(&db, &one.name, true, usize::MAX, PARALLEL)?;
    let body = &batches[0].bodies[0];
    assert!(body["projectId"].as_str().is_some_and(queue::valid_id));
    assert!(body.get("projectKey").is_none());
    assert!(!body.to_string().contains(dir.path().file_name().unwrap().to_str().unwrap()));
    queue::authorize(&db, &one, &batches[0], false)?;
    db.execute("UPDATE options SET paused=1", [])?;
    assert!(queue::authorize(&db, &one, &batches[0], false).is_err());
    db.execute("UPDATE options SET paused=0", [])?;
    profiles::grant_on(&mut db, &one.name, None, false, &one.binding, false)?;
    assert!(queue::authorize(&db, &one, &batches[0], false).is_err());
    profiles::grant_on(&mut db, &one.name, None, true, &one.binding, false)?;
    assert_eq!(history(&mut db, &row, Import::Local)?, 0);
    assert_eq!(profiles::pending(&db, &one.name)?, (0, 0));
    Ok(())
}

#[test]
fn conflict_survives_expiry_and_late_delivery() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let mut db = storage::isolated()?;
    let dest = add_destination(&mut db, "project")?;
    profiles::grant_on(&mut db, &dest.name, None, true, &dest.binding, true)?;
    let row = turn(dir.path());
    let mut conflict = row.clone();
    conflict["projectKey"] = json!(other.path());
    let past = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    pulse(&mut db, &row, &past)?;
    pulse(&mut db, &conflict, &past)?;
    let later = turn(dir.path());
    pulse(&mut db, &later, &crate::now())?;
    assert_eq!(db.query_row("SELECT count(*) FROM live", [], |r| r.get::<_,i64>(0))?, 1);
    assert!(db.prepare("SELECT 1 FROM evidence WHERE conflict")?.exists([])?);
    let batch = queue::live_batches(&db, &dest.name, 1)?.remove(0);
    queue::authorize(&db, &dest, &batch, true)?;
    history(&mut db, &row, Import::History)?;
    assert_eq!(profiles::pending(&db, &dest.name)?, (0, 1));
    history(&mut db, &later, Import::History)?;
    assert!(queue::authorize(&db, &dest, &batch, true).is_err());
    assert_eq!(profiles::pending(&db, &dest.name)?, (1, 0));
    let mut changed = later.clone();
    changed["projectKey"] = json!(other.path());
    assert_eq!(pulse(&mut db, &changed, &crate::now())?, 0);
    history(&mut db, &later, Import::History)?;
    assert_eq!(profiles::pending(&db, &dest.name)?, (0, 0));
    assert_eq!(db.query_row("SELECT count(*) FROM turns WHERE project IS NULL AND project_conflict",
        [], |r| r.get::<_, i64>(0))?, 2);
    let mut duplicate = vec![row, conflict];
    sources::merge_duplicates(&mut duplicate)?;
    assert_eq!(duplicate.len(), 1);
    assert_eq!(duplicate[0]["workspaceConflict"], true);
    assert!(duplicate[0]["projectKey"].is_null());
    Ok(())
}

#[test]
fn richer_turn_settles_the_new_request_once() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut db = storage::isolated()?;
    let original = turn(dir.path());
    let mut partial = original.clone();
    partial["projectKey"] = Value::Null;
    history(&mut db, &partial, Import::History)?;
    history(&mut db, &original, Import::Hook("Stop"))?;
    assert!(db.prepare("SELECT 1 FROM turns WHERE project IS NULL")?.exists([])?);
    let mut full = original.clone();
    full["confirmedWorkspace"] = json!(true);
    let extra = json!({"requestId":Uuid::new_v4().to_string(),"sequence":1,"startedAt":crate::now(),
        "type":"main","status":"ok","usage":usage::tokens(711,40,31973,0,0,0)});
    let mut second = original.clone();
    second["requests"] = json!([extra]);
    pulse(&mut db, &second, &crate::now())?;
    full["requests"].as_array_mut().unwrap().push(extra);
    assert_eq!(history(&mut db, &full, Import::History)?, 0);
    assert_eq!(history(&mut db, &partial, Import::History)?, 0);
    assert_eq!(pulse(&mut db, &second, &crate::now())?, 0);
    assert!(!db.prepare("SELECT 1 FROM live")?.exists([])?);
    assert_eq!(db.query_row("SELECT count(*) FROM settled WHERE turn_id IS NOT NULL",
        [], |r| r.get::<_,i64>(0))?, 2);
    assert_eq!(db.query_row("SELECT input+output+cache FROM turns WHERE requests=2 AND project IS NOT NULL",
        [], |r| r.get::<_,i64>(0))?, 65119);
    let mut undated = turn(dir.path());
    undated["endedAt"] = Value::Null;
    assert!(history(&mut db, &undated, Import::History).is_err());
    Ok(())
}

#[test]
fn throttle_is_typed_and_scoped_to_the_destination() -> Result<()> {
    let mut db = storage::isolated()?;
    let one = add_destination(&mut db, "one")?;
    let two = add_destination(&mut db, "two")?;
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(reqwest::header::RETRY_AFTER, "37".parse()?);
    let http = Failure::http(429, &headers);
    let relay = Failure::response(429, Some(37));
    assert_eq!(http.retry, Some(37));
    assert_eq!(http.retry, relay.retry);
    assert_eq!(Failure::classify(&anyhow::Error::new(http).context("同步")).status, 429);
    db.execute("UPDATE targets SET retry_at=unixepoch()+? WHERE name=?", params![http.retry, one.name])?;
    assert!(!one.active(&db)?);
    assert!(one.backoff(&db)? > 0);
    assert!(two.active(&db)?);
    assert_eq!(two.backoff(&db)?, 0);
    Ok(())
}

#[test]
#[ignore = "需要 .work 下含真实大回合和成功回执的数据库副本"]
fn replay_large_turns_preserves_receipts() -> Result<()> {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().canonicalize()?;
    let source = PathBuf::from(env::var_os("TOKTAKENWIN_QUEUE_COPY").context("需要数据库副本")?).canonicalize()?;
    ensure!(source.starts_with(repo.join(".work")), "请提供独立数据库副本");
    let folder = tempfile::tempdir_in(repo.join(".work"))?;
    let db_path = folder.path().join("usage.sqlite");
    sources::open_db(&source)?.execute("VACUUM INTO ?", [db_path.to_str().unwrap()])?;
    let db = Connection::open(db_path)?;
    let dest = Destination::list(&db, None)?.pop().context("副本中没有可用服务")?;
    let ids = db.prepare("SELECT t.id FROM turns t JOIN access a ON a.project=t.project
        JOIN receipts r ON r.target=a.target AND r.record=t.id AND r.kind='history'
        WHERE a.target=? AND a.allowed=1 AND r.error IS NULL AND length(t.payload)>?")?
        .query_map(params![dest.name,queue::HISTORY_BYTES], |r| r.get::<_,String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(!ids.is_empty(), "需要已确认的完整大回合");
    let receipts = || db.query_row("SELECT count(*) FROM receipts WHERE error IS NULL",
        [], |row| row.get::<_,i64>(0));
    let before = receipts()?;
    queue::scope(&db, &dest, Delivery { ids: Some(&ids), replay: true,
        release: Some(&dest.binding), ..Default::default() })?;
    let batches = queue::history_batches(&db, &dest.name, true, usize::MAX, ids.len())?;
    assert_eq!(batches.len(), ids.len());
    for batch in batches {
        assert_eq!(batch.records.len(), 1);
        assert!(batch.bytes > queue::HISTORY_BYTES);
        let original: Value = serde_json::from_str(&batch.records[0].payload)?;
        assert_eq!(batch.bodies[0]["requests"], original["requests"]);
        queue::authorize(&db, &dest, &batch, false)?;
    }
    queue::scope(&db, &dest, Delivery::default())?;
    assert_eq!(receipts()?, before);
    assert!(!db.prepare("SELECT 1 FROM sync_scope")?.exists([])?);
    Ok(())
}
