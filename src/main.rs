#![windows_subsystem = "windows"]
extern crate gpui_kit as gpui;
#[cfg(windows)]
mod antigravity_accounts;
mod code_insights;
mod commit_message;
mod editors;
mod file_preview;
mod mobile_gateway;
mod notify;
mod pi_models;
mod providers;
mod shells;
mod stream;
mod terminal;
#[cfg(test)]
mod tests;
mod tray;
mod ui;
mod updater;

use gpui::component::TitleBar;
use gpui::*;
use yi_engine::cli::{background, default_data_dir};
use yi_engine::{
    acp, antigravity, bot_commands, codex_chat, collaboration, command, git, group_history, memory,
    schedule_commands, session_archive, session_commands, session_config, session_messages,
    session_settings, store, workspace,
};
use yi_session::{agent, attachment, i18n, question, schedule, tf};

fn main() {
    #[cfg(target_os = "macos")]
    if std::env::args_os().len() == 1 {
        command::load_login_path();
    }
    if let Some(id) = stream::worker::worker_id() {
        if let Err(error) = stream::worker::run(id) {
            eprintln!(
                "{}",
                tf!(
                    "Background terminal exited: {error:#}",
                    "后台终端退出：{error:#}"
                )
            );
            std::process::exit(1);
        }
        return;
    }
    let dir = default_data_dir();
    i18n::init_from_data_dir(&dir);
    let mut args = std::env::args_os().skip(1);
    let mode = args.next();
    let mode = mode.as_ref().and_then(|arg| arg.to_str());
    if mode == Some("--connect") {
        let id = args.next().map(|id| id.to_string_lossy().into_owned());
        if args.next().is_some() || id.as_ref().is_some_and(|id| id.trim().is_empty()) {
            eprintln!(
                "{}",
                i18n::t(
                    "Usage: yi-code --connect [session-id]",
                    "用法：yi-code --connect [会话ID]"
                )
            );
            std::process::exit(2);
        }
        ui::session_view::run_connected(dir, id);
        return;
    }
    if mode == Some("--watch-session") {
        let Some(id) = args
            .next()
            .and_then(|arg| arg.into_string().ok())
            .filter(|id| !id.trim().is_empty())
        else {
            eprintln!(
                "{}",
                i18n::t(
                    "Please provide a session ID, e.g. yi-code --watch-session chat-...",
                    "请提供会话 ID，例如 yi-code --watch-session chat-..."
                )
            );
            std::process::exit(2);
        };
        ui::session_view::run(dir, id);
        return;
    }
    if tray::try_activate_existing_instance(&dir) {
        return;
    }
    let _lease = match background::Lease::desktop(&dir) {
        Ok(lease) => lease,
        Err(error) => {
            if tray::try_activate_existing_instance(&dir) {
                return;
            }
            eprintln!(
                "{}",
                tf!(
                    "Failed to launch workbench: {error:#}",
                    "启动工作台失败：{error:#}"
                )
            );
            std::process::exit(1);
        }
    };
    notify::init_desktop_notifications(&dir);
    run_workbench(dir, ui::Workspace::new);
}

fn run_workbench<V: Render + 'static>(
    dir: std::path::PathBuf,
    create: impl FnOnce(std::path::PathBuf, &mut Window, &mut Context<V>) -> V + 'static,
) {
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
                window.set_window_title(i18n::t(
                    "yi-code · Local Dev Workbench",
                    "yi-code · 本地开发工作台",
                ));
                cx.new(|cx| create(dir, window, cx))
            })
            .expect("Failed to open GPUI window");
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
