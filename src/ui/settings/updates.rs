use super::*;
use crate::updater::{self, UpdateChannel, UpdateConfig, UpdateInfo};
use gpui::component::{
    popover::{Popover, PopoverState},
    spinner::Spinner,
};
use yi_session::{i18n::t, tf};

#[cfg(windows)]
fn install_label() -> &'static str {
    t("Update & Restart", "立即更新并重启")
}
#[cfg(target_os = "macos")]
fn install_label() -> &'static str {
    t("Download & Open Installer", "下载并打开安装包")
}

const AUTO_UPDATE_INITIAL_DELAY: Duration = Duration::from_secs(3);
const LOCAL_UPDATE_POLL_INTERVAL: Duration = Duration::from_secs(5);
const LOCAL_UPDATE_SETTLE_DELAY: Duration = Duration::from_secs(2);
const REMOTE_UPDATE_CHECK_INTERVAL: Duration = Duration::from_secs(30 * 60);

pub(super) struct UpdateState {
    pub(super) config: UpdateConfig,
    pub(super) local_dir_input: Entity<InputState>,
    pub(super) checking: bool,
    pub(super) silent_checking: bool,
    pub(super) installing: bool,
    pub(super) check_generation: u64,
    pub(super) last_notified_key: Option<String>,
    pub(super) last_local_fingerprint: Option<String>,
    pub(super) last_remote_check: Option<std::time::Instant>,
    pub(super) result: Option<Result<UpdateInfo, String>>,
    pub(super) checked_at: Option<chrono::DateTime<chrono::Local>>,
}

fn update_notification_key(info: &UpdateInfo) -> String {
    let artifact_key = match info.artifact.as_ref() {
        Some(updater::UpdateArtifact::LocalBinary {
            sha256, cli_sha256, ..
        }) => {
            format!("{sha256}|{cli_sha256}")
        }
        Some(updater::UpdateArtifact::LocalZip { sha256, .. })
        | Some(updater::UpdateArtifact::SignedPackage { sha256, .. }) => sha256.clone(),
        None => info.detail.clone(),
    };
    format!(
        "{}|{}|{}",
        info.channel.label(),
        info.latest_version,
        artifact_key
    )
}

fn popover_version_summary(info: &UpdateInfo) -> String {
    let current = updater::trim_v(&info.current_version);
    let latest_trimmed = updater::trim_v(&info.latest_version);
    if latest_trimmed
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_digit())
    {
        format!("v{current} → v{latest_trimmed}")
    } else {
        format!("v{current} → {}", info.latest_version.trim())
    }
}

fn popover_release_notes(info: &UpdateInfo) -> Option<&str> {
    let notes = info.notes.as_deref()?.trim();
    if notes.is_empty()
        || notes.starts_with("目标文件：")
        || notes.starts_with("压缩包：")
        || notes.starts_with("Target file:")
        || notes.starts_with("Archive:")
        || notes.starts_with("Package:")
    {
        None
    } else {
        Some(notes)
    }
}

fn format_popover_time(raw: &str) -> String {
    let trimmed = raw.trim();
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    if let Some(rest) = trimmed.strip_prefix(&today) {
        let time = rest.trim();
        if time.len() >= 5 {
            return time[..5].to_owned();
        }
    }
    if trimmed.len() == 19 && trimmed.as_bytes().get(10) == Some(&b' ') {
        return trimmed[..16].to_owned();
    }
    trimmed.to_owned()
}

impl UpdateState {
    pub(super) fn available_update(&self) -> Option<&UpdateInfo> {
        match self.result.as_ref() {
            Some(Ok(info)) if info.has_update => Some(info),
            _ => None,
        }
    }

