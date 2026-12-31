use super::{Destination,queue::Batch};
use crate::{storage,transport::{Ack,Failure}};
use anyhow::{Result,ensure};
use rusqlite::{Connection,params};

fn store(db:&Connection,dest:&Destination,batch:&Batch,live:bool,duplicates:usize,status:u16,
    failure:Option<Failure>)->Result<()> {
    let tx=db.unchecked_transaction()?;
    let kind=if live {"realtime"}else{"history"};
    let error=failure.map(|f|f.message);
    let permanent=matches!(status,400|413|422);
    if error.is_none() || permanent {
        let table=if live {"live"} else {"turns"};
        let mut update=tx.prepare_cached(&format!(
            "INSERT INTO receipts(target,kind,record,status,error)
             SELECT a.target,?2,t.id,?3,?4 FROM {table} t JOIN access a ON a.project=t.project
             JOIN targets d ON d.name=a.target AND d.binding=?8
             WHERE a.target=?1 AND t.id=?5 AND a.wire=?6 AND
                (t.payload=?7 OR (?2='history' AND ?4 IS NULL))
             ON CONFLICT(target,kind,record) DO UPDATE SET status=excluded.status,
                error=excluded.error,at=unixepoch() WHERE receipts.error IS NOT NULL OR excluded.error IS NULL"
        ))?;
        let mut retire=tx.prepare_cached("DELETE FROM sync_scope WHERE id=?")?;
        for row in &batch.records {
            update.execute(params![dest.name,kind,status,error,row.id,row.project,row.payload,dest.binding])?;
            if !live {retire.execute([&row.id])?;}
        }
    }
    if let Some(delay)=failure.and_then(|f|f.retry) {
        tx.execute("UPDATE targets SET retry_at=max(retry_at,unixepoch()+?)
            WHERE name=? AND binding=?",params![delay,dest.name,dest.binding])?;
    }
    storage::log_delivery(&tx,Some(&dest.name),kind,batch.records.len(),duplicates,status,error,
        batch.records.iter().map(|r|&r.origin))?;
    tx.commit()?;
    Ok(())
}

pub(super) fn acknowledge(db:&Connection,dest:&Destination,live:bool,batches:&[Batch],replies:Vec<Ack>)->Result<usize> {
    ensure!(replies.len()==batches.len(),"回执批次与请求数不一致");
    let mut confirmed=0;
    let mut reasons=std::collections::BTreeSet::new();
    for (batch,result) in batches.iter().zip(replies) {
        match result {
            Ok((duplicates,status))=>{
                store(db,dest,batch,live,duplicates,status,None)?;
                confirmed+=batch.records.len();
            }
            Err(error)=>{
                let failure=Failure::classify(&error);
                store(db,dest,batch,live,0,failure.status,Some(failure))?;
                reasons.insert(failure.message);
            }
        }
    }
    ensure!(reasons.is_empty(),"{}",reasons.into_iter().collect::<Vec<_>>().join("，"));
    Ok(confirmed)
}
