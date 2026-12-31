use std::fmt;

pub type Ack=anyhow::Result<(usize,u16)>;

// 仅固定类别和状态码可以写入活动记录。响应内容和授权信息留在网络层。
#[derive(Debug,Clone,Copy)]
pub struct Failure {
    pub status:u16,
    pub message:&'static str,
    pub retry:Option<u64>,
}

impl fmt::Display for Failure {
    fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result { f.write_str(self.message) }
}
impl std::error::Error for Failure {}

impl Failure {
    pub fn local(message:&'static str)->Self { Self{status:0,message,retry:None} }

    pub fn response(status:u16,retry:Option<u64>)->Self {
        let message=match status {
            401|403=>"服务端拒绝了设备授权",
            413=>"服务端拒绝了过大的请求体",
            426=>"请更新 TokTakenWin 再同步",
            429=>"服务端限制了上报频率",
            400..=599=>"服务端未接受本批用量",
            _=>"未收到有效的服务端回执",
        };
        let retry=match status {
            429=>Some(retry.unwrap_or(2).clamp(1,3600)),
            503=>retry.map(|n|n.clamp(1,3600)),
            _=>None,
        };
        Self{status,message,retry}
    }

    pub fn http(status:u16,headers:&reqwest::header::HeaderMap)->Self {
        let retry=headers.get(reqwest::header::RETRY_AFTER).and_then(|h|h.to_str().ok())
            .and_then(|value|value.parse::<u64>().ok().or_else(||{
                let date=chrono::DateTime::parse_from_rfc2822(value).ok()?;
                Some((date.timestamp()-chrono::Utc::now().timestamp()).max(1) as u64)
            }));
        Self::response(status,retry)
    }

    pub fn classify(error:&anyhow::Error)->Self {
        if let Some(failure)=error.downcast_ref::<Self>() {return *failure}
        if let Some(network)=error.downcast_ref::<reqwest::Error>() {
            if let Some(status)=network.status() {return Self::response(status.as_u16(),None)}
            if network.is_timeout() {return Self::local("上报请求超时")}
            if !network.is_decode() {return Self::local("无法连接服务端")}
        }
        if error.is::<tokio::time::error::Elapsed>() {return Self::local("等待服务端回执超时")}
        Self::local("未收到有效的服务端回执")
    }
}
