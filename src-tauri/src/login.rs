use crate::{client::Profile, storage};
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, Utc};
use reqwest::blocking::Client;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    ptr,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use url::Url;
use uuid::Uuid;
use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

const MIN_INTERVAL: Duration = Duration::from_secs(5);
const MAX_LIFETIME: Duration = Duration::from_secs(600);
const EXPIRED: &str = "授权链接已过期，请重新登录";
const ENDED: &str = "本次登录已结束";

struct Challenge {
    client: Client,
    origin: String,
    token: String,
    verifier: String,
}

struct Session {
    id: String,
    challenge: Arc<Challenge>,
    deadline: Instant,
    next: Instant,
    polling: bool,
}

// 前端仅持有本机生成的会话编号。授权材料不写入日志和持久化状态。
static CURRENT: Mutex<Option<Session>> = Mutex::new(None);

fn current() -> Result<MutexGuard<'static, Option<Session>>> {
    CURRENT.lock().map_err(|_| anyhow!("无法访问登录状态"))
}

#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Created {
    session_token: String,
    poll_token: String,
    authorize_path: String,
    authorize_url: String,
    expires_at: DateTime<Utc>,
    poll_interval_ms: u64,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "lowercase", rename_all_fields = "camelCase")]
enum Status {
    Pending { expires_at: DateTime<Utc>, poll_interval_ms: u64 },
    Approved { device_key: String },
    Denied,
    Expired,
    Exchanged,
}

enum Reply<T> {
    Received(T),
    Retry(Duration),
}

fn delay(millis: u64) -> Duration {
    Duration::from_millis(millis).clamp(MIN_INTERVAL, MAX_LIFETIME)
}

fn deadline(expires: DateTime<Utc>) -> Result<Instant> {
    let left = (expires - Utc::now()).to_std().map_err(|_| anyhow!(EXPIRED))?;
    ensure!(!left.is_zero(), EXPIRED);
    Ok(Instant::now() + left.min(MAX_LIFETIME))
}

fn error_message(code: &str) -> &'static str {
    match code {
        "E_DEVICE_AUTH_SESSION_NOT_FOUND" => "找不到授权会话，请重新登录",
        "E_DEVICE_AUTH_SESSION_EXPIRED" | "E_DEVICE_AUTH_CODE_EXPIRED" => EXPIRED,
        "E_DEVICE_AUTH_SESSION_DENIED" => "已拒绝设备授权",
        "E_DEVICE_AUTH_SESSION_ALREADY_EXCHANGED" => "此授权链接已使用",
        "E_DEVICE_AUTH_TOO_MANY_ATTEMPTS" => "授权尝试次数过多，请重新登录",
        "E_DEVICE_AUTH_CODE_INVALID" => "设备授权校验失败",
        _ => "TokTaken 未接受本次登录请求",
    }
}

fn request<T: DeserializeOwned>(client: &Client, url: String, payload: Value) -> Result<Reply<T>> {
    let response = match client.post(url)
        .header("x-toktaken-client-version", env!("CARGO_PKG_VERSION"))
        .timeout(Duration::from_secs(10))
        .json(&payload)
        .send()
    {
        Ok(response) => response,
        Err(e) if e.is_connect() || e.is_timeout() => return Ok(Reply::Retry(MIN_INTERVAL)),
        Err(_) => bail!("无法向 TokTaken 发送登录请求"),
    };
    let status = response.status();
    if status.is_server_error() || status.as_u16() == 429 {
        let wait = response.headers().get("retry-after").and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok()).unwrap_or(5);
        return Ok(Reply::Retry(Duration::from_secs(wait).clamp(MIN_INTERVAL, MAX_LIFETIME)));
    }
    // 服务端的错误说明和反序列化错误可能含有凭据，只向界面提供固定信息。
    let body = response.take(64 * 1024);
    if !status.is_success() {
        let error: Value = serde_json::from_reader(body)
            .map_err(|_| anyhow!("登录服务返回 HTTP {}", status.as_u16()))?;
        let code = error["error"]["code"].as_str().unwrap_or_default();
        bail!("{}（HTTP {}）", error_message(code), status.as_u16());
    }
    let envelope: Envelope<T> = serde_json::from_reader(body)
        .map_err(|_| anyhow!("TokTaken 登录响应格式无效"))?;
    Ok(Reply::Received(envelope.data))
}

fn approval_url(origin: &str, data: &Created) -> Result<Url> {
    ensure!((16..=96).contains(&data.session_token.len())
        && data.session_token.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "授权链接的会话标识无效");
    let path = format!("/authorize/device/{}", data.session_token);
    let url = Url::parse(&data.authorize_url).map_err(|_| anyhow!("授权链接格式无效"))?;
    ensure!(url.origin().ascii_serialization() == origin && url.username().is_empty()
        && url.password().is_none() && url.query().is_none() && url.fragment().is_none()
        && data.authorize_path == path && url.path() == path, "授权页面与所选服务器或会话不匹配");

    Ok(url)
}

fn open_in_browser(url:&Url)->Result<()> {
    let verb: Vec<u16> = "open\0".encode_utf16().collect();
    let target: Vec<u16> = url.as_str().encode_utf16().chain([0]).collect();
    // 两个以零结尾的缓冲区在系统调用期间有效。传递经验证的网址，不经过命令解释器。
    let result = unsafe {
        ShellExecuteW(ptr::null_mut(), verb.as_ptr(), target.as_ptr(), ptr::null(), ptr::null(), SW_SHOWNORMAL)
    };
    ensure!((result as isize) > 32, "无法打开系统默认浏览器，请检查浏览器设置");
    Ok(())
}

