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
mod notify;
mod providers;
mod question;
mod store;
mod stream;
mod terminal;
#[cfg(test)]
mod tests;
mod ui;
mod updater;
mod workspace;

use gpui::component::TitleBar;
use gpui::*;

fn main() {
    application()
        .with_assets(gpui::assets::AllAssets)
        .run(|cx| {
            init(cx);
            ui::init(cx);
            let dir = yi_code::cli::default_data_dir();
            let fallback = Bounds::centered(None, size(px(1180.), px(760.)), cx);
            let displays: Vec<Bounds<Pixels>> =
                cx.displays().into_iter().map(|d| d.bounds()).collect();
            let window_bounds = ui::initial_window_bounds(&dir, &displays, fallback);
            let options = WindowOptions {
                window_bounds: Some(window_bounds),
                window_min_size: Some(size(px(880.), px(560.))),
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
                    cx.quit();
                }
            })
            .detach();
            #[cfg(not(feature = "acp-smoke"))]
            cx.activate(true);
        });
}
