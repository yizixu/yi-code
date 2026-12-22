use crate::command;
use anyhow::{Context as _, Result, ensure};
use gpui::{App, Global};
use serde::Deserialize;
use std::{
    net::{Ipv4Addr, TcpListener},
    os::windows::io::{AsRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    process::{Child, Stdio},
    time::Duration,
};

#[derive(Deserialize)]
struct Config {
    node: PathBuf,
    bridge: PathBuf,
    origin: String,
    ssh: String,
    workspaces: String,
}

pub struct Status {
    pub title: &'static str,
    pub detail: String,
}

impl Global for Status {}

fn launch(dir: &Path) -> Result<(Child, OwnedHandle)> {
    let config: Config = command::read_json(&dir.join("mobile-gateway.json"))
        .context("请检查 mobile-gateway.json 的内容")?;
    let yi = std::env::current_exe()?.with_file_name("yi.exe");
    ensure!(yi.is_file(), "工作台目录缺少 yi.exe");
    ensure!(
        config.node.is_absolute() && config.node.is_file(),
        "请检查 Node.js 路径"
    );
    ensure!(
        config.bridge.is_absolute() && config.bridge.is_file(),
        "请检查 bridge.mjs 路径"
    );
    // 已手动启动的网关继续使用原进程，避免重复创建 SSH 隧道。
    for port in [8788, 8787] {
        TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .with_context(|| format!("本机端口 {port} 已被占用"))?;
    }
    let mut cmd = command::command(&config.node);
    cmd.arg(config.bridge)
        .arg("--origin")
        .arg(config.origin)
        .arg("--ssh")
        .arg(config.ssh)
        .arg("--yi")
        .arg(yi)
        .env(yi_code::cli::DATA_DIR, dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if config.workspaces == "*" {
        cmd.arg("--all-workspaces");
    } else {
        cmd.arg("--workspace").arg(config.workspaces);
    }
    let job = command::process_job()?;
    let mut child = cmd.spawn().context("无法启动移动端网关")?;
    if let Err(error) = command::assign_job(&job, child.as_raw_handle()) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error).context("无法托管移动端网关");
    }
    Ok((child, job))
}

pub fn start(dir: &Path, cx: &mut App) {
    if !dir.join("mobile-gateway.json").is_file() {
        return;
    }
    let dir = dir.to_owned();
    cx.spawn(async move |cx| {
        loop {
            let path = dir.clone();
            let result = cx
                .background_executor()
                .spawn(async move { launch(&path) })
                .await;
            let detail = match result {
                // 进程组随工作台退出或本轮重试一起释放，包括网关的 SSH 子进程。
                Ok((mut child, _job)) => {
                    let _ = cx.update(|cx| {
                        cx.set_global(Status {
                            title: "正在连接本机网关…",
                            detail: "工作台已启动移动端网关，连接后即可扫码。".into(),
                        })
                    });
                    while let Ok(None) = child.try_wait() {
                        cx.background_executor().timer(Duration::from_secs(3)).await;
                    }
                    "网关进程已退出，请检查网关依赖和连接配置".to_owned()
                }
                Err(error) => error.to_string(),
            };
            let _ = cx.update(|cx| {
                cx.set_global(Status {
                    title: "本机网关暂时不可用",
                    detail: format!("{detail}，10 秒后自动重试。"),
                })
            });
            cx.background_executor()
                .timer(Duration::from_secs(10))
                .await;
        }
    })
    .detach();
}
