#![windows_subsystem = "windows"]

mod agy;
mod claude;
mod codex;
mod deepseek;
mod opencode;
mod pi;
mod usage;
mod client;
mod storage;
mod sender;
mod app;
mod integration;
mod login;
mod resident;
mod update;
mod profiles;
mod cli;
mod openclaw;
mod relay;
pub use client::project_key;

use serde_json::Value;
use std::path::PathBuf;

#[derive(Default)]
pub struct Collection {
    pub turns: Vec<Value>,
    pub pulses: Vec<Value>,
    pub agy_cursor: Option<agy::Cursor>,
}

pub fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").expect("USERPROFILE is required").into()
}

pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn main() {
    if let Err(error) = app::run() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}