    pub(super) fn new(config: UpdateConfig, w: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let initial_dir = config.local_dir.clone();
        let local_dir_input = cx.new(|cx| {
            let mut input = InputState::new(w, cx).placeholder(t(
                r"e.g. D:\code\yi-code\target\release",
                r"例如：D:\code\yi-code\target\release",
            ));
            if !initial_dir.is_empty() {
                input.set_value(initial_dir, w, cx);
            }
            input
        });
        cx.subscribe_in(
            &local_dir_input,
            w,
            |workspace, input, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    let value = input.read(cx).value().to_string();
                    workspace.save_update_local_dir(value, cx);
                }
                InputEvent::PressEnter { .. } => {
                    let value = input.read(cx).value().to_string();
                    workspace.save_update_local_dir(value, cx);
                    workspace.check_for_updates(cx);
                }
                _ => {}
            },
        )
        .detach();
        Self {
            config,
            local_dir_input,
            checking: false,
            silent_checking: false,
            installing: false,
            check_generation: 0,
            last_notified_key: None,
            last_local_fingerprint: None,
            last_remote_check: None,
            result: None,
            checked_at: None,
        }
    }
}

impl Workspace {
    pub(in crate::ui) fn has_available_update(&self) -> bool {
        self.settings.updates.available_update().is_some()
    }