fn create(endpoint:String)->Result<(String,Url)> {
    let root = Url::parse(endpoint.trim()).map_err(|_| anyhow!("请输入 HTTPS 服务根地址"))?;
    ensure!(root.scheme() == "https" && root.host().is_some() && root.path() == "/"
        && root.username().is_empty() && root.password().is_none()
        && root.query().is_none() && root.fragment().is_none(), "请输入 HTTPS 服务根地址");
    let origin = root.origin().ascii_serialization();
    let mut slot = current()?;
    ensure!(storage::device(&storage::open()?)?.is_none(), "请先断开当前设备");
    *slot = None;
    let client = Profile::http().map_err(|_| anyhow!("无法初始化登录服务"))?;
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|_| anyhow!("无法生成设备验证值"))?;
    let verifier = URL_SAFE_NO_PAD.encode(random);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let payload = json!({
        "suggestedName": "Windows",
        "suggestedKind": "desktop",
        "codeChallenge": challenge,
        "clientName": concat!("TokTakenWin/", env!("CARGO_PKG_VERSION")),
    });
    let reply = request::<Created>(&client, format!("{origin}/api/v1/device-auth/sessions"), payload)?;
    let Reply::Received(created) = reply else {
        bail!("暂时无法连接登录服务，请稍后重试");
    };
    ensure!((20..=128).contains(&created.poll_token.len())
        && created.poll_token.starts_with("tt_poll_"), "登录会话响应无效");
    let expires = deadline(created.expires_at)?;
    let url=approval_url(&origin,&created)?;
    let id = Uuid::new_v4().simple().to_string();
    *slot = Some(Session {
        id: id.clone(),
        challenge: Arc::new(Challenge { client, origin, verifier, token: created.poll_token }),
        deadline: expires,
        next: Instant::now() + delay(created.poll_interval_ms),
        polling: false,
    });
    Ok((id,url))
}

pub fn start(endpoint:String)->Result<Value> {
    let (id,url)=create(endpoint)?;
    if let Err(error)=open_in_browser(&url) {
        cancel(id)?;
        return Err(error);
    }
    Ok(json!({"id":id}))
}

pub fn poll(id: String) -> Result<bool> {
    let started = Instant::now();
    let challenge = {
        let mut slot = current()?;
        let session = slot.as_mut().filter(|s| s.id == id).context(ENDED)?;
        if started >= session.deadline {
            *slot = None;
            bail!(EXPIRED);
        }
        if session.polling || started < session.next {
            return Ok(false);
        }
        session.polling = true;
        session.challenge.clone()
    };
    let reply = request::<Status>(
        &challenge.client,
        format!("{}/api/v1/device-auth/poll", challenge.origin),
        json!({"pollToken": challenge.token, "codeVerifier": challenge.verifier}),
    );
    // 网络请求期间允许取消或切换登录，过时的回执无权配置本机设备。
    let mut slot = current()?;
    ensure!(slot.as_ref().is_some_and(|s| s.id == id), ENDED);
    let mut session = slot.take().context(ENDED)?;
    session.polling = false;
    match reply? {
        Reply::Received(Status::Approved { device_key }) => {
            ensure!(device_key.starts_with("tt_dev_"), "设备授权凭据格式无效");
            let profile = Profile::new(challenge.origin.clone(), device_key)?;
            storage::configure(Some(profile), None)?;
            return Ok(true);
        }
        Reply::Received(Status::Pending { expires_at, poll_interval_ms }) => {
            session.deadline = session.deadline.min(deadline(expires_at)?);
            session.next = started + delay(poll_interval_ms);
        }
        Reply::Retry(wait) => session.next = Instant::now() + wait,
        Reply::Received(Status::Denied) => bail!("已拒绝设备授权"),
        Reply::Received(Status::Expired) => bail!(EXPIRED),
        Reply::Received(Status::Exchanged) => bail!("此授权链接已使用，请重新登录"),
    }
    ensure!(Instant::now() < session.deadline, EXPIRED);
    *slot = Some(session);
    Ok(false)
}

pub fn cancel(id: String) -> Result<()> {
    let mut slot = current()?;
    if slot.as_ref().is_some_and(|s| s.id == id) {
        *slot = None;
    }
    Ok(())
}

#[cfg(test)]
#[test]
#[ignore="在隔离数据目录向 TokTaken 请求临时授权会话"]
fn pending_session()->Result<()> {
    let (id,url)=create("https://token.nullatom.com".into())?;
    ensure!(url.host_str()==Some("token.nullatom.com"),"授权地址错误");
    let due=current()?.as_ref().context(ENDED)?.next;
    std::thread::sleep(due.saturating_duration_since(Instant::now()));
    ensure!(!poll(id.clone())?,"公开授权链接前产生了已授权设备");
    ensure!(current()?.as_ref().context(ENDED)?.next>due,"未收到新的轮询期限");
    cancel(id.clone())?;
    ensure!(poll(id).is_err() && storage::device(&storage::open()?)?.is_none(),"取消登录失败");
    Ok(())
}
