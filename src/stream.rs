pub mod worker;

use crate::{
    shells::{DetectedShell, TerminalShell},
    terminal::{Emulator, Screen, TerminalTheme},
};
use anyhow::{Context, Result, ensure};
use ghostty_vt::{
    key::{Action, Encoder, Event, Key, Mods},
    selection::gesture::Autoscroll,
};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{Arc, mpsc as std_mpsc},
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::{MissedTickBehavior, interval, timeout},
};
use uuid::Uuid;
use worker::{ClientMsg, Open, ServerMsg};
use yi_session::i18n::t;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalService {
    pub port: u16,
    pub url: String,
    pub process_name: String,
}

#[derive(Clone, Default)]
pub struct Update {
    pub screen: Option<Arc<Screen>>,
    pub status: Status,
    pub busy: bool,
    pub services: Vec<LocalService>,
}

#[derive(Clone, Default)]
pub enum Status {
    #[default]
    Starting,
    Running,
    Exited(String),
}

pub enum Input {
    Key {
        keystroke: gpui::Keystroke,
        repeat: bool,
    },
    Scroll(i32),
    ScrollTo(u64),
    ScrollToBottom,
    SelectPress {
        x: f32,
        y: f32,
        click_count: usize,
        shift: bool,
        alt: bool,
    },
    SelectDrag {
        x: f32,
        y: f32,
        alt: bool,
    },
    SelectRelease {
        coords: Option<(f32, f32)>,
    },
    SelectAll,
    ClearSelection,
    Paste(String),
    Text(String),
}

impl Input {
    pub fn clipboard(text: &str) -> Result<Self> {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let body = normalized.trim_end_matches('\n');
        ensure!(
            !body
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t'),
            t(
                "Pasted text contains terminal control characters",
                "粘贴文本含有终端控制字符",
            )
        );
        Ok(Self::Paste(body.into()))
    }
}

#[derive(Clone)]
pub struct Channel(mpsc::Sender<Input>);

impl Channel {
    pub fn send(&self, event: Input) -> Result<()> {
        self.0.try_send(event).context(t(
            "Terminal exited or input queue is full",
            "终端已退出或输入队列已满",
        ))
    }

    pub fn same_session(&self, other: &Self) -> bool {
        self.0.same_channel(&other.0)
    }

    #[cfg(test)]
    pub fn test_channel() -> (Self, mpsc::Receiver<Input>) {
        let (tx, rx) = mpsc::channel(64);
        (Self(tx), rx)
    }
}

enum StopMode {
    Detach,
    Terminate,
}

enum LaunchMode {
    Spawn {
        dir: PathBuf,
        shell: Option<DetectedShell>,
        preferred: TerminalShell,
        state_path: PathBuf,
    },
    Attach,
}

enum RunOutcome {
    Detached,
    Exited(String),
}

pub struct Session {
    pub worker_id: Uuid,
    pub shell: TerminalShell,
    pub shell_name: String,
    pub channel: Channel,
    pub size: watch::Sender<Option<(u16, u16)>>,
    pub updates: watch::Receiver<Update>,
    pub theme: watch::Sender<TerminalTheme>,
    stop: Option<oneshot::Sender<StopMode>>,
    stopped_ack: Option<std_mpsc::Receiver<()>>,
}

impl Session {
    pub fn start(
        dir: PathBuf,
        theme: TerminalTheme,
        shell: Option<DetectedShell>,
        preferred: TerminalShell,
        state_path: PathBuf,
    ) -> Self {
        let worker_id = Uuid::new_v4();
        let shell_kind = shell.as_ref().map_or(preferred, |detected| detected.kind);
        let shell_name = shell
            .as_ref()
            .map_or_else(|| preferred.label(), |detected| detected.name)
            .to_owned();
        Self::launch(
            worker_id,
            shell_kind,
            shell_name,
            theme,
            LaunchMode::Spawn {
                dir,
                shell,
                preferred,
                state_path,
            },
        )
    }