    pub(in crate::ui) fn start_auto_update_check(&mut self, cx: &mut Context<Self>) {
        if cfg!(test) {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(AUTO_UPDATE_INITIAL_DELAY)
                .await;
            let alive = this
                .update(cx, |s, cx| {
                    s.check_for_updates_silent(cx);
                })
                .is_ok();
            if !alive {
                return;
            }
            loop {
                cx.background_executor()
                    .timer(LOCAL_UPDATE_POLL_INTERVAL)
                    .await;
                let probe = this.update(cx, |s, _| {
                    let updates = &s.settings.updates;
                    if updates.checking || updates.silent_checking || updates.installing {
                        return None;
                    }
                    Some((
                        updates.config.clone(),
                        updates.last_local_fingerprint.clone(),
                        updates.last_remote_check,
                    ))
                });
                let Ok(probe) = probe else {
                    break;
                };
                let Some((config, last_fp, last_remote)) = probe else {
                    continue;
                };
                match config.channel {
                    UpdateChannel::Local => {
                        let dir = config.local_dir.trim().to_owned();
                        if dir.is_empty() {
                            continue;
                        }
                        let dir_for_first = dir.clone();
                        let fp = cx
                            .background_executor()
                            .spawn(async move {
                                updater::local_dir_fingerprint(std::path::Path::new(&dir_for_first))
                            })
                            .await;
                        let Some(fp) = fp else {
                            continue;
                        };
                        if last_fp.as_deref() == Some(fp.as_str()) {
                            continue;
                        }
                        cx.background_executor()
                            .timer(LOCAL_UPDATE_SETTLE_DELAY)
                            .await;
                        let fp_stable = cx
                            .background_executor()
                            .spawn(async move {
                                updater::local_dir_fingerprint(std::path::Path::new(&dir))
                            })
                            .await;
                        if fp_stable.as_deref() != Some(fp.as_str()) {
                            continue;
                        }
                        if this
                            .update(cx, |s, cx| {
                                s.check_for_updates_silent(cx);
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    UpdateChannel::Unavailable => continue,
                    UpdateChannel::Stable | UpdateChannel::Beta => {
                        if last_remote.is_none_or(|t| t.elapsed() >= REMOTE_UPDATE_CHECK_INTERVAL)
                            && this
                                .update(cx, |s, cx| {
                                    s.check_for_updates_silent(cx);
                                })
                                .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        })
        .detach();
    }

    fn check_for_updates_silent(&mut self, cx: &mut Context<Self>) {
        if self.settings.updates.checking
            || self.settings.updates.silent_checking
            || self.settings.updates.installing
        {
            return;
        }
        let config = self.settings.updates.config.clone();
        if config.channel == UpdateChannel::Local && config.local_dir.trim().is_empty() {
            return;
        }
        self.settings.updates.silent_checking = true;
        if config.channel != UpdateChannel::Local {
            self.settings.updates.last_remote_check = Some(std::time::Instant::now());
        }
        let generation = self.settings.updates.check_generation;

        let task = cx.background_executor().spawn(async move {
            let local_fp = (config.channel == UpdateChannel::Local).then(|| {
                updater::local_dir_fingerprint(std::path::Path::new(config.local_dir.trim()))
            });
            let outcome = updater::check_for_updates(&config);
            (outcome, local_fp.flatten())
        });
        cx.spawn(async move |this, cx| {
            let (outcome, local_fp) = task.await;
            let _ = this.update(cx, |s, cx| {
                s.settings.updates.silent_checking = false;
                if s.settings.updates.check_generation != generation {
                    return;
                }
                if local_fp.is_some() {
                    s.settings.updates.last_local_fingerprint = local_fp;
                }
                if let Ok(info) = outcome {
                    s.settings.updates.checked_at = Some(chrono::Local::now());
                    if info.has_update {
                        let key = update_notification_key(&info);
                        if s.settings.updates.last_notified_key.as_deref() != Some(key.as_str()) {
                            s.settings.updates.last_notified_key = Some(key);
                            s.push_notice_with(
                                notices::NoticeLevel::Success,
                                Some(t("Update available", "发现可用更新").into()),
                                info.detail.clone(),
                                Some(notices::NoticeTarget::Updates),
                                cx,
                            );
                        }
                    } else {
                        s.settings.updates.last_notified_key = None;
                    }
                    s.settings.updates.result = Some(Ok(info));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn set_update_channel(&mut self, channel: UpdateChannel, cx: &mut Context<Self>) {
        if self.settings.updates.config.channel == channel {
            return;
        }
        let old = self.settings.updates.config.clone();
        self.settings.updates.config.channel = channel;
        self.settings.updates.last_remote_check = None;
        self.settings.updates.check_generation =
            self.settings.updates.check_generation.wrapping_add(1);
        self.settings.updates.last_local_fingerprint = None;
        self.settings.updates.last_notified_key = None;
        self.settings.updates.result = None;
        if let Err(error) = self
            .settings
            .save(self.settings.appearance.clone(), self.settings.general)
        {
            self.settings.updates.config = old;
            self.settings.error = Some(tf!(
                "Failed to save update channel · {error:#}",
                "保存更新渠道失败 · {error:#}"
            ));
        } else {
            self.settings.error = None;
            self.check_for_updates_silent(cx);
        }
        cx.notify();
    }

    pub(super) fn save_update_local_dir(&mut self, dir: String, cx: &mut Context<Self>) {
        let trimmed = dir.trim().to_owned();
        if self.settings.updates.config.local_dir == trimmed {
            return;
        }
        let old = self.settings.updates.config.local_dir.clone();
        self.settings.updates.config.local_dir = trimmed;
        self.settings.updates.check_generation =
            self.settings.updates.check_generation.wrapping_add(1);
        self.settings.updates.last_local_fingerprint = None;
        self.settings.updates.last_notified_key = None;
        self.settings.updates.result = None;
        if let Err(error) = self
            .settings
            .save(self.settings.appearance.clone(), self.settings.general)
        {
            self.settings.updates.config.local_dir = old;
            self.settings.error = Some(tf!(
                "Failed to save local update directory · {error:#}",
                "保存本地更新目录失败 · {error:#}"
            ));
        } else {
            self.settings.error = None;
        }
        cx.notify();
    }

    pub(super) fn browse_update_local_dir(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.settings.updates.checking || self.settings.updates.installing {
            return;
        }
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(t("Select local update directory", "选择本地更新检查目录").into()),
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = paths.await;
            let _ = this.update_in(cx, |s, w, cx| {
                if let Ok(Ok(Some(paths))) = result
                    && let Some(first) = paths.first()
                {
                    let dir = first.display().to_string();
                    s.settings
                        .updates
                        .local_dir_input
                        .update(cx, |input, cx| input.set_value(dir.clone(), w, cx));
                    s.save_update_local_dir(dir, cx);
                    s.check_for_updates_silent(cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        if self.settings.updates.checking || self.settings.updates.installing {
            return;
        }
        if self.settings.updates.config.channel == UpdateChannel::Local {
            let value = self
                .settings
                .updates
                .local_dir_input
                .read(cx)
                .value()
                .to_string();
            self.save_update_local_dir(value, cx);
        }
        let config = self.settings.updates.config.clone();
        self.settings.updates.checking = true;
        if config.channel != UpdateChannel::Local {
            self.settings.updates.last_remote_check = Some(std::time::Instant::now());
        }
        self.settings.updates.check_generation =
            self.settings.updates.check_generation.wrapping_add(1);
        let generation = self.settings.updates.check_generation;
        self.settings.updates.result = None;
        cx.notify();

        let task = cx.background_executor().spawn(async move {
            let local_fp = (config.channel == UpdateChannel::Local).then(|| {
                updater::local_dir_fingerprint(std::path::Path::new(config.local_dir.trim()))
            });
            let outcome = updater::check_for_updates(&config);
            (outcome, local_fp.flatten())
        });
        cx.spawn(async move |this, cx| {
            let (outcome, local_fp) = task.await;
            let _ = this.update(cx, |s, cx| {
                s.settings.updates.checking = false;
                if s.settings.updates.check_generation != generation {
                    cx.notify();
                    return;
                }
                if local_fp.is_some() {
                    s.settings.updates.last_local_fingerprint = local_fp;
                }
                s.settings.updates.checked_at = Some(chrono::Local::now());
                match outcome {
                    Ok(info) => {
                        if info.has_update {
                            s.settings.updates.last_notified_key =
                                Some(update_notification_key(&info));
                            s.push_notice(
                                notices::NoticeLevel::Success,
                                tf!("Update check · {}", "检查更新 · {}", info.detail),
                                cx,
                            );
                        } else {
                            s.settings.updates.last_notified_key = None;
                        }
                        s.settings.updates.result = Some(Ok(info));
                    }
                    Err(error) => {
                        let msg = format!("{error:#}");
                        s.push_notice(
                            notices::NoticeLevel::Error,
                            tf!("Update check failed · {msg}", "检查更新失败 · {msg}"),
                            cx,
                        );
                        s.settings.updates.result = Some(Err(msg));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn install_available_update(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.settings.updates.checking || self.settings.updates.installing {
            return;
        }
        let Some(Ok(info)) = self.settings.updates.result.as_ref() else {
            return;
        };
        if !info.has_update || info.artifact.is_none() {
            return;
        }
        let info = info.clone();
        let generation = self.settings.updates.check_generation;
        #[cfg(target_os = "macos")]
        let detail = tf!(
            "v{} will be downloaded and verified. After opening the disk image, quit yi-code and drag the new version into Applications.",
            "将下载并校验 v{}。打开磁盘映像后，请退出 yi-code，再将新版拖入应用程序文件夹。",
            info.latest_version
        );
        #[cfg(windows)]
        let detail = tf!(
            "Update from \"{}\" to {} and automatically restart yi-code when complete.\nMake sure no critical tasks are currently running.",
            "将从「{}」更新至 {}，完成后自动重启 yi-code。\n请确保当前没有正在进行中的关键任务。",
            info.channel.label(),
            info.latest_version
        );
        let answer = w.prompt(
            PromptLevel::Info,
            install_label(),
            Some(&detail),
            &[t("Cancel", "取消"), t("Update Now", "立即更新")],
            cx,
        );
        cx.spawn_in(w, async move |this, cx| {
            if answer.await != Ok(1) {
                return;
            }
            let started = this
                .update(cx, |s, cx| {
                    let updates = &mut s.settings.updates;
                    if updates.installing
                        || updates.checking
                        || updates.check_generation != generation
                        || updates
                            .available_update()
                            .and_then(|info| info.artifact.as_ref())
                            != info.artifact.as_ref()
                    {
                        return false;
                    }
                    updates.installing = true;
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !started {
                return;
            }
            let result = cx
                .background_executor()
                .spawn(async move { updater::stage_and_launch_update(&info) })
                .await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.settings.updates.installing = false;
                match result {
                    Ok(()) => {
                        #[cfg(target_os = "macos")]
                        {
                            let _ = w;
                            s.push_notice(
                                notices::NoticeLevel::Success,
                                t(
                                    "Installer opened. Quit yi-code and drag the new version to install.",
                                    "已打开安装包，请退出后拖动安装新版",
                                ),
                                cx,
                            );
                            cx.notify();
                        }
                        #[cfg(windows)]
                        if s.flush_ui_state_on_close(w, cx) {
                            s.exiting = true;
                            crate::tray::shutdown();
                            cx.quit();
                        }
                    }
                    Err(error) => {
                        let msg = tf!(
                            "Update installation failed · {error:#}",
                            "更新安装失败 · {error:#}"
                        );
                        s.settings.updates.result = Some(Err(msg.clone()));
                        s.push_notice(notices::NoticeLevel::Error, msg, cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(in crate::ui) fn titlebar_update_button(
        &self,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let updates = &self.settings.updates;
        let theme = cx.theme();

        if updates.installing {
            return Some(
                div().flex_shrink_0().child(
                    Button::new("titlebar-update-installing")
                        .ghost()
                        .h(px(32.))
                        .px(px(10.))
                        .rounded(px(10.))
                        .bg(surfaces.tint)
                        .border_1()
                        .border_color(surfaces.accent_edge)
                        .disabled(true)
                        .tooltip(t(
                            "Downloading and verifying update package",
                            "正在下载并校验更新包",
                        ))
                        .accessibility_label(t("Updating", "正在更新"))
                        .child(
                            row()
                                .gap_1p5()
                                .child(Spinner::new().xsmall().color(theme.ring))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.ring)
                                        .child(t("Updating…", "正在更新…")),
                                ),
                        ),
                ),
            );
        }

        let info = updates.available_update()?;
        let tip = tf!(
            "{} · Click to view or install update",
            "{} · 点击查看或安装更新",
            info.detail
        );
        let trigger = Button::new("titlebar-update-trigger")
            .ghost()
            .h(px(32.))
            .px(px(10.))
            .rounded(px(10.))
            .bg(surfaces.tint)
            .border_1()
            .border_color(surfaces.accent_edge)
            .tooltip(tip)
            .accessibility_label(tf!("Update available: {}", "有可用更新：{}", info.detail))
            .child(
                row()
                    .gap_1p5()
                    .child(
                        Icon::new(gpui::assets::IconName::Sparkles)
                            .with_size(px(13.))
                            .text_color(theme.ring)
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ring)
                            .whitespace_nowrap()
                            .child(t("Update", "有更新")),
                    ),
            );

        let popover_bg = theme.popover;
        let line = surfaces.line;
        let shadow = Surfaces::pane_shadow(cx);
        let popover_w = if popover_release_notes(info).is_some() {
            px(308.)
        } else {
            px(288.)
        };
        let weak_open = cx.weak_entity();
        let weak_content = cx.weak_entity();
        let popover = Popover::new("titlebar-update-popover")
            .anchor(Anchor::TopRight)
            .offset(px(6.))
            .p_0()
            .w(popover_w)
            .bg(popover_bg)
            .rounded(px(14.))
            .border_1()
            .border_color(line)
            .shadow(shadow)
            .on_open_change(move |open, window, cx| {
                let open = *open;
                let _ = weak_open.update(cx, |s, cx| {
                    s.set_browser_overlay_open("titlebar-update", open, window, cx);
                });
            })
            .trigger(trigger)
            .content(move |_, _, cx| {
                let popover = cx.weak_entity();
                if let Some(workspace) = weak_content.upgrade() {
                    workspace
                        .read(cx)
                        .update_popover_panel(weak_content.clone(), popover, cx)
                } else {
                    div()
                }
            });

        let enter_key = SharedString::from(format!(
            "titlebar-update-enter-{}",
            update_notification_key(info)
        ));
        Some(
            div()
                .flex_shrink_0()
                .child(div().child(popover).with_animation(
                    enter_key,
                    Animation::new(Duration::from_millis(220)),
                    |el, t| {
                        let ease = 1. - (1. - t).powi(3);
                        el.mt(px(-3. * (1. - ease))).opacity(ease)
                    },
                )),
        )
    }

    fn update_popover_panel(
        &self,
        weak: WeakEntity<Self>,
        popover: WeakEntity<PopoverState>,
        cx: &App,
    ) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let theme = cx.theme();
        let updates = &self.settings.updates;
        let Some(info) = updates.available_update() else {
            return col()
                .w_full()
                .p_4()
                .child(hint(t("You're up to date.", "当前已是最新版本。"), cx));
        };

        let busy = updates.checking || updates.installing;
        let can_install = info.artifact.is_some();
        let release_url = info.release_url.clone();
        let notes = popover_release_notes(info).map(str::to_owned);
        let version_line = popover_version_summary(info);
        let subtitle = if !can_install {
            Some(
                t(
                    "No installer available for this version yet",
                    "该版本暂未提供安装包",
                )
                .to_owned(),
            )
        } else {
            info.published_at.as_deref().map(|time| {
                let formatted = format_popover_time(time);
                if info.channel == UpdateChannel::Local {
                    tf!("Built {formatted}", "构建于 {formatted}")
                } else {
                    tf!("Released {formatted}", "发布于 {formatted}")
                }
            })
        };
        let weak_install = weak.clone();
        let popover_install = popover.clone();
        let weak_settings = weak;
        let popover_settings = popover;

        col()
            .w_full()
            .p_4()
            .gap_3()
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .gap_2()
                    .child(
                        row()
                            .gap_1p5()
                            .min_w_0()
                            .child(
                                Icon::new(gpui::assets::IconName::Sparkles)
                                    .with_size(px(14.))
                                    .text_color(theme.ring)
                                    .flex_shrink_0(),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(t("Update available", "发现可用更新")),
                            ),
                    )
                    .child(
                        div()
                            .px_1p5()
                            .py(px(1.))
                            .rounded_full()
                            .bg(surfaces.tint)
                            .border_1()
                            .border_color(surfaces.accent_edge)
                            .text_size(px(10.))
                            .line_height(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ring)
                            .flex_shrink_0()
                            .child(info.channel.label()),
                    ),
            )
            .child(
                col()
                    .w_full()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .truncate()
                            .child(version_line),
                    )
                    .when_some(subtitle, |c, text| {
                        c.child(div().text_xs().text_color(surfaces.sub).child(text))
                    }),
            )
            .when_some(notes, |c, notes| {
                c.child(
                    scroll_edges::VerticalScroll::new(
                        div()
                            .id("titlebar-update-release-notes")
                            .w_full()
                            .p_2p5()
                            .rounded(px(8.))
                            .bg(surfaces.inset)
                            .border_1()
                            .border_color(surfaces.line)
                            .text_xs()
                            .line_height(px(18.))
                            .whitespace_normal()
                            .text_color(surfaces.soft)
                            .child(notes),
                    )
                    .max_h(px(112.))
                    .scrollbar(),
                )
            })
            .child(
                row()
                    .w_full()
                    .pt_1()
                    .justify_between()
                    .gap_2()
                    .child(div().when(can_install, |d| {
                        d.child(
                            Button::new("titlebar-install-update")
                                .primary()
                                .small()
                                .rounded(px(8.))
                                .label(install_label())
                                .disabled(busy)
                                .on_click(move |_, window, cx| {
                                    let _ = popover_install.update(cx, |state, cx| {
                                        state.dismiss(window, cx);
                                    });
                                    let _ = weak_install.update(cx, |s, cx| {
                                        s.install_available_update(window, cx);
                                    });
                                }),
                        )
                    }))
                    .child(
                        row()
                            .gap_1()
                            .when_some(release_url, |r, url| {
                                r.child(
                                    Button::new("titlebar-open-release-url")
                                        .ghost()
                                        .small()
                                        .rounded(px(8.))
                                        .label(t("Release page", "发布页"))
                                        .on_click(move |_, _, cx| {
                                            cx.open_url(&url);
                                        }),
                                )
                            })
                            .child(
                                Button::new("titlebar-open-update-settings")
                                    .ghost()
                                    .small()
                                    .rounded(px(8.))
                                    .label(t("Settings", "设置"))
                                    .on_click(move |_, window, cx| {
                                        let _ = popover_settings.update(cx, |state, cx| {
                                            state.dismiss(window, cx);
                                        });
                                        let _ = weak_settings.update(cx, |s, cx| {
                                            s.open_about_settings(window, cx);
                                        });
                                    }),
                            ),
                    ),
            )
    }

    pub(super) fn update_section(&self, cx: &Context<Self>) -> Div {
        let surfaces = Surfaces::new(cx);
        let theme = cx.theme();
        let updates = &self.settings.updates;
        let channel = updates.config.channel;
        let busy = updates.checking || updates.installing;
        let can_install = matches!(
            updates.result.as_ref(),
            Some(Ok(info)) if info.has_update && info.artifact.is_some()
        );

        let channel_buttons = row()
            .gap_1p5()
            .children(UpdateChannel::ALL.iter().map(|&choice| {
                let selected = channel == choice;
                Button::new(SharedString::from(format!(
                    "update-channel-{}",
                    choice.label()
                )))
                .ghost()
                .small()
                .rounded(px(8.))
                .border_1()
                .border_color(if selected {
                    surfaces.accent_edge
                } else {
                    surfaces.line
                })
                .when(selected, |b| b.bg(surfaces.tint))
                .disabled(busy)
                .child(
                    div()
                        .text_xs()
                        .font_weight(if selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if selected {
                            theme.foreground
                        } else {
                            surfaces.sub
                        })
                        .child(choice.label()),
                )
                .on_click(cx.listener(move |s, _, _, cx| s.set_update_channel(choice, cx)))
            }));

        let action_buttons = row()
            .gap_2()
            .when(can_install, |r| {
                r.child(
                    Button::new("install-update")
                        .primary()
                        .small()
                        .rounded(px(8.))
                        .loading(updates.installing)
                        .disabled(busy)
                        .label(if updates.installing {
                            t("Updating…", "正在更新…")
                        } else {
                            install_label()
                        })
                        .accessibility_label(install_label())
                        .on_click(cx.listener(|s, _, w, cx| s.install_available_update(w, cx))),
                )
            })
            .child(
                Button::new("check-updates")
                    .outline()
                    .small()
                    .rounded(px(8.))
                    .icon(IconName::RefreshCw)
                    .loading(updates.checking)
                    .disabled(busy)
                    .label(if updates.checking {
                        t("Checking…", "检查中…")
                    } else {
                        t("Check for Updates", "检查更新")
                    })
                    .accessibility_label(t("Check for Updates", "检查更新"))
                    .on_click(cx.listener(|s, _, _, cx| s.check_for_updates(cx))),
            );

        let local_dir_row = (channel == UpdateChannel::Local).then(|| {
            col()
                .w_full()
                .py_3()
                .gap_2()
                .border_t_1()
                .border_color(theme.border)
                .child(
                    col()
                        .gap_1()
                        .child(option_label(t("Local update directory", "本地更新目录")))
                        .child(hint(
                            t(
                                "Supports update manifest, yi-code*.zip, or yi-code.exe / yi.exe",
                                "支持更新清单、yi-code*.zip 或 yi-code.exe / yi.exe",
                            ),
                            cx,
                        )),
                )
                .child(
                    row()
                        .w_full()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&updates.local_dir_input).h(px(34.))),
                        )
                        .child(
                            Button::new("browse-update-dir")
                                .outline()
                                .small()
                                .h(px(34.))
                                .rounded(px(8.))
                                .label(t("Browse…", "浏览…"))
                                .accessibility_label(t(
                                    "Browse for local update directory",
                                    "浏览选择本地更新目录",
                                ))
                                .disabled(busy)
                                .on_click(
                                    cx.listener(|s, _, w, cx| s.browse_update_local_dir(w, cx)),
                                ),
                        ),
                )
        });

        let status_block: Option<Div> = if updates.checking {
            Some(
                row()
                    .w_full()
                    .py_3()
                    .gap_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(Spinner::new().xsmall().color(theme.ring))
                    .child(div().text_xs().text_color(surfaces.sub).child(tf!(
                        "Checking for updates from \"{}\" channel…",
                        "正在从「{}」渠道检查更新…",
                        channel.label()
                    ))),
            )
        } else if updates.installing {
            Some(
                row()
                    .w_full()
                    .py_3()
                    .gap_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(Spinner::new().xsmall().color(theme.ring))
                    .child(div().text_xs().text_color(surfaces.sub).child(t(
                        "Downloading and verifying update package…",
                        "正在下载并校验更新包…",
                    ))),
            )
        } else {
            updates.result.as_ref().map(|res| match res {
                Ok(info) if info.has_update => {
                    let release_url = info.release_url.clone();
                    let can_install_now = info.artifact.is_some();
                    col()
                        .w_full()
                        .py_3()
                        .gap_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(
                            col()
                                .w_full()
                                .p_3()
                                .gap_2()
                                .rounded(px(10.))
                                .bg(surfaces.tint)
                                .border_1()
                                .border_color(surfaces.accent_edge)
                                .child(
                                    row()
                                        .w_full()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            row()
                                                .gap_1p5()
                                                .min_w_0()
                                                .child(
                                                    Icon::new(gpui::assets::IconName::Sparkles)
                                                        .with_size(px(14.))
                                                        .text_color(theme.ring)
                                                        .flex_shrink_0(),
                                                )
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(theme.foreground)
                                                        .child(info.detail.clone()),
                                                ),
                                        )
                                        .when_some(info.published_at.as_ref(), |r, time| {
                                            r.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(surfaces.sub)
                                                    .flex_shrink_0()
                                                    .child(time.clone()),
                                            )
                                        }),
                                )
                                .child(div().text_xs().text_color(surfaces.sub).child(tf!(
                                    "Source: {} · Current v{} → {}",
                                    "来源：{} · 当前 v{} → {}",
                                    info.source_label,
                                    info.current_version,
                                    info.latest_version
                                )))
                                .when_some(info.notes.as_ref(), |c, notes| {
                                    c.child(
                                        scroll_edges::VerticalScroll::new(
                                            div()
                                                .id("update-release-notes")
                                                .w_full()
                                                .p_2p5()
                                                .rounded(px(8.))
                                                .bg(surfaces.inset)
                                                .border_1()
                                                .border_color(surfaces.line)
                                                .text_xs()
                                                .line_height(px(18.))
                                                .whitespace_normal()
                                                .text_color(surfaces.soft)
                                                .child(notes.clone()),
                                        )
                                        .max_h(px(140.))
                                        .scrollbar(),
                                    )
                                })
                                .when(can_install_now || release_url.is_some(), |c| {
                                    c.child(
                                        row()
                                            .pt_1()
                                            .gap_2()
                                            .when(can_install_now, |r| {
                                                r.child(
                                                    Button::new("install-update-card")
                                                        .primary()
                                                        .small()
                                                        .rounded(px(8.))
                                                        .label(install_label())
                                                        .disabled(busy)
                                                        .on_click(cx.listener(|s, _, w, cx| {
                                                            s.install_available_update(w, cx)
                                                        })),
                                                )
                                            })
                                            .when_some(release_url, |r, url| {
                                                r.child(
                                                    Button::new("open-release-url")
                                                        .ghost()
                                                        .small()
                                                        .rounded(px(8.))
                                                        .icon(gpui::assets::IconName::ExternalLink)
                                                        .label(t("View release page", "查看发布页"))
                                                        .on_click(move |_, _, cx| {
                                                            cx.open_url(&url);
                                                        }),
                                                )
                                            }),
                                    )
                                }),
                        )
                }
                Ok(info) => {
                    let checked_time = updates
                        .checked_at
                        .map(|t| format!(" · {}", t.format("%H:%M:%S")))
                        .unwrap_or_default();
                    row()
                        .w_full()
                        .py_3()
                        .gap_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(
                            Icon::new(gpui::assets::IconName::CircleCheck)
                                .with_size(px(14.))
                                .text_color(surfaces.positive_badge_fg)
                                .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(surfaces.soft)
                                .child(format!("{}{checked_time}", info.detail)),
                        )
                }
                Err(error) => div()
                    .w_full()
                    .py_3()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(error_message("update-check-error", error, cx)),
            })
        };

        col()
            .px_4()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(surfaces.card)
            .child(
                settings_row(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            row()
                                .gap_2()
                                .child(option_label(t("Software updates", "软件更新")))
                                .child(
                                    div()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(surfaces.tint)
                                        .border_1()
                                        .border_color(surfaces.accent_edge)
                                        .text_size(px(10.))
                                        .line_height(px(13.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.ring)
                                        .child(tf!("{} channel", "{}渠道", channel.label())),
                                ),
                        )
                        .child(hint(
                            tf!(
                                "Current version v{}",
                                "当前版本 v{}",
                                updater::current_version()
                            ),
                            cx,
                        )),
                    action_buttons,
                )
                .min_h(px(64.)),
            )
            .child(
                option_row_with_hint(
                    t("Update channel", "更新渠道"),
                    channel.description(),
                    channel_buttons,
                    cx,
                )
                .border_t_1()
                .border_color(theme.border),
            )
            .children(local_dir_row)
            .children(status_block)
    }
}
