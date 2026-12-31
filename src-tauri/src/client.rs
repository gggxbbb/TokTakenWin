use anyhow::{Context, Result, ensure};
use crate::transport::{Ack,Failure};
use flate2::{Compression,write::GzEncoder};
use std::io::Write;
use hmac::{Hmac, Mac};
use reqwest::blocking::Client;
use serde_json::{Value, json};
use sha2::Sha256;
use std::{collections::HashSet, fs, path::Path, ptr, time::Duration};
use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
use url::Url;

pub struct Profile {
    pub(crate) endpoint: String,
    pub host: String,
    pub(crate) credential: String,
    pub timeout: u64,
}

pub struct Identity(pub [u8; 32], HashSet<(String, String)>);

pub fn protect(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    let null = ptr::null();
    // DPAPI 的输入缓冲区在调用期间有效，输出由系统分配，复制完成后用 LocalFree 释放。
    unsafe {
        let ok = if encrypt {
            CryptProtectData(&input, null, ptr::null(), ptr::null(), ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, ptr::null_mut(), ptr::null(), ptr::null(), ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error()).context("Windows 无法访问设备密钥");
        }
        let data = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        Ok(data)
    }
}

fn wire_id(key: &[u8;32], domain: &str, parts: &[&str]) -> Result<String> {
    let mut mac=Hmac::<Sha256>::new_from_slice(key)?;
    mac.update(b"toktaken\0v2\0");
    mac.update(domain.as_bytes());
    for value in parts {
        ensure!(!value.is_empty() && value.len()<=4096 && !value.contains('\0'),"无效的记录标识");
        mac.update(&[0]);
        mac.update(value.as_bytes());
    }
    Ok(hex::encode(&mac.finalize().into_bytes()[..16]))
}

fn string<'a>(v: &'a Value, k:&str)->Result<&'a str>{
    v[k].as_str().map(str::trim).filter(|s|!s.is_empty()).with_context(|| format!("缺少字段 {k}"))
}

fn fields(src:&Value, keys:&[&str]) -> Value {
    let mut dst=json!({});
    for k in keys { if !src[*k].is_null() {dst[*k]=src[*k].clone()} }
    dst
}

pub fn project_key(path:&str)->Option<String>{
    use std::path::{Component,Prefix};
    let raw = path.strip_prefix(r"\\?\").unwrap_or(path);
    let folder = Path::new(raw);
    if !folder.is_absolute() || !matches!(folder.components().next(),
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_))) ||
        folder.components().any(|part| matches!(part,Component::ParentDir)) {
        return None;
    }
    // 精确匹配工作目录，父目录授权不会扩展到子目录或同名仓库。
    let normalized: std::path::PathBuf = folder.components().collect();
    normalized.to_str().map(str::to_owned)
}

impl Profile {
    pub fn legacy()->Result<(Self,Identity)>{
        let root=crate::home().join(".config/toktaken");
        let config:Value=serde_json::from_slice(&fs::read(root.join("config.json")).context("请先配置 TokTaken V2 设备")?)?;
        let enabled:Vec<_>=config["upstreams"].as_array().context("缺少 TokTaken V2 配置")?.iter().filter(|x|x["enabled"]!=false).collect();
        ensure!(enabled.len()==1,"需要且仅支持一个启用的上报地址");
        let profile=enabled[0];
        let id=string(profile,"localId")?;
        ensure!(id.len()==32 && id.bytes().all(|c|c.is_ascii_hexdigit()),"本地配置标识无效");
        let endpoint=string(profile,"apiUrl")?.trim_end_matches('/').to_owned();
        let credential=string(profile,"deviceKey")?.to_owned();
        let path=root.join("privacy").join(id).join("mask.key");
        let meta=fs::symlink_metadata(&path).context("未找到本地隐私密钥")?;
        ensure!(meta.is_file() && meta.len()==32,"隐私密钥格式有误");
        let key:[u8;32]=fs::read(path)?.try_into().map_err(|_|anyhow::anyhow!("本地密钥长度异常"))?;
        Ok((Self::new(endpoint,credential)?, Identity::new(key)))
    }

