#![windows_subsystem = "windows"]
extern crate gpui_kit as gpui;
mod acp;
mod agent;
mod antigravity;
mod attachment;
mod codex_chat;
mod command;
mod commit_message;
mod editors;
mod file_preview;
mod git;
mod memory;
mod mobile_gateway;
mod notify;
mod pi_chat;
mod pi_models;
mod providers;
mod question;
mod schedule;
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

fn main() {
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
    let background = background::is_host();
    if !background && tray::try_activate_existing_instance(&dir) {
        return;
    }
    let lease = match background::Lease::enter(&dir) {
        Ok(Some(lease)) => std::sync::Arc::new(lease),
        Ok(None) => return,
        Err(error) => {
            if !background && tray::try_activate_existing_instance(&dir) {
                return;
            }
            eprintln!("启动工作台失败：{error:#}");
            std::process::exit(1);
        }
    };
    if !background {
        notify::init_desktop_notifications(&dir);
    }
    let host = background.then(|| lease.clone());
    application()
        .with_assets(gpui::assets::AllAssets)
        .run(move |cx| {
            init(cx);
            ui::init(cx);
            let fallback = Bounds::centered(None, size(px(1180.), px(760.)), cx);
            let displays: Vec<Bounds<Pixels>> =
                cx.displays().into_iter().map(|d| d.bounds()).collect();
            let window_bounds = if background {
                WindowBounds::Windowed(fallback)
            } else {
                ui::initial_window_bounds(&dir, &displays, fallback)
            };
            let options = WindowOptions {
                window_bounds: Some(window_bounds),
                window_min_size: Some(size(px(880.), px(560.))),
                show: !background,
                focus: !background && !cfg!(feature = "acp-smoke"),
                ..TitleBar::window_options()
            };
            open_window(options, cx, |window, cx| {
                window.set_window_title("yi-code · 本地开发工作台");
                cx.new(|cx| {
                    let workspace = ui::Workspace::new(dir, window, cx);
                    if let Some(lease) = host {
                        workspace.watch_cli_host(lease, window, cx);
                    }
                    workspace
                })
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
            if !background {
                cx.activate(true);
            }
        });
}
