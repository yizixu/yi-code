pub mod worker;

use crate::{
    shells::{DetectedShell, TerminalShell},
    terminal::{Emulator, Screen, TerminalTheme},
};
use anyhow::{Context, Result, ensure};
use ghostty_vt::key::{Action, Encoder, Event, Key, Mods};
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
    Paste(String),
    Text(String),
}

impl Input {
    pub fn clipboard(text: &str) -> Result<Self> {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let body = normalized.trim_end_matches('\n');
        ensure!(
            !body.chars().any(|c| c.is_control() && c != '\n'),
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
    pub size: watch::Sender<(u16, u16)>,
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
        let (size, dimensions) = watch::channel((80, 24));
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
        let (size, _dimensions) = watch::channel((80, 24));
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

async fn run(
    worker_id: Uuid,
    mode: LaunchMode,
    mut keys: mpsc::Receiver<Input>,
    mut dimensions: watch::Receiver<(u16, u16)>,
    mut theme: watch::Receiver<TerminalTheme>,
    updates: &watch::Sender<Update>,
    mut stopped: oneshot::Receiver<StopMode>,
) -> Result<RunOutcome> {
    let mut size = *dimensions.borrow_and_update();
    let initial_size = size;
    let mut pending_stop: Option<StopMode> = None;
    let pipe = {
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
                        cols: initial_size.0,
                        rows: initial_size.1,
                        state_path,
                    };
                    worker::connect_new(worker_id, open).await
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

    let mut emulator = Emulator::new(size.0, size.1, *theme.borrow_and_update())?;
    let mut encoder = Encoder::new()?;
    let mut event = Event::new()?;
    let mut tick = interval(Duration::from_millis(16));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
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
                        let remote = (cols.max(2), rows.max(2));
                        if size != remote {
                            emulator.resize(remote.0, remote.1)?;
                            size = remote;
                        }
                        if !data.is_empty() {
                            // 回放历史时不回传 PtyWrite 响应，避免重复触发终端查询输入。
                            let _ = emulator.feed(&data);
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
            change = dimensions.changed() => {
                change?;
                let next = *dimensions.borrow_and_update();
                if size != next {
                    worker::write_client_msg(
                        &mut pipe_writer,
                        &ClientMsg::Resize {
                            cols: next.0,
                            rows: next.1,
                        },
                    )
                    .await?;
                    emulator.resize(next.0, next.1)?;
                    size = next;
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
                    Input::Paste(text) => emulator.paste(text)?,
                    Input::Scroll(lines) => {
                        emulator.scroll(lines);
                        dirty = true;
                        continue;
                    }
                    Input::ScrollTo(offset) => {
                        emulator.scroll_to_offset(offset);
                        dirty = true;
                        continue;
                    }
                    Input::ScrollToBottom => {
                        emulator.scroll_to_bottom();
                        dirty = true;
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
