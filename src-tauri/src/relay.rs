use crate::{client::Profile,transport::{Ack,Failure}};
use anyhow::{Context,Result,anyhow,bail,ensure};
use futures_util::{SinkExt,TryStreamExt};
use reqwest_websocket::{WebSocket,RequestBuilderExt,Message};
use serde_json::{Value,json};
use std::time::{Duration,Instant};
use tokio::time::timeout;

// 每个设备独立复用一个上报连接，只有存在已授权数据时才建立连接。
#[derive(Default)]
pub struct Relay {
    link:Option<Link>,
}

struct Link {
    ws:WebSocket,
    seq:u64,
    last:Instant,
    history:governor::DefaultDirectRateLimiter,
}

impl Link {
    async fn connect(p:&Profile)->Result<Self> {
        let client=reqwest::Client::builder().redirect(reqwest::redirect::Policy::none())
            .http1_only().connect_timeout(Duration::from_secs(8)).build()?;
        let url=format!("wss://{}/api/v1/ws/ingest",p.host);
        let response=client.get(url).bearer_auth(&p.credential)
            .header("user-agent",concat!("TokTakenWin/",env!("CARGO_PKG_VERSION")))
            .header("x-toktaken-identity-version","2")
            .header("x-toktaken-client-version",env!("CARGO_PKG_VERSION"))
            .upgrade().send().await.context("连接 TokTaken WebSocket 失败")?;
        let status=response.status().as_u16();
        if status!=101 {
            return Err(Failure::http(status,response.headers()).into());
        }
        let ws=response.into_websocket().await.context("TokTaken WebSocket 握手失败")?;
        Ok(Self{ws,seq:0,last:Instant::now(),history:crate::sender::history_limiter()})
    }

    async fn read(&mut self)->Result<Value>{
        loop {
            match self.ws.try_next().await.context("读取 WebSocket 回执失败")? {
                Some(Message::Text(text))=>{
                    ensure!(text.len()<=2*1024*1024,"服务端回执过大");
                    let value:Value=serde_json::from_str(&text).context("服务端回执格式无效")?;
                    self.last=Instant::now();
                    return Ok(value)
                },
                Some(Message::Ping(bytes))=>self.ws.send(Message::Pong(bytes)).await?,
                Some(Message::Pong(_))=>continue,
                Some(Message::Binary(_))=>bail!("服务端返回了二进制消息"),
                _=>bail!("服务端已断开 WebSocket"),
            }
        }
    }

    async fn ping(&mut self)->Result<()> {
        let ts=chrono::Utc::now().timestamp_millis();
        self.ws.send(Message::Text(json!({"type":"ping","ts":ts}).to_string())).await?;
        let ack=self.read().await?;
        ensure!(ack["type"]=="pong" && ack["ts"]==ts,"连接探测回执无效");
        Ok(())
    }

    async fn deliver(&mut self,batches:&[&[Value]],live:bool,replies:&mut [Option<Ack>],
        authorize:impl Fn(usize)->Result<()>)->Result<()> {
        let first=self.seq+1;
        for (index,rows) in batches.iter().enumerate() {
            self.seq+=1;
            ensure!(!rows.is_empty() && (!live || rows.len()==1),"用量批次无效");
            let frame=if live {json!({"type":"realtime","seq":self.seq,"payload":rows[0]})}
                else{json!({"type":"turns","seq":self.seq,"turns":rows})};
            let text=serde_json::to_string(&frame)?;
            ensure!(text.len()<=2*1024*1024,"上报消息超过 2 MiB");
            if !live {
                self.history.until_ready().await;
            }
            authorize(index)?;
            self.ws.send(Message::Text(text)).await.context("WebSocket 发送失败")?;
        }
        for _ in batches {
            let msg=self.read().await?;
            let index=msg["seq"].as_u64().and_then(|seq|seq.checked_sub(first))
                .filter(|n|*n<batches.len() as u64).context("回执序号无效")? as usize;
            ensure!(replies[index].is_none(),"重复的回执序号");
            let rows=batches[index];
            let receipt=match msg["type"].as_str(){
                Some("turns_ack") if !live=>Profile::duplicates(rows,&msg["data"]).map(|n|(n,0)),
                Some("realtime_ack") if live=>{
                    let size=rows[0]["requests"].as_array().context("实时请求无效")?.len();
                    let accepted=msg["acceptedRequests"].as_u64().context("实时回执缺少请求数")?;
                    ensure!(accepted==size as u64,"实时回执请求数不一致");
                    Ok((0,0))
                },
                Some("turns_error"|"realtime_error"|"error")=>Err(match msg["code"].as_str(){
                    Some("E_RATE_LIMIT_EXCEEDED"|"E_TELEMETRY_RATE_LIMITED")=>{
                        Failure::response(429,msg["retryAfterMs"].as_u64().map(|ms|ms.div_ceil(1000))).into()
                    },
                    Some("E_CLIENT_UPGRADE_REQUIRED")=>Failure::response(426,None).into(),
                    Some("E_VALIDATION_ERROR")=>Failure::response(422,None).into(),
                    _ if msg["authFailure"]==true=>Failure::response(401,None).into(),
                    _=>anyhow!("服务端拒绝了用量上报")
                }),
                _=>bail!("回执与上报类型不匹配"),
            };
            replies[index]=Some(receipt);
        }
        Ok(())
    }
}

impl Relay {
    pub fn dispatch(&mut self,p:&Profile,batches:&[&[Value]],live:bool,
        authorize:impl Fn(usize)->Result<()>)->Vec<Ack>{
        let previous=self.link.take();
        let mut replies:Vec<Option<Ack>>=std::iter::repeat_with(||None).take(batches.len()).collect();
        let result=tauri::async_runtime::block_on(async {
            timeout(Duration::from_millis(p.timeout),async {
                authorize(0)?;
                let mut link=match previous {Some(link)=>link,None=>Link::connect(p).await?};
                if link.last.elapsed()>=Duration::from_secs(30) {link.ping().await?;}
                link.deliver(batches,live,&mut replies,authorize).await?;
                Ok::<_,anyhow::Error>(link)
            }).await.context("等待 WebSocket 回执超时")?
        });
        let failure=match result {
            Ok(link)=>{
                if replies.iter().all(|r|r.as_ref().is_some_and(Result::is_ok)) { self.link=Some(link); }
                Failure::local("缺少用量回执")
            }
            Err(err)=>Failure::classify(&err),
        };
        replies.into_iter().map(|r|r.unwrap_or_else(||Err(failure.into()))).collect()
    }
}

#[cfg(test)]
#[test]
#[ignore="使用实际 TokTaken 授权设备检查 WebSocket 连接"]
fn handshake()->Result<()> {
    let (profile,_)=Profile::legacy()?;
    tauri::async_runtime::block_on(async {
        timeout(Duration::from_secs(16),async {
            let mut link=Link::connect(&profile).await?;
            link.ping().await?;
            link.ping().await?;
            link.ws.close(reqwest_websocket::CloseCode::Normal,None).await?;
            Ok::<_,anyhow::Error>(())
        }).await?
    })
}