    pub fn attach(
        worker_id: Uuid,
        theme: TerminalTheme,
        shell: TerminalShell,
        shell_name: String,
    ) -> Self {
        Self::launch(worker_id, shell, shell_name, theme, LaunchMode::Attach)
    }

    fn launch(
        worker_id: Uuid,
        shell: TerminalShell,
        shell_name: String,
        theme: TerminalTheme,
        mode: LaunchMode,
    ) -> Self {
        let (input, keys) = mpsc::channel(256);
        let (size, dimensions) = watch::channel(None);
        let (updates, receiver) = watch::channel(Update::default());
        let (theme, appearance) = watch::channel(theme);
        let (stop, stopped) = oneshot::channel();
        let (ack_tx, ack_rx) = std_mpsc::channel();
        std::thread::Builder::new()
            .name("terminal-client".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .context(t("Failed to start terminal thread", "无法启动终端线程"))
                    .and_then(|runtime| {
                        runtime.block_on(run(
                            worker_id, mode, keys, dimensions, appearance, &updates, stopped,
                        ))
                    });
                match result {
                    Ok(RunOutcome::Detached) => {}
                    Ok(RunOutcome::Exited(message)) => {
                        updates.send_modify(|update| {
                            update.status = Status::Exited(message);
                            update.busy = false;
                            update.services.clear();
                        });
                    }
                    Err(error) => {
                        let message = format!("{error:#}");
                        updates.send_modify(|update| {
                            update.status = Status::Exited(message);
                            update.busy = false;
                            update.services.clear();
                        });
                    }
                }
                let _ = ack_tx.send(());
            })
            .unwrap_or_else(|error| {
                panic!(
                    "{}: {error:?}",
                    t(
                        "Failed to create terminal client thread",
                        "无法创建终端客户端线程"
                    )
                )
            });
        Self {
            worker_id,
            shell,
            shell_name,
            channel: Channel(input),
            size,
            updates: receiver,
            theme,
            stop: Some(stop),
            stopped_ack: Some(ack_rx),
        }
    }

    pub fn detach(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(StopMode::Detach);
        }
    }

    pub fn terminate(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(StopMode::Terminate);
        }
    }

    pub fn wait_stopped(&mut self, deadline: Instant) {
        if let Some(ack) = self.stopped_ack.take() {
            let _ = ack.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        }
    }

    #[cfg(test)]
    pub fn mock_for_test(worker_id: Uuid, shell_name: &str, update: Update) -> Self {
        let (input, _keys) = mpsc::channel(8);
        let (size, _dimensions) = watch::channel(None);
        let (_updates, receiver) = watch::channel(update);
        let (theme, _appearance) = watch::channel(TerminalTheme {
            dark: true,
            foreground: 0xffffff,
            background: 0x000000,
            cursor: 0xffffff,
        });
        Self {
            worker_id,
            shell: TerminalShell::Pwsh,
            shell_name: shell_name.to_owned(),
            channel: Channel(input),
            size,
            updates: receiver,
            theme,
            stop: None,
            stopped_ack: None,
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(StopMode::Terminate);
        }
    }
}

const DEFAULT_TERMINAL_SIZE: (u16, u16) = (80, 24);

fn clamp_dimensions((cols, rows): (u16, u16)) -> (u16, u16) {
    (cols.max(2), rows.max(2))
}

/// Replay worker history at the remote dimensions it was recorded with, then
/// immediately reconcile `emulator` back to the UI's latest `desired_size` so
/// an older `ServerMsg::History` can never revert a newer `ClientMsg::Resize`.
/// Returns `Some(target)` when the worker must also be resized to `target`.
fn reconcile_history_size(
    emulator: &mut Emulator,
    emulator_size: &mut (u16, u16),
    desired_size: Option<(u16, u16)>,
    remote_cols: u16,
    remote_rows: u16,
    data: &[u8],
) -> Result<Option<(u16, u16)>> {
    let remote = clamp_dimensions((remote_cols, remote_rows));
    if !data.is_empty() {
        if *emulator_size != remote {
            emulator.resize(remote.0, remote.1)?;
            *emulator_size = remote;
        }
        // 回放历史时不回传 PtyWrite 响应，避免重复触发终端查询输入。
        let _ = emulator.feed(data);
    }
    let target = desired_size.unwrap_or(remote);
    if *emulator_size != target {
        emulator.resize(target.0, target.1)?;
        *emulator_size = target;
    }
    Ok((remote != target).then_some(target))
}