    pub fn new(endpoint:String,credential:String)->Result<Self>{
        let endpoint=endpoint.trim().trim_end_matches('/').to_owned();
        let url=Url::parse(&endpoint)?;
        ensure!(url.scheme()=="https" && url.username().is_empty() && url.password().is_none()
            && url.query().is_none() && url.fragment().is_none() && url.path()=="/",
            "请输入 HTTPS 服务根地址");
        ensure!(!credential.is_empty() && credential.bytes().all(|c|c.is_ascii_graphic()),"设备密钥格式无效");
        let host=url.origin().ascii_serialization().trim_start_matches("https://").to_owned();
        Ok(Self{endpoint,host,credential,timeout:30000})
    }

    pub fn pack(&self)->Result<Vec<u8>>{
        protect(&serde_json::to_vec(&(&self.endpoint,&self.credential))?,true)
    }

    pub fn unpack(data:&[u8])->Result<Self>{
        let (endpoint,credential)=serde_json::from_slice(&protect(data,false)?)?;
        Self::new(endpoint,credential)
    }
}

impl Identity {
    pub fn new(key: [u8; 32]) -> Self { Self(key, HashSet::new()) }

    pub fn load(db: &rusqlite::Connection, key: [u8; 32]) -> Result<Self> {
        let legacy = db.prepare("SELECT id,harness FROM agy_legacy")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        Ok(Self(key, legacy))
    }

    // 已有会话沿用服务端见过的标识。新会话把产品来源纳入匿名标识的输入。
    fn namespace<'a>(&self, src: &'a Value) -> Result<Option<&'a str>> {
        let name = string(src,"harness")?;
        if !matches!(name,"antigravity-app" | "antigravity-cli") { return Ok(None); }
        let sid = wire_id(&self.0,"session",&[string(src,"sessionId")?])?;
        Ok((!self.1.contains(&(sid,name.to_owned()))).then_some(name))
    }

    fn scoped(&self, source: Option<&str>, kind: &str, raw: &str) -> Result<String> {
        match source {
            Some(product) => wire_id(&self.0,kind,&[product,raw]),
            None => wire_id(&self.0,kind,&[raw]),
        }
    }

    pub fn turn_id(&self,turn:&Value) -> Result<String> {
        self.scoped(self.namespace(turn)?,"turn",string(turn,"turnId")?)
    }
    // 只序列化协议字段，原始会话标识、项目路径和对话文本不会进入队列。
    pub fn encode(&self,src:&Value,live:bool)->Result<Value>{
        let session=string(src,"sessionId")?;
        let source = self.namespace(src)?;
        let mut result=json!({"identityVersion":2,"harness":string(src,"harness")?});
        if !live {
            result["sessionId"]=self.scoped(source,"session",session)?.into();
            result["turnId"]=self.scoped(source,"turn",string(src,"turnId")?)?.into();
            if let Some(parent)=src["parentTurnId"].as_str().filter(|s|!s.is_empty()) {
                result["parentTurnId"]=self.scoped(source,"turn",parent)?.into();
            }
            for name in ["harnessVersion","status","startedAt","endedAt","durationMs","durationSource"]{
                if !src[name].is_null(){result[name]=src[name].clone()}
            }
            string(src,"endedAt")?;
        }
        let mut requests=Vec::new();
        let mut unique=HashSet::new();
        for req in src["requests"].as_array().context("缺少请求用量")? {
            let raw = string(req,"requestId")?;
            let prior = wire_id(&self.0,"request",&[session,raw])?;
            let id = match source {
                Some(product) if !self.1.contains(&(prior.clone(),product.to_owned())) =>
                    wire_id(&self.0,"request",&[product,session,raw])?,
                _ => prior,
            };
            if !unique.insert(id.clone()){continue}
            let mut item=if live{
                fields(req,&["model","inputTokens","outputTokens","cacheReadTokens","cacheWriteTokens","occurredAt"])
            }else{
                let mut item=fields(req,&["sequence","model","provider","type","status","reasoningEffort","startedAt","ttftMs","durationMs","streaming","stopReason"]);
                item["usage"]=fields(&req["usage"],&["inputTokens","outputTokens","cacheReadTokens","cacheWriteTokens","reasoningTokens","cacheWriteTiers"]);
                item
            };
            item["requestId"]=id.into();
            requests.push(item);
        }
        ensure!(!requests.is_empty(),"没有可上报的用量");
        result["requests"]=Value::Array(requests);
        Ok(result)
    }
}

