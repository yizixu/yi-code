use crate::command;
use anyhow::{Context as _, Result, ensure};
use gpui::{App, Global};
use serde::Deserialize;
use std::{
    io::Write as _,
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};
use yi_session::{i18n::t, tf};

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

fn launch(dir: &Path) -> Result<(Child, command::Job)> {
    let config: Config = command::read_json(&dir.join("mobile-gateway.json")).context(t(
        "Check the contents of mobile-gateway.json",
        "请检查 mobile-gateway.json 的内容",
    ))?;
    let yi = std::env::current_exe()?.with_file_name(format!("yi{}", std::env::consts::EXE_SUFFIX));
    ensure!(
        yi.is_file(),
        t(
            "Missing yi CLI in the workbench directory",
            "工作台目录缺少 yi CLI",
        )
    );
    ensure!(
        config.node.is_absolute() && config.node.is_file(),
        t("Check the Node.js path", "请检查 Node.js 路径")
    );
    ensure!(
        config.bridge.is_absolute() && config.bridge.is_file(),
        t("Check the bridge.mjs path", "请检查 bridge.mjs 路径")
    );
    // 已手动启动的网关继续使用原进程，避免重复创建 SSH 隧道。
    for port in [8788, 8787] {
        TcpListener::bind((Ipv4Addr::LOCALHOST, port)).with_context(|| {
            tf!(
                "Local port {port} is already in use",
                "本机端口 {port} 已被占用"
            )
        })?;
    }
    let mut cmd = command::command(&config.node);
    cmd.arg(config.bridge)
        .arg("--origin")
        .arg(config.origin)
        .arg("--ssh")
        .arg(config.ssh)
        .arg("--yi")
        .arg(yi)
        .env(yi_engine::cli::DATA_DIR, dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if config.workspaces == "*" {
        cmd.arg("--all-workspaces");
    } else {
        cmd.arg("--workspace").arg(config.workspaces);
    }
    let job = command::process_job()?;
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = cmd
        .spawn()
        .context(t("Failed to start mobile gateway", "无法启动移动端网关"))?;
    #[cfg(windows)]
    let handle = std::os::windows::io::AsHandle::as_handle(&child);
    #[cfg(unix)]
    let handle = child.id();
    if let Err(error) = command::assign_job(&job, handle) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error).context(t(
            "Failed to manage mobile gateway process",
            "无法托管移动端网关",
        ));
    }
    Ok((child, job))
}

pub fn start(dir: &Path, cx: &mut App) {
    if !dir.join("mobile-gateway.json").is_file() {
        return;
    }
    let dir = dir.to_owned();
    let control: Arc<Mutex<Option<ChildStdin>>> = Arc::new(Mutex::new(None));
    let quit_control = control.clone();
    cx.on_app_quit(move |cx| {
        let stdin = quit_control.lock().ok().and_then(|mut guard| guard.take());
        let executor = cx.background_executor().clone();
        async move {
            if let Some(mut stdin) = stdin {
                let _ = stdin.write_all(b"bye\n");
                let _ = stdin.flush();
                drop(stdin);
                // 留出短暂窗口让 bridge.mjs 通知远端结束 sshd-session，避免重启工作台时端口被半开连接占用。
                executor.timer(Duration::from_millis(600)).await;
            }
        }
    })
    .detach();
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
                    if let Ok(mut guard) = control.lock() {
                        *guard = child.stdin.take();
                    }
                    cx.update(|cx| {
                        cx.set_global(Status {
                            title: t("Connecting to local gateway…", "正在连接本机网关…"),
                            detail: t(
                                "Mobile gateway started. Scan the QR code once connected.",
                                "工作台已启动移动端网关，连接后即可扫码。",
                            )
                            .into(),
                        })
                    });
                    while let Ok(None) = child.try_wait() {
                        cx.background_executor().timer(Duration::from_secs(3)).await;
                    }
                    if let Ok(mut guard) = control.lock() {
                        *guard = None;
                    }
                    t(
                        "Gateway process exited. Check gateway dependencies and connection settings",
                        "网关进程已退出，请检查网关依赖和连接配置",
                    )
                    .to_owned()
                }
                Err(error) => error.to_string(),
            };
            cx.update(|cx| {
                cx.set_global(Status {
                    title: t(
                        "Local gateway temporarily unavailable",
                        "本机网关暂时不可用",
                    ),
                    detail: tf!(
                        "{detail}. Retrying automatically in 10 seconds.",
                        "{detail}，10 秒后自动重试。"
                    ),
                })
            });
            cx.background_executor()
                .timer(Duration::from_secs(10))
                .await;
        }
    })
    .detach();
}
