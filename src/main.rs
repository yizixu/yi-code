#![windows_subsystem = "windows"]
extern crate gpui_kit as gpui;
mod acp;
#[cfg_attr(target_os = "macos", path = "antigravity_macos.rs")]
mod antigravity;
#[cfg(windows)]
mod antigravity_accounts;
mod bot_commands;
mod code_insights;
mod codex_chat;
mod collaboration;
mod command;
mod commit_message;
mod editors;
mod file_preview;
mod git;
mod group_history;
mod headless;
mod memory;
mod mobile_gateway;
mod notify;
mod pi_chat;
mod pi_models;
mod providers;
mod schedule_commands;
mod session_archive;
mod session_commands;
mod session_config;
mod session_messages;
mod session_settings;
mod shells;
mod store;
mod stream;
mod terminal;
#[cfg(test)]
mod tests;
mod tray;
mod ui;
mod updater;
mod workspace;

use gpui::component::TitleBar;
use gpui::*;
use yi_code::cli::{background, default_data_dir};
use yi_session::{agent, attachment, question, schedule};

fn main() {
    #[cfg(target_os = "macos")]
    command::load_login_path();
    if background::is_mcp_worker() {
        if let Err(error) = yi_code::cli::mcp::run(default_data_dir()) {
            eprintln!("工作台 MCP 服务退出：{error:#}");
            std::process::exit(1);
        }
        return;
    }
    if let Some(id) = acp::worker::worker_id() {
        if let Err(error) = acp::worker::run(id) {
            eprintln!("后台会话退出：{error:#}");
            std::process::exit(1);
        }
        return;
    }
    if let Some(id) = stream::worker::worker_id() {
        if let Err(error) = stream::worker::run(id) {
            eprintln!("后台终端退出：{error:#}");
            std::process::exit(1);
        }
        return;
    }
    let dir = default_data_dir();
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--watch-session")
    {
        let Some(id) = std::env::args_os()
            .nth(2)
            .and_then(|arg| arg.into_string().ok())
            .filter(|id| !id.trim().is_empty())
        else {
            eprintln!("请提供会话 ID，例如 yi-code --watch-session chat-...");
            std::process::exit(2);
        };
        ui::session_view::run(dir, id);
        return;
    }
    if background::is_headless() {
        if let Err(error) = headless::run(dir) {
            eprintln!("无法运行无窗口宿主：{error:#}");
            std::process::exit(1);
        }
        return;
    }
    if tray::try_activate_existing_instance(&dir) {
        return;
    }
    let _lease = match background::Lease::enter(&dir) {
        Ok(Some(lease)) => lease,
        Ok(None) => return,
        Err(error) => {
            if tray::try_activate_existing_instance(&dir) {
                return;
            }
            eprintln!("启动工作台失败：{error:#}");
            std::process::exit(1);
        }
    };
    notify::init_desktop_notifications(&dir);
    application()
        .with_assets(gpui::assets::AllAssets)
        .run(move |cx| {
            init(cx);
            ui::init(cx);
            let fallback = Bounds::centered(None, size(px(1180.), px(760.)), cx);
            let displays: Vec<Bounds<Pixels>> =
                cx.displays().into_iter().map(|d| d.bounds()).collect();
            let window_bounds = ui::initial_window_bounds(&dir, &displays, fallback);
            let options = WindowOptions {
                window_bounds: Some(window_bounds),
                window_min_size: Some(size(px(880.), px(560.))),
                show: true,
                focus: !cfg!(feature = "acp-smoke"),
                ..TitleBar::window_options()
            };
            open_window(options, cx, |window, cx| {
                window.set_window_title("yi-code · 本地开发工作台");
                cx.new(|cx| ui::Workspace::new(dir, window, cx))
            })
            .expect("无法打开 GPUI 窗口");
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    tray::shutdown();
                    cx.quit();
                }
            })
            .detach();
            #[cfg(not(feature = "acp-smoke"))]
            cx.activate(true);
        });
}