async fn run(
    worker_id: Uuid,
    mode: LaunchMode,
    mut keys: mpsc::Receiver<Input>,
    mut dimensions: watch::Receiver<Option<(u16, u16)>>,
    mut theme: watch::Receiver<TerminalTheme>,
    updates: &watch::Sender<Update>,
    mut stopped: oneshot::Receiver<StopMode>,
) -> Result<RunOutcome> {
    let mut pending_stop: Option<StopMode> = None;
    let pipe = {
        let dimensions_ref = &mut dimensions;
        let connect_fut = async move {
            match mode {
                LaunchMode::Spawn {
                    dir,
                    shell,
                    preferred,
                    state_path,
                } => {
                    let detected = match shell {
                        Some(detected) => detected,
                        None => crate::shells::resolve(preferred)?,
                    };
                    let mut stream = worker::connect_pipe(worker_id).await?;
                    // Sample the latest UI viewport measurement right after the worker
                    // process starts so ConPTY opens directly at the real pane width.
                    let open_size = (*dimensions_ref.borrow_and_update())
                        .map(clamp_dimensions)
                        .unwrap_or(DEFAULT_TERMINAL_SIZE);
                    let open = Open {
                        dir,
                        shell_path: detected.path,
                        shell_name: detected.name.to_owned(),
                        args: detected.args.iter().map(|s| (*s).to_owned()).collect(),
                        env: detected
                            .env
                            .iter()
                            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                            .collect(),
                        cols: open_size.0,
                        rows: open_size.1,
                        state_path,
                    };
                    worker::send_open(&mut stream, &open).await?;
                    Ok(stream)
                }
                LaunchMode::Attach => worker::connect_existing(worker_id).await,
            }
        };

        tokio::pin!(connect_fut);
        loop {
            tokio::select! {
                connected = &mut connect_fut => break connected?,
                stop = &mut stopped, if pending_stop.is_none() => {
                    let mode = stop.unwrap_or(StopMode::Terminate);
                    if matches!(mode, StopMode::Terminate) {
                        return Ok(RunOutcome::Exited(t("Terminal closed", "终端已关闭").into()));
                    }
                    pending_stop = Some(mode);
                }
            }
        }
    };

    let (mut pipe_reader, mut pipe_writer) = tokio::io::split(pipe);
    if matches!(pending_stop, Some(StopMode::Detach)) {
        let _ = worker::write_client_msg(&mut pipe_writer, &ClientMsg::Detach).await;
        let _ = timeout(Duration::from_secs(2), async {
            while let Ok(msg) = worker::read_server_msg(&mut pipe_reader).await {
                if matches!(msg, ServerMsg::Detached) {
                    break;
                }
            }
        })
        .await;
        return Ok(RunOutcome::Detached);
    }

    let mut desired_size = (*dimensions.borrow_and_update()).map(clamp_dimensions);
    let mut emulator_size = desired_size.unwrap_or(DEFAULT_TERMINAL_SIZE);
    let mut emulator = Emulator::new(emulator_size.0, emulator_size.1, *theme.borrow_and_update())?;
    let mut encoder = Encoder::new()?;
    let mut event = Event::new()?;
    let mut tick = interval(Duration::from_millis(16));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut autoscroll_tick = interval(Duration::from_millis(40));
    autoscroll_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut active_autoscroll: Option<(f32, f32, bool)> = None;
    let mut dirty = false;
    let mut busy = false;
    let mut services: Vec<LocalService> = Vec::new();
    let mut server_msg = Box::pin(worker::read_server_msg(&mut pipe_reader));

    loop {
        tokio::select! {
            stop = &mut stopped => {
                drop(server_msg);
                match stop.unwrap_or(StopMode::Terminate) {
                    StopMode::Detach => {
                        let _ = worker::write_client_msg(&mut pipe_writer, &ClientMsg::Detach).await;
                        let _ = timeout(Duration::from_secs(2), async {
                            while let Ok(msg) = worker::read_server_msg(&mut pipe_reader).await {
                                if matches!(msg, ServerMsg::Detached) {
                                    break;
                                }
                            }
                        })
                        .await;
                        return Ok(RunOutcome::Detached);
                    }
                    StopMode::Terminate => {
                        let _ = timeout(
                            Duration::from_millis(500),
                            worker::write_client_msg(&mut pipe_writer, &ClientMsg::Terminate),
                        )
                        .await;
                        return Ok(RunOutcome::Exited(t("Terminal closed", "终端已关闭").into()));
                    }
                }
            }
            msg = &mut server_msg => {
                drop(server_msg);
                match msg {
                    Ok(ServerMsg::History { cols, rows, data }) => {
                        if let Some(target) = reconcile_history_size(
                            &mut emulator,
                            &mut emulator_size,
                            desired_size,
                            cols,
                            rows,
                            &data,
                        )? {
                            worker::write_client_msg(
                                &mut pipe_writer,
                                &ClientMsg::Resize {
                                    cols: target.0,
                                    rows: target.1,
                                },
                            )
                            .await?;
                        }
                        dirty = true;
                    }
                    Ok(ServerMsg::Output(bytes)) => {
                        let reply = emulator.feed(&bytes);
                        if !reply.is_empty() {
                            worker::write_client_msg(&mut pipe_writer, &ClientMsg::Input(reply)).await?;
                        }
                        dirty = true;
                    }
                    Ok(ServerMsg::Exited(reason)) => {
                        if let Ok(screen) = emulator.screen() {
                            updates.send_replace(Update {
                                screen: Some(Arc::new(screen)),
                                status: Status::Exited(reason.clone()),
                                busy: false,
                                services: Vec::new(),
                            });
                        }
                        return Ok(RunOutcome::Exited(reason));
                    }
                    Ok(ServerMsg::Detached) => return Ok(RunOutcome::Detached),
                    Ok(ServerMsg::Activity(next_busy)) => {
                        busy = next_busy;
                        updates.send_modify(|update| update.busy = next_busy);
                    }
                    Ok(ServerMsg::Services(next_services)) => {
                        services = next_services.clone();
                        updates.send_modify(|update| update.services = next_services);
                    }
                    Err(_) => {
                        return Ok(RunOutcome::Exited(
                            t("Terminal connection lost", "终端连接已断开").into(),
                        ));
                    }
                }
                server_msg = Box::pin(worker::read_server_msg(&mut pipe_reader));
            }
            _ = tick.tick() => {
                if dirty {
                    updates.send_replace(Update {
                        screen: Some(Arc::new(emulator.screen()?)),
                        status: Status::Running,
                        busy,
                        services: services.clone(),
                    });
                    dirty = false;
                }
            }
            _ = autoscroll_tick.tick(), if active_autoscroll.is_some() => {
                if let Some((x, y, alt)) = active_autoscroll {
                    match emulator.select_autoscroll(x, y, alt) {
                        Ok(Autoscroll::Up | Autoscroll::Down) => {}
                        _ => active_autoscroll = None,
                    }
                    if let Ok(screen) = emulator.screen() {
                        updates.send_replace(Update {
                            screen: Some(Arc::new(screen)),
                            status: Status::Running,
                            busy,
                            services: services.clone(),
                        });
                        dirty = false;
                    }
                }
            }
            change = dimensions.changed() => {
                change?;
                let Some(raw) = *dimensions.borrow_and_update() else {
                    continue;
                };
                let next = clamp_dimensions(raw);
                desired_size = Some(next);
                if emulator_size != next {
                    worker::write_client_msg(
                        &mut pipe_writer,
                        &ClientMsg::Resize {
                            cols: next.0,
                            rows: next.1,
                        },
                    )
                    .await?;
                    emulator.resize(next.0, next.1)?;
                    emulator_size = next;
                    dirty = true;
                }
            }
            change = theme.changed() => {
                change?;
                emulator.set_theme(*theme.borrow_and_update())?;
                dirty = true;
            }
            key = keys.recv() => {
                let Some(key) = key else {
                    return Ok(RunOutcome::Exited(t("Terminal closed", "终端已关闭").into()));
                };
                let bytes = match key {
                    Input::Key { keystroke, repeat } => encode_key(&mut encoder, &mut event, &emulator, keystroke, repeat)?,
                    Input::Text(text) => text.into_bytes(),
                    Input::Paste(text) => {
                        active_autoscroll = None;
                        let _ = emulator.clear_selection();
                        emulator.paste(text)?
                    }
                    Input::Scroll(lines) => {
                        emulator.scroll(lines);
                        if let Ok(screen) = emulator.screen() {
                            updates.send_replace(Update {
                                screen: Some(Arc::new(screen)),
                                status: Status::Running,
                                busy,
                                services: services.clone(),
                            });
                            dirty = false;
                        } else {
                            dirty = true;
                        }
                        continue;
                    }
                    Input::ScrollTo(offset) => {
                        emulator.scroll_to_offset(offset);
                        if let Ok(screen) = emulator.screen() {
                            updates.send_replace(Update {
                                screen: Some(Arc::new(screen)),
                                status: Status::Running,
                                busy,
                                services: services.clone(),
                            });
                            dirty = false;
                        } else {
                            dirty = true;
                        }
                        continue;
                    }
                    Input::ScrollToBottom => {
                        emulator.scroll_to_bottom();
                        if let Ok(screen) = emulator.screen() {
                            updates.send_replace(Update {
                                screen: Some(Arc::new(screen)),
                                status: Status::Running,
                                busy,
                                services: services.clone(),
                            });
                            dirty = false;
                        } else {
                            dirty = true;
                        }
                        continue;
                    }
                    Input::SelectPress {
                        x,
                        y,
                        click_count,
                        shift,
                        alt,
                    } => {
                        active_autoscroll = None;
                        let _ = emulator.select_press(x, y, click_count, shift, alt);
                        if let Ok(screen) = emulator.screen() {
                            updates.send_replace(Update {
                                screen: Some(Arc::new(screen)),
                                status: Status::Running,
                                busy,
                                services: services.clone(),
                            });
                            dirty = false;
                        } else {
                            dirty = true;
                        }
                        continue;
                    }
                    Input::SelectDrag { x, y, alt } => {
                        active_autoscroll = match emulator.select_drag(x, y, alt) {
                            Ok(Autoscroll::Up | Autoscroll::Down) => Some((x, y, alt)),
                            _ => None,
                        };
                        if let Ok(screen) = emulator.screen() {
                            updates.send_replace(Update {
                                screen: Some(Arc::new(screen)),
                                status: Status::Running,
                                busy,
                                services: services.clone(),
                            });
                            dirty = false;
                        } else {
                            dirty = true;
                        }
                        continue;
                    }
                    Input::SelectRelease { coords } => {
                        active_autoscroll = None;
                        let _ = emulator.select_release(coords);
                        dirty = true;
                        continue;
                    }
                    Input::SelectAll => {
                        active_autoscroll = None;
                        let _ = emulator.select_all();
                        if let Ok(screen) = emulator.screen() {
                            updates.send_replace(Update {
                                screen: Some(Arc::new(screen)),
                                status: Status::Running,
                                busy,
                                services: services.clone(),
                            });
                            dirty = false;
                        } else {
                            dirty = true;
                        }
                        continue;
                    }
                    Input::ClearSelection => {
                        active_autoscroll = None;
                        let _ = emulator.clear_selection();
                        if let Ok(screen) = emulator.screen() {
                            updates.send_replace(Update {
                                screen: Some(Arc::new(screen)),
                                status: Status::Running,
                                busy,
                                services: services.clone(),
                            });
                            dirty = false;
                        } else {
                            dirty = true;
                        }
                        continue;
                    }
                };
                if !bytes.is_empty() {
                    emulator.scroll_to_bottom();
                    worker::write_client_msg(&mut pipe_writer, &ClientMsg::Input(bytes)).await?;
                    dirty = true;
                }
            }
        }
    }
}

