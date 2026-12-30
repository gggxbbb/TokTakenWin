use super::{file_session,scan_file};
use crate::{integration,storage,usage};
use anyhow::{Context,Result,ensure};
use rusqlite::{Connection,OpenFlags};
use serde_json::Value;
use std::{collections::{HashMap,HashSet},env};

#[test]
#[ignore="使用已索引的实际 Codex 子会话目录和同一 Windows 用户的本地数据库"]
fn nested_history_matches_storage()->Result<()> {
    let roots=env::var_os("TOKTAKENWIN_SESSION_DIRS").context("需要指定会话目录")?;
    let db=Connection::open_with_flags(integration::root().join("usage.sqlite"),OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let identity=storage::identity(&db,None)?;
    let mut matched=0;
    let mut sessions=0;
    let mut subtotal=0;
    for root in env::split_paths(&roots) {
        for file in usage::files(&root,0,".jsonl")? {
            let id=file_session(&file);
            let mut headers=HashSet::new();
            let mut expected=HashMap::new();
            let mut finished=HashSet::new();
            usage::json_lines(&file,|_,line|{
                let p=&line["payload"];
                if line["type"]=="session_meta" && let Some(session)=p["id"].as_str(){
                    headers.insert(session.to_owned());
                }
                if line["type"]=="event_msg" && matches!(p["type"].as_str(),Some("task_complete"|"turn_aborted")) {
                    finished.insert(p["turn_id"].as_str().unwrap_or_default().to_owned());
                }
                if line["type"]=="token_usage_record" && p["thread_id"]==id
                    && let (Some(response),Some(turn),Some(n))=(p["response_id"].as_str(),p["turn_id"].as_str(),
                        p["usage"]["total_tokens"].as_u64()) {
                    expected.insert(format!("{id}:{response}"),(turn.to_owned(),n));
                }
            })?;
            if headers.len()<2 || expected.is_empty(){continue}
            sessions+=1;
            expected.retain(|_,(turn,_)|finished.contains(turn));
            for turn in scan_file(&file)?.turns {
                let encoded=identity.encode(&turn,false)?;
                let payload:String=db.query_row("SELECT payload FROM turns WHERE id=?",
                    [identity.turn_id(&turn)?],|r|r.get(0)).context("已结束的子会话缺少入库回合")?;
                let stored:Value=serde_json::from_str(&payload)?;
                let requests=stored["requests"].as_array().context("入库记录缺少请求")?;
                ensure!(requests.len()==encoded["requests"].as_array().context("请求格式无效")?.len(),
                    "子会话入库请求数量不一致");
                for (i,req) in requests.iter().enumerate(){
                    ensure!(req["requestId"]==encoded["requests"][i]["requestId"],"入库请求编号不一致");
                    let raw_id=turn["requests"][i]["requestId"].as_str().context("原始请求编号缺失")?;
                    let (_,tokens)=expected.remove(raw_id).context("重复或继承的请求被计入用量")?;
                    let n=["inputTokens","outputTokens","cacheReadTokens","cacheWriteTokens"].iter()
                        .map(|field|usage::count(&req["usage"][field])).sum::<u64>();
                    ensure!(n==tokens,"入库请求用量与 Codex 记录不符");
                    matched+=1;
                    subtotal+=n;
                }
            }
            ensure!(expected.is_empty(),"子会话存在漏计的请求");
        }
    }
    ensure!(sessions>0 && matched>0,"需要有嵌套会话头的真实记录");
    println!("{sessions} 个子会话，{matched} 次请求，{subtotal} Token");
    Ok(())
}