impl Profile {
    pub fn http()->Result<Client>{
        Ok(Client::builder().timeout(Duration::from_secs(30)).connect_timeout(Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::none()).user_agent(concat!("TokTakenWin/",env!("CARGO_PKG_VERSION"))).build()?)
    }
    pub fn health(&self)->Result<u16>{
        let response=Self::http()?.get(format!("{}/api/v1/health",self.endpoint))
            .timeout(Duration::from_millis(self.timeout.min(10000))).send()?;
        ensure!(response.status().is_success(),"HTTP {}",response.status().as_u16());
        Ok(response.status().as_u16())
    }
    pub fn post(&self,http:&Client,rows:&[Value],live:bool,authorize:impl FnOnce()->Result<()>)->Ack {
        ensure!(!rows.is_empty() && rows.iter().all(|r|r["projectId"].as_str()
            .is_some_and(|p|p.len()==32 && p.bytes().all(|b|b.is_ascii_hexdigit()))),"缺少随机项目编号");
        let route=if live {"realtime"}else{"turns/batch"};
        let body=if live { rows[0].clone() }else{ json!({"turns":rows}) };
        let mut request=http.post(format!("{}/api/v1/ingest/{route}",self.endpoint))
            .timeout(Duration::from_millis(self.timeout))
            .bearer_auth(&self.credential)
            .header("x-toktaken-identity-version","2")
            .header("x-toktaken-client-version",env!("CARGO_PKG_VERSION"))
            .header("content-type","application/json");
        let mut bytes=serde_json::to_vec(&body)?;
        if bytes.len()>16*1024 {
            let mut encoder=GzEncoder::new(Vec::new(),Compression::fast());
            encoder.write_all(&bytes)?;
            bytes=encoder.finish()?;
            request=request.header("content-encoding","gzip");
        }
        let request=request.body(bytes).build()?;
        authorize()?;
        let response=http.execute(request).context("无法连接 TokTaken 服务")?;
        let status=response.status().as_u16();
        if !response.status().is_success() || (live && status!=204) {
            return Err(Failure::http(status,response.headers()).into());
        }
        if live {
            return Ok((0,status));
        }
        let ack:Value=response.json()?;
        Ok((Self::duplicates(rows,&ack["data"])?,status))
    }
    pub fn duplicates(rows:&[Value],data:&Value)->Result<usize>{
        let receipts=data["results"].as_array().context("缺少服务端确认记录")?;
        ensure!(receipts.len()==rows.len() && data["totalTurns"]==rows.len(),"回执数量不一致");
        let mut duplicates=0;
        for (src,received) in rows.iter().zip(receipts){
            ensure!(src["sessionId"]==received["sessionId"] && src["turnId"]==received["turnId"],"回执标识不一致");
            duplicates+=usize::from(received["duplicate"].as_bool().context("缺少去重结果")?);
        }
        ensure!(data["acceptedTurns"]==rows.len()-duplicates && data["duplicateTurns"]==duplicates,"服务端计数不一致");
        Ok(duplicates)
    }
}
