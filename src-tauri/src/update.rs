use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::time::Duration;
use tauri::AppHandle;
use tauri_plugin_updater::{Update, UpdaterExt};

async fn latest(app: &AppHandle) -> Result<Option<Update>> {
    let update = app.updater_builder()
        .timeout(Duration::from_secs(45))
        .build()?
        .check().await.context("读取 GitHub Release 失败")?;
    if let Some(release) = &update {
        let expected = format!(
            "https://github.com/gggxbbb/TokTakenWin/releases/download/v{0}/TokTakenWin-{0}-x64-setup.exe",
            release.version
        );
        ensure!(release.download_url.as_str() == expected, "更新地址与版本不匹配");
    }
    Ok(update)
}

pub async fn check(app: &AppHandle) -> Result<Value> {
    let Some(update) = latest(app).await? else { return Ok(Value::Null) };
    Ok(json!({"version":update.version, "notes":update.body.unwrap_or_default()}))
}

pub async fn apply(app: &AppHandle, requested: &str) -> Result<()> {
    let update = latest(app).await?.context("目前没有可安装的更新")?;
    ensure!(update.version == requested, "可用版本已经改变，请重新确认");
    // Tauri 下载器在返回安装包之前会校验内置公钥和独立签名。
    let bytes = update.download(|_, _| {}, || {}).await.context("下载或签名校验失败")?;
    update.install(bytes).context("启动安装程序失败")?;
    Ok(())
}

#[cfg(test)]
#[test]
#[ignore="需要已签名的 NSIS 安装程序和更新清单"]
fn signed_installer()->Result<()> {
    use base64::{Engine,engine::general_purpose::STANDARD};
    use minisign_verify::{PublicKey,Signature};
    use std::{fs,path::Path};
    let version=env!("CARGO_PKG_VERSION");
    let name=format!("TokTakenWin-{version}-x64-setup.exe");
    let dir=Path::new(env!("CARGO_MANIFEST_DIR")).join("target/release");
    let config:Value=serde_json::from_str(include_str!("../tauri.conf.json"))?;
    let manifest:Value=serde_json::from_slice(&fs::read(dir.join("latest.json"))?)?;
    let target=&manifest["platforms"]["windows-x86_64"];
    ensure!(manifest["version"]==version && config["version"]==version,"版本号不一致");
    ensure!(target["url"]==format!("https://github.com/gggxbbb/TokTakenWin/releases/download/v{version}/{name}"),
        "更新地址不匹配");
    let public=config["plugins"]["updater"]["pubkey"].as_str().context("未配置更新公钥")?;
    let key=PublicKey::decode(&String::from_utf8(STANDARD.decode(public)?)?)?;
    let encoded=fs::read_to_string(dir.join(format!("{name}.sig")))?;
    ensure!(target["signature"]==encoded.trim(),"清单中的签名与安装包签名不符");
    let signature=Signature::decode(&String::from_utf8(STANDARD.decode(encoded.trim())?)?)?;
    key.verify(&fs::read(dir.join(name))?,&signature,true)?;
    Ok(())
}
