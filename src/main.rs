#![windows_subsystem = "windows"]
extern crate gpui_kit as gpui;
#[cfg(windows)]
mod antigravity_accounts;
mod commit_message;
mod editors;
mod file_preview;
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

use clap::Parser;
use gpui::component::TitleBar;
use gpui::*;
use yi_engine::cli::{Client, background, default_data_dir};
use yi_engine::{
    acp, antigravity, bot_commands, codex_chat, collaboration, command, git, group_history, memory,
    schedule_commands, session_archive, session_commands, session_config, session_messages,
    session_settings, store, workspace,
};
use yi_session::{agent, attachment, i18n, question, schedule, tf};

#[derive(Parser)]
#[command(name = "yi-code", group(clap::ArgGroup::new("client").args(["connect", "watch_session"])))]
struct Arguments {
    /// Open the workbench connected to a running engine
    #[arg(long, value_name = "SESSION_ID", value_parser = session_id)]
    connect: Option<Option<String>>,
    /// Observe a session in a standalone window
    #[arg(long, value_name = "SESSION_ID", value_parser = session_id)]
    watch_session: Option<String>,
    /// Connect to a device through cloud sync
    #[arg(
        long,
        value_name = "DEVICE",
        allow_hyphen_values = true,
        requires = "client"
    )]
    cloud: Option<String>,
}

fn session_id(value: &str) -> Result<String, &'static str> {
    if value.trim().is_empty() {
        return Err(i18n::t("Session ID cannot be empty", "会话 ID 不能为空"));
    }
    Ok(value.to_owned())
}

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
    let args = Arguments::parse();
    if args.connect.is_some() || args.watch_session.is_some() {
        let client = match args.cloud {
            Some(device) => Client::cloud(device).unwrap_or_else(|error| {
                eprintln!("yi-code: {error:#}");
                std::process::exit(2);
            }),
            None => Client::local(dir.clone()),
        };
        if let Some(id) = args.watch_session {
            ui::session_view::run(dir, client, id);
        } else {
            run_workbench(dir, move |dir, window, cx| {
                ui::Workspace::connected(dir, client, args.connect.flatten(), window, cx)
            });
        }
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
            open_app_window(options, cx, move |window, cx| {
                window.set_window_title(i18n::t(
                    "yi-code · Local Dev Workbench",
                    "yi-code · 本地开发工作台",
                ));
                cx.new(|cx| create(dir, window, cx))
            });
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    tray::shutdown();
                    cx.quit();
                }
            })
            .detach();
        });
}

fn open_app_window<V: Render>(
    options: WindowOptions,
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
) {
    let opening = open_window(options, cx, build);
    cx.spawn(async move |cx| {
        if let Err(error) = opening.await {
            eprintln!(
                "{}: {error:#}",
                i18n::t("Failed to open window", "无法打开窗口")
            );
            cx.update(|cx| cx.quit());
            return;
        }
        #[cfg(not(feature = "acp-smoke"))]
        cx.update(|cx| cx.activate(true));
    })
    .detach();
}

#[cfg(test)]
mod argument_tests {
    use super::{Arguments, Parser};

    #[test]
    fn cloud_requires_a_client_window_and_keeps_the_session_id_optional_for_main_chat() {
        let local = Arguments::try_parse_from(["yi-code"]).unwrap();
        assert!(local.connect.is_none() && local.watch_session.is_none());
        let args = Arguments::try_parse_from(["yi-code", "--connect", "--cloud", "-dev"]).unwrap();
        assert_eq!(args.connect, Some(None));
        assert_eq!(args.cloud.as_deref(), Some("-dev"));
        let args = Arguments::try_parse_from(["yi-code", "--connect", "chat-1", "--cloud", "dev"])
            .unwrap();
        assert_eq!(args.connect.flatten().as_deref(), Some("chat-1"));
        let args =
            Arguments::try_parse_from(["yi-code", "--watch-session", "chat-1", "--cloud", "dev"])
                .unwrap();
        assert_eq!(args.watch_session.as_deref(), Some("chat-1"));
        assert_eq!(args.cloud.as_deref(), Some("dev"));
        for invalid in [
            &["--cloud", "dev"][..],
            &["--connect", "--cloud"],
            &["--watch-session", "--cloud", "dev"],
            &["--connect", "--watch-session", "chat-1"],
            &["--connect", " "],
        ] {
            assert!(
                Arguments::try_parse_from(["yi-code"].into_iter().chain(invalid.iter().copied()))
                    .is_err()
            );
        }
    }
}