fn encode_key(
    encoder: &mut Encoder,
    event: &mut Event,
    emulator: &Emulator,
    stroke: gpui::Keystroke,
    repeat: bool,
) -> Result<Vec<u8>> {
    let mut mods = Mods::empty();
    mods.set(Mods::CTRL, stroke.modifiers.control);
    mods.set(Mods::ALT, stroke.modifiers.alt);
    mods.set(Mods::SHIFT, stroke.modifiers.shift);
    mods.set(Mods::SUPER, stroke.modifiers.platform);
    let consumed = if stroke.key_char.is_some() {
        mods & Mods::SHIFT
    } else {
        Mods::empty()
    };
    let mut chars = stroke.key.chars();
    let codepoint = chars
        .next()
        .filter(|_| chars.next().is_none())
        .unwrap_or('\0');
    event
        .set_action(if repeat {
            Action::Repeat
        } else {
            Action::Press
        })
        .set_key(key_code(&stroke.key))
        .set_mods(mods)
        .set_consumed_mods(consumed)
        .set_unshifted_codepoint(codepoint)
        .set_utf8(stroke.key_char);
    encoder.set_options_from_terminal(emulator.terminal());
    let mut bytes = Vec::new();
    encoder.encode_to_vec(event, &mut bytes)?;
    Ok(bytes)
}

