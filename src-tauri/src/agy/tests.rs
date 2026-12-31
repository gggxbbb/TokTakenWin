use super::{CLI, DESKTOP, Session, collect, workspace};
use crate::storage::{self, Import};
use anyhow::Result;
use serde_json::json;
use std::{fs::{self, File}, io::Write};
use uuid::Uuid;

#[test]
fn post_invocation_and_stop_keep_workspace_and_product_boundaries() -> Result<()> {
    let root = tempfile::tempdir()?;
    let id = Uuid::new_v4().to_string();
    let mut db = storage::isolated()?;
    let key = storage::identity(&db, None)?;
    let input = json!({"workspacePaths":[root.path()]});
    let at = crate::now();
    // 保留桌面版两轮实际计数，运行时分配新的会话编号和工作目录。
    let steps = [
        json!({"type":"USER_INPUT","step_index":0,"status":"DONE","created_at":at}),
        json!({"type":"PLANNER_RESPONSE","step_index":1,"status":"DONE","created_at":at,
            "input_tokens":20644,"output_tokens":151,"cache_read_tokens":11600}),
        json!({"type":"USER_INPUT","step_index":2,"status":"DONE","created_at":at}),
        json!({"type":"PLANNER_RESPONSE","step_index":4,"status":"DONE","created_at":at,
            "input_tokens":711,"output_tokens":40,"cache_read_tokens":31973}),
    ];
    let mut encoded = Vec::new();
    for product in [DESKTOP, CLI] {
        let dir = root.path().join(product.folder);
        let folder = dir.join("brain").join(&id).join(".system_generated/logs");
        fs::create_dir_all(&folder)?;
        let session = Session { product, dir, id: &id, file: folder.join("transcript.jsonl") };
        let write = |offset: usize| -> Result<()> {
            let mut file = File::create(&session.file)?;
            for step in &steps[offset..] { writeln!(file, "{step}")?; }
            Ok(())
        };
        write(0)?;
        let live = collect(&db, &session, &input, "PostInvocation")?;
        assert_eq!(live.pulses.len(), 2);
        assert!(live.pulses[0]["projectKey"].is_null());
        let project = workspace(root.path().to_str().unwrap()).unwrap();
        assert_eq!(live.pulses[1]["projectKey"], project);
        assert_eq!(storage::insert(&mut db, &key, live, Import::Hook("PostInvocation"))?, 2);
        assert!(collect(&db, &session, &input, "PostInvocation")?.pulses.is_empty());

        let history = collect(&db, &session, &input, "Stop")?;
        assert_eq!(history.turns.len(), 2);
        assert!(history.turns[0]["projectKey"].is_null());
        assert_eq!(history.turns[1]["projectKey"], project);
        encoded.push(key.encode(&history.turns[1], false)?);
        assert_eq!(storage::insert(&mut db, &key, history, Import::Hook("Stop"))?, 2);
        write(2)?;
        let shorter = collect(&db, &session, &input, "PostInvocation")?;
        assert_eq!(shorter.pulses.len(), 1);
        assert_eq!(storage::insert(&mut db, &key, shorter, Import::Hook("PostInvocation"))?, 0);
        write(0)?;
        let replaced = collect(&db, &session, &input, "PostInvocation")?;
        assert_eq!(replaced.pulses.len(), 2);
        assert!(replaced.pulses[0]["projectKey"].is_null());
        assert_eq!(storage::insert(&mut db, &key, replaced, Import::Hook("PostInvocation"))?, 0);
        let counts = db.query_row("SELECT count(project),sum(input+output+cache) FROM turns WHERE harness=?",
            [product.harness], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
        assert_eq!(counts, (1, 65119));
    }
    for field in ["/sessionId", "/turnId", "/requests/0/requestId"] {
        assert_ne!(encoded[0].pointer(field), encoded[1].pointer(field));
    }
    assert!(!db.prepare("SELECT 1 FROM live")?.exists([])?);
    Ok(())
}

#[test]
fn malformed_transcript_preserves_read_position() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("transcript.jsonl");
    let id = Uuid::new_v4().to_string();
    let session = Session { product: DESKTOP, dir: root.path().to_owned(), id: &id, file };
    let db = storage::isolated()?;
    writeln!(File::create(&session.file)?, "{{")?;
    for event in ["PostInvocation", "Stop"] {
        let error = collect(&db, &session, &json!({}), event).err().unwrap();
        assert!(error.to_string().contains("transcript.jsonl"));
    }
    assert!(!db.prepare("SELECT 1 FROM agy_offsets")?.exists([])?);
    Ok(())
}
