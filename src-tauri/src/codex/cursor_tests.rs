use crate::{codex,storage::{self,Import}};
use anyhow::Result;
use serde_json::json;
use std::{fs::File,io::Write};
use uuid::Uuid;

#[test]
fn append_truncate_and_recover()->Result<()> {
    let dir=tempfile::tempdir()?;
    let session=Uuid::new_v4().to_string();
    let turn=Uuid::new_v4().to_string();
    let path=dir.path().join(format!("rollout-{session}.jsonl"));
    let input=json!({"session_id":session,"turn_id":turn,"transcript_path":path});
    let mut db=storage::isolated()?;
    let key=storage::identity(&db,None)?;
    let mut file=File::create(&path)?;
    // 只保留实际记录中的计数字段，目录和编号在测试运行时创建。
    writeln!(file,"{}",json!({"type":"session_meta","payload":{"id":session,"cwd":dir.path()}}))?;
    let request=|input:u64,read:u64,output:u64|json!({
        "type":"token_usage_record","timestamp":crate::now(),
        "payload":{"turn_id":turn,"thread_id":session,"response_id":Uuid::new_v4().to_string(),
            "usage":{"input_tokens":input,"cached_input_tokens":read,"output_tokens":output,
                "total_tokens":input+output}}
    });
    writeln!(file,"{}",request(23786,11904,387))?;
    let prefix=file.metadata()?.len();
    let second=serde_json::to_vec(&request(27593,23783,479))?;
    file.write_all(&second[..second.len()-1])?;
    let get=|db:&rusqlite::Connection|codex::collect(db,&input,"PostToolUse");
    let offset=|db:&rusqlite::Connection|db.query_row("SELECT position FROM codex_offsets",[],|r|r.get::<_,u64>(0));
    let first=get(&db)?;
    let older=get(&db)?;
    assert_eq!(first.pulses[0]["requests"].as_array().unwrap().len(),1);
    storage::insert(&mut db,&key,first,Import::Hook("PostToolUse"))?;
    assert_eq!(offset(&db)?,prefix);
    file.write_all(&second[second.len()-1..])?;
    writeln!(file)?;
    let next=get(&db)?;
    assert_eq!(next.pulses[0]["requests"].as_array().unwrap().len(),1);
    storage::insert(&mut db,&key,next,Import::Hook("PostToolUse"))?;
    storage::insert(&mut db,&key,older,Import::Hook("PostToolUse"))?;
    assert_eq!(offset(&db)?,file.metadata()?.len());
    assert!(get(&db)?.pulses.is_empty());
    let stop=codex::collect(&db,&input,"Stop")?;
    storage::insert(&mut db,&key,stop,Import::Hook("Stop"))?;
    assert_eq!(db.query_row("SELECT input+output+cache FROM turns",[],|r|r.get::<_,i64>(0))?,52245);
    assert!(!db.prepare("SELECT 1 FROM live")?.exists([])?);
    file.set_len(prefix)?;
    let truncated=get(&db)?;
    assert_eq!(storage::insert(&mut db,&key,truncated,Import::Hook("PostToolUse"))?,0);
    assert_eq!(offset(&db)?,prefix);
    Ok(())
}

#[test]
fn invalid_complete_line_keeps_position()->Result<()> {
    let mut transcript=tempfile::NamedTempFile::new()?;
    let db=storage::isolated()?;
    writeln!(transcript,"{{")?;
    assert!(super::collect(&db,transcript.path(),&serde_json::Value::Null,"Stop").is_err());
    assert!(!db.prepare("SELECT 1 FROM codex_offsets")?.exists([])?);
    Ok(())
}
