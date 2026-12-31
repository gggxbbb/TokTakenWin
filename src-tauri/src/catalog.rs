use anyhow::{Result, bail};
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all="camelCase")]
pub struct Application {
    pub id: &'static str,
    pub name: &'static str,
    pub hook: Option<&'static str>,
    pub history: &'static str,
    #[serde(skip)]
    aliases: &'static [&'static str],
}

pub const CODEX_EVENTS: [&str; 4] = ["PostToolUse", "Stop", "SubagentStop", "SessionEnd"];
pub const AGY_EVENTS: [&str; 2] = ["PostInvocation", "Stop"];

// 应用、钩子和历史目录各有自己的标识。两个 Antigravity 产品共享一个钩子入口。
pub const APPS: &[Application] = &[
    Application { id:"codex", name:"Codex", hook:Some("codex"), history:"codex", aliases:&[] },
    Application { id:"codex-app", name:"Codex App", hook:Some("codex"), history:"codex", aliases:&[] },
    Application { id:"codex-cli", name:"Codex CLI", hook:Some("codex"), history:"codex", aliases:&[] },
    Application { id:"antigravity", name:"Antigravity", hook:Some("antigravity-cli"), history:"antigravity", aliases:&["agy"] },
    Application { id:"antigravity-app", name:"Antigravity 桌面版", hook:Some("antigravity-cli"), history:"antigravity-app", aliases:&[] },
    Application { id:"antigravity-cli", name:"Antigravity CLI", hook:Some("antigravity-cli"), history:"antigravity-cli", aliases:&[] },
    Application { id:"claude-code", name:"Claude Code", hook:Some("claude-code"), history:"claude-code", aliases:&["claude"] },
    Application { id:"opencode", name:"OpenCode", hook:Some("opencode"), history:"opencode", aliases:&[] },
    Application { id:"pi", name:"Pi", hook:Some("pi"), history:"pi", aliases:&["pi-coding-agent"] },
    Application { id:"openclaw", name:"OpenClaw", hook:Some("openclaw"), history:"openclaw", aliases:&[] },
    Application { id:"deepseek-harness", name:"DeepSeek Harness", hook:None, history:"deepseek-harness", aliases:&["deepseek","dsh"] },
];

pub fn hooks() -> impl Iterator<Item=&'static str> {
    APPS.iter().filter_map(|app| app.hook.filter(|id| *id == app.id))
}

pub fn find(name: &str) -> Result<&'static Application> {
    let key = name.trim().to_ascii_lowercase();
    APPS.iter().find(|item| item.id == key || item.aliases.contains(&key.as_str()))
        .ok_or_else(|| anyhow::anyhow!("未知应用，请运行 ttw list 查看可用名称"))
}

pub fn hook(name: &str) -> Result<&'static str> {
    if name.eq_ignore_ascii_case("all") { return Ok("all"); }
    match find(name)?.hook {
        Some(value) => Ok(value),
        None => bail!("该应用只支持读取历史记录"),
    }
}

pub fn history(name: &str) -> Result<&'static str> {
    if name.is_empty() || name.eq_ignore_ascii_case("all") { return Ok("all"); }
    Ok(find(name)?.history)
}

pub fn histories(target:&str, custom:bool)->impl Iterator<Item=&'static str> + '_ {
    APPS.iter().filter(move |app| {
        if target=="all" || (target=="antigravity" && !custom) {
            app.history==app.id && app.id!="antigravity"
                && (target=="all" || app.hook==Some("antigravity-cli"))
        } else {app.id==target}
    }).map(|app|app.id)
}

pub fn label(id: &str) -> &str {
    APPS.iter().find(|app| app.id == id).map_or(id, |app| app.name)
}
