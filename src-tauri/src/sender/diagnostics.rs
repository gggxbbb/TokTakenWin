use super::queue::Record;
use crate::{integration,profiles,resident,storage};
use anyhow::{ensure,Result};
use rusqlite::{Connection,params};
use serde_json::{Value,json};

pub(super) fn repair_queue(db:&Connection,name:Option<&str>)->Result<usize> {
    let mut requeued=0;
    for (kind,source) in [
        ("history","SELECT id,target,wire,payload,hook_event FROM eligible_history"),
        ("realtime","SELECT t.id,a.target,a.wire,t.payload,t.hook_event FROM live t
            JOIN access a ON a.project=t.project AND a.allowed=1 WHERE t.project_conflict=0
            AND t.ended BETWEEN unixepoch()-300 AND unixepoch()")
    ] {
        let mut q=db.prepare(&format!("SELECT t.id,t.wire,t.payload,r.target,t.hook_event FROM receipts r
            JOIN ({source}) t ON t.id=r.record AND t.target=r.target
            WHERE r.kind=?1 AND r.error IS NOT NULL AND (?2 IS NULL OR r.target=?2)"))?;
        let mut rows=q.query(params![kind,name])?;
        let mut valid=Vec::new();
        while let Some(row)=rows.next()? {
            let (record,_)=Record::load(row,kind=="realtime")?;
            valid.push((record.id,row.get::<_,String>(3)?));
        }
        for (id,target) in valid {
            requeued+=db.execute("DELETE FROM receipts WHERE target=? AND kind=? AND record=? AND error IS NOT NULL",
                params![target,kind,id])?;
        }
    }
    Ok(requeued)
}

pub fn diagnostics(name:Option<&str>,repair:bool)->Result<Value> {
    let _guard=if repair {Some(storage::gate()?)}else{None};
    let mut db=storage::open()?;
    let tx=db.transaction()?;
    let result:String=tx.query_row("PRAGMA quick_check",[],|row|row.get(0))?;
    ensure!(result=="ok","本地数据库未通过完整性检查");
    ensure!(!tx.prepare("PRAGMA foreign_key_check")?.exists([])?,"本地数据关联异常");
    if let Some(name)=name {ensure!(profiles::get(&tx,name)?.is_some(),"同步服务不存在");}
    let requeued=if repair {repair_queue(&tx,name)?}else{0};
    let failures:usize=tx.query_row("SELECT count(*) FROM receipts WHERE error IS NOT NULL
        AND (?1 IS NULL OR target=?1)",[name],|row|row.get(0))?;
    let unassigned:usize=tx.query_row("SELECT count(*) FROM turns WHERE project IS NULL",[],|row|row.get(0))?;
    let local:usize=tx.query_row("SELECT count(*) FROM turns WHERE local_only=1",[],|row|row.get(0))?;
    let targets=profiles::list(&tx)?.into_iter().filter(|t|name.is_none_or(|n|t["name"]==n)).collect::<Vec<_>>();
    tx.commit()?;
    let (hooks,errors,details)=integration::details(&db);
    Ok(json!({"database":result,"targets":targets,"failed":failures,"requeued":requeued,
        "unassigned":unassigned,"localOnly":local,"hooks":hooks,"hookErrors":errors,"hookDetails":details,
        "running":resident::running()?}))
}