fn key_code(name: &str) -> Key {
    const LETTERS: [Key; 26] = [
        Key::A,
        Key::B,
        Key::C,
        Key::D,
        Key::E,
        Key::F,
        Key::G,
        Key::H,
        Key::I,
        Key::J,
        Key::K,
        Key::L,
        Key::M,
        Key::N,
        Key::O,
        Key::P,
        Key::Q,
        Key::R,
        Key::S,
        Key::T,
        Key::U,
        Key::V,
        Key::W,
        Key::X,
        Key::Y,
        Key::Z,
    ];
    const DIGITS: [Key; 10] = [
        Key::Digit0,
        Key::Digit1,
        Key::Digit2,
        Key::Digit3,
        Key::Digit4,
        Key::Digit5,
        Key::Digit6,
        Key::Digit7,
        Key::Digit8,
        Key::Digit9,
    ];
    const FUNCTIONS: [Key; 12] = [
        Key::F1,
        Key::F2,
        Key::F3,
        Key::F4,
        Key::F5,
        Key::F6,
        Key::F7,
        Key::F8,
        Key::F9,
        Key::F10,
        Key::F11,
        Key::F12,
    ];
    match name.as_bytes() {
        [letter @ b'a'..=b'z'] => return LETTERS[usize::from(letter - b'a')],
        [digit @ b'0'..=b'9'] => return DIGITS[usize::from(digit - b'0')],
        _ => {}
    }
    if let Some(index) = name.strip_prefix('f').and_then(|n| n.parse::<usize>().ok()) {
        return FUNCTIONS
            .get(index.wrapping_sub(1))
            .copied()
            .unwrap_or(Key::Unidentified);
    }
    match name {
        "enter" => Key::Enter,
        "escape" => Key::Escape,
        "backspace" => Key::Backspace,
        "delete" => Key::Delete,
        "insert" => Key::Insert,
        "up" => Key::ArrowUp,
        "down" => Key::ArrowDown,
        "left" => Key::ArrowLeft,
        "right" => Key::ArrowRight,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        "tab" => Key::Tab,
        "space" | " " => Key::Space,
        "-" => Key::Minus,
        "=" => Key::Equal,
        "[" => Key::BracketLeft,
        "]" => Key::BracketRight,
        "\\" => Key::Backslash,
        ";" => Key::Semicolon,
        "'" => Key::Quote,
        "," => Key::Comma,
        "." => Key::Period,
        "/" => Key::Slash,
        "`" => Key::Backquote,
        _ => Key::Unidentified,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_theme() -> TerminalTheme {
        TerminalTheme {
            dark: true,
            foreground: 0xffffff,
            background: 0x101014,
            cursor: 0xc084fc,
        }
    }

    #[test]
    fn history_reconcile_preserves_newer_ui_resize_and_prevents_multiline_wrap_ghosting()
    -> Result<()> {
        // Reproduce the exact startup race:
        // 1. UI measured 85x28 and resized client emulator + worker to (85, 28).
        // 2. In-flight initial ServerMsg::History { cols: 80, rows: 24, data: [] } arrives after.
        let mut emulator_size = (85, 28);
        let desired_size = Some((85, 28));
        let mut emulator = Emulator::new(emulator_size.0, emulator_size.1, test_theme())?;

        let worker_resize =
            reconcile_history_size(&mut emulator, &mut emulator_size, desired_size, 80, 24, &[])?;
        assert_eq!(emulator_size, (85, 28));
        assert_eq!(emulator.dimensions(), (85, 28));
        assert_eq!(worker_resize, Some((85, 28)));

        // Now feed PowerShell's 95-column prompt + PSReadLine prediction (wraps at col 85 -> 10 cols on row 2),
        // followed by ConPTY's 85-column erase when typing '2' (clears row 1 from col 33 and overwrites 10 spaces on row 2).
        emulator.feed(
            b"PS D:\\code\\led-slint-playback> 1..40 | % { Write-Host (\"Row {0}\" -f $_) -ForegroundColor Cyan }",
        );
        emulator.feed(b"\x1b[1;33H2\x1b[K\x1b[2;1H          \x1b[1;34H");

        let screen = emulator.screen()?;
        let lines: Vec<&str> = screen.text.lines().collect();
        assert_eq!(
            lines.first().copied(),
            Some("PS D:\\code\\led-slint-playback> 12")
        );
        assert!(
            lines.get(1).is_none_or(|line| line.trim().is_empty()),
            "second row must not retain stale wrapped prediction tail, got: {:?}",
            lines.get(1)
        );
        Ok(())
    }

    #[test]
    fn history_reconcile_replays_at_recorded_size_then_reflows_to_ui_viewport() -> Result<()> {
        let mut emulator_size = (80, 24);
        let desired_size = Some((80, 24));
        let mut emulator = Emulator::new(emulator_size.0, emulator_size.1, test_theme())?;

        // Reattaching to a background worker recorded at 110x30 while current UI pane is 80x24.
        let worker_resize = reconcile_history_size(
            &mut emulator,
            &mut emulator_size,
            desired_size,
            110,
            30,
            b"detached session history\r\nPS D:\\code\\yi-code> ",
        )?;
        assert_eq!(emulator_size, (80, 24));
        assert_eq!(emulator.dimensions(), (80, 24));
        assert_eq!(worker_resize, Some((80, 24)));
        assert!(emulator.screen()?.text.contains("detached session history"));
        Ok(())
    }

    #[test]
    fn clipboard_paste_allows_tabs_and_newlines_but_rejects_escape_sequences() {
        assert!(Input::clipboard("col1\tcol2\r\nrow2\n").is_ok());
        assert!(Input::clipboard("bad\x1b[2J").is_err());
    }
}
