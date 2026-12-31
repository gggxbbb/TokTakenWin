use crate::{client::Profile,integration,profiles,relay::Relay,storage,transport::Ack};
use anyhow::{Context,Result,ensure};
use reqwest::blocking::Client;
use rusqlite::{Connection,params};
use std::{collections::HashMap,fs::{OpenOptions,TryLockError},num::NonZeroU32,
    sync::mpsc::{self,SyncSender,TrySendError},thread,time::Duration};

mod diagnostics;
mod queue;
mod receipts;
#[cfg(test)]
mod privacy_tests;
#[cfg(test)]
mod tests;
pub use diagnostics::diagnostics;

const PARALLEL:usize=4;

pub fn history_limiter()->governor::DefaultDirectRateLimiter {
    let quota=governor::Quota::per_second(NonZeroU32::new(5).unwrap())
        .allow_burst(NonZeroU32::new(12).unwrap());
    governor::RateLimiter::direct(quota)
}

#[derive(Clone)]
struct Destination {
    name:String,
    binding:String,
}

impl Destination {
    fn list(db:&Connection,name:Option<&str>)->Result<Vec<Self>> {
        let mut stmt=db.prepare("SELECT name,binding FROM targets WHERE enabled=1
            AND (SELECT paused FROM options)=0 AND (?1 IS NULL OR name=?1) ORDER BY name")?;
        let result=stmt.query_map([name],|row|Ok(Self{name:row.get(0)?,binding:row.get(1)?}))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ensure!(name.is_none() || !result.is_empty(),"指定服务不存在、已停用或同步已暂停");
        Ok(result)
    }

    fn active(&self,db:&Connection)->Result<bool> {
        Ok(db.prepare_cached("SELECT 1 FROM targets WHERE name=? AND binding=? AND enabled=1
            AND retry_at<=unixepoch() AND (SELECT paused FROM options)=0")?
            .exists(params![self.name,self.binding])?)
    }

    fn backoff(&self,db:&Connection)->Result<u64> {
        Ok(db.query_row("SELECT coalesce(max(retry_at-unixepoch()),0) FROM targets
            WHERE name=? AND binding=? AND retry_at>unixepoch()",params![self.name,self.binding],|r|r.get(0))?)
    }
}

#[derive(Clone,Copy)]
struct Delivery<'a> {
    ids:Option<&'a [String]>,
    release:Option<&'a str>,
    replay:bool,
    parallel:usize,
    limit:usize,
    automatic:bool,
}

impl Default for Delivery<'_> {
    fn default()->Self {
        Self{ids:None,release:None,replay:false,parallel:PARALLEL,limit:usize::MAX,automatic:true}
    }
}

fn http_dispatch(device:&Profile,http:&Client,dest:&Destination,live:bool,batches:&[queue::Batch],
    history:&governor::DefaultDirectRateLimiter)->Vec<Ack> {
    thread::scope(|scope| {
        let jobs=batches.iter().map(|batch|scope.spawn(move||{
            if !live {tauri::async_runtime::block_on(history.until_ready());}
            device.post(http,&batch.bodies,live,||queue::authorize(&storage::open()?,dest,batch,live))
        })).collect::<Vec<_>>();
        jobs.into_iter().map(|job|job.join().unwrap_or_else(|_|Err(anyhow::anyhow!("上报线程意外终止")))).collect()
    })
}

fn deliver(dest:&Destination,settings:Delivery<'_>,mut relay:Option<&mut Relay>)->Result<usize> {
    let db=storage::open()?;
    ensure!(queue::valid_id(&dest.binding),"服务绑定无效");
    let singleton=OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(integration::root().join(format!("sender-{}.lock",dest.binding)))?;
    match singleton.try_lock() {
        Ok(())=>{}
        Err(TryLockError::WouldBlock) if settings.automatic=>return Ok(0),
        Err(TryLockError::WouldBlock)=>singleton.lock()?,
        Err(TryLockError::Error(e))=>return Err(e.into()),
    }
    let delay=dest.backoff(&db)?;
    if delay>0 {
        ensure!(settings.automatic,"服务端限制了上报频率，{delay} 秒后重试");
        return Ok(0);
    }
    let device={
        let _guard=storage::gate()?;
        ensure!(dest.active(&db)?,"设备或权限已经变更");
        queue::scope(&db,dest,settings)?;
        profiles::get(&db,&dest.name)?.context("设备已断开")?
    };
    let mut sent=0;
    let mut http=None;
    let history=history_limiter();
    while sent<settings.limit && dest.active(&db)? {
        let limited=settings.ids.is_some();
        let available=settings.limit-sent;
        let mut batches=if limited {Vec::new()} else {queue::live_batches(&db,&dest.name,available)?};
        let live=!batches.is_empty();
        if !live {
            batches=queue::history_batches(&db,&dest.name,limited,available,settings.parallel)?;
        }
        if batches.is_empty() {break}
        let replies=if let Some(link)=relay.as_deref_mut()
            && batches.iter().all(|b|b.bytes<=queue::HISTORY_BYTES) {
            let rows=batches.iter().map(|b|b.bodies.as_slice()).collect::<Vec<_>>();
            link.dispatch(&device,&rows,live,|index|queue::authorize(&db,dest,&batches[index],live))
        } else {
            if http.is_none() {http=Some(Profile::http()?);}
            http_dispatch(&device,http.as_ref().context("无法初始化网络客户端")?,dest,live,&batches,&history)
        };
        sent+=receipts::acknowledge(&db,dest,live,&batches,replies)?;
    }
    Ok(sent)
}

fn transmit(name:Option<&str>,settings:Delivery<'_>)->Result<usize> {
    let destinations=Destination::list(&storage::open()?,name)?;
    let mut sent=0;
    let mut errors=Vec::new();
    if settings.limit==usize::MAX {
        thread::scope(|scope| {
            let jobs=destinations.iter().map(|dest|(dest,scope.spawn(move||deliver(dest,settings,None))))
                .collect::<Vec<_>>();
            for (dest,job) in jobs {
                match job.join().unwrap_or_else(|_|Err(anyhow::anyhow!("上报线程意外终止"))) {
                    Ok(count)=>sent+=count,
                    Err(err)=>errors.push(format!("{} · {err}",dest.name)),
                }
            }
        });
    } else {
        // 命令行的发送上限由本次操作的所有服务共享。
        for dest in destinations {
            if sent>=settings.limit {break}
            match deliver(&dest,Delivery{limit:settings.limit-sent,..settings},None) {
                Ok(count)=>sent+=count,
                Err(err)=>errors.push(format!("{} · {err}",dest.name)),
            }
        }
    }
    ensure!(errors.is_empty(),"{}",errors.join("，"));
    Ok(sent)
}

pub fn send(name:Option<&str>,ids:Option<&[String]>,replay:bool,limit:Option<usize>,
    parallel:Option<usize>,release:Option<&str>)->Result<usize> {
    ensure!(release.is_none() || name.is_some(),"请指定同步服务");
    transmit(name,Delivery{ids,release,replay,parallel:parallel.unwrap_or(PARALLEL),
        limit:limit.unwrap_or(usize::MAX),automatic:false})
}

pub fn drain()->Result<()> {transmit(None,Delivery::default()).map(|_|())}

#[derive(Default)]
pub struct Workers(HashMap<String,SyncSender<()>>);

fn start(dest:Destination)->Result<SyncSender<()>> {
    let (tx,rx)=mpsc::sync_channel(1);
    thread::Builder::new().name("TokTakenWin delivery".into()).spawn(move||{
        let mut relay=Relay::default();
        while rx.recv().is_ok() {
            loop {
                if let Err(error)=deliver(&dest,Delivery::default(),Some(&mut relay)) {
                    eprintln!("{} · {error:#}",dest.name);
                }
                match storage::open().and_then(|db|dest.backoff(&db)) {
                    Ok(0)=>break,
                    Ok(delay)=>match rx.recv_timeout(Duration::from_secs(delay)) {
                        Err(mpsc::RecvTimeoutError::Disconnected)=>return,
                        Ok(())|Err(mpsc::RecvTimeoutError::Timeout)=>{}
                    },
                    Err(error)=>{eprintln!("{error:#}");break}
                }
            }
        }
    })?;
    Ok(tx)
}

pub fn background(workers:&mut Workers)->Result<()> {
    let db=storage::open()?;
    let mut targets=Destination::list(&db,None)?;
    let allowed=db.prepare("SELECT DISTINCT target FROM access WHERE allowed=1")?
        .query_map([],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<std::collections::HashSet<_>>>()?;
    targets.retain(|dest|allowed.contains(&dest.name));
    workers.0.retain(|key,_|targets.iter().any(|dest|&dest.binding==key));
    for dest in targets {
        if let Some(worker)=workers.0.get(&dest.binding) {
            match worker.try_send(()) {
                Ok(())|Err(TrySendError::Full(_))=>continue,
                Err(TrySendError::Disconnected(_))=>{}
            }
        }
        let worker=start(dest.clone())?;
        worker.send(())?;
        workers.0.insert(dest.binding,worker);
    }
    Ok(())
}
