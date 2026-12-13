use crate::{
    command::{assign_job, executable, process_job},
    terminal::{CELL_H, CELL_W, Emulator, Screen, TerminalTheme},
};
use anyhow::{Context, Result, ensure};
use ghostty_vt::key::{Action, Encoder, Event, Key, Mods};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::{MissedTickBehavior, interval},
};

#[derive(Clone, Default)]
pub struct Update {
    pub screen: Option<Arc<Screen>>,
    pub status: Status,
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
    Paste(String),
    Text(String),
}

impl Input {
    pub fn clipboard(text: &str) -> Result<Self> {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let body = normalized.trim_end_matches('\n');
        ensure!(
            !body.chars().any(|c| c.is_control() && c != '\n'),
            "粘贴文本含有终端控制字符"
        );
        Ok(Self::Paste(body.into()))
    }
}

#[derive(Clone)]
pub struct Channel(mpsc::Sender<Input>);

impl Channel {
    pub fn send(&self, event: Input) -> Result<()> {
        self.0.try_send(event).context("终端已退出或输入队列已满")
    }

    pub fn same_session(&self, other: &Self) -> bool {
        self.0.same_channel(&other.0)
    }
}

pub struct Session {
    pub channel: Channel,
    pub size: watch::Sender<(u16, u16)>,
    pub updates: watch::Receiver<Update>,
    pub theme: watch::Sender<TerminalTheme>,
    _stop: oneshot::Sender<()>,
}

impl Session {
    pub fn start(dir: PathBuf, theme: TerminalTheme) -> Self {
        let (input, keys) = mpsc::channel(256);
        let (size, dimensions) = watch::channel((80, 24));
        let (updates, receiver) = watch::channel(Update::default());
        let (theme, appearance) = watch::channel(theme);
        let (stop, stopped) = oneshot::channel();
        std::thread::spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .context("无法启动终端线程")
                .and_then(|runtime| {
                    runtime.block_on(run(&dir, keys, dimensions, appearance, &updates, stopped))
                });
            let message = result.unwrap_or_else(|error| format!("{error:#}"));
            updates.send_modify(|update| update.status = Status::Exited(message));
        });
        Self {
            channel: Channel(input),
            size,
            updates: receiver,
            theme,
            _stop: stop,
        }
    }
}

fn pty_size((cols, rows): (u16, u16)) -> PtySize {
    PtySize {
        cols,
        rows,
        pixel_width: cols * CELL_W as u16,
        pixel_height: rows * CELL_H as u16,
    }
}

async fn run(
    dir: &Path,
    mut keys: mpsc::Receiver<Input>,
    mut dimensions: watch::Receiver<(u16, u16)>,
    mut theme: watch::Receiver<TerminalTheme>,
    updates: &watch::Sender<Update>,
    mut stopped: oneshot::Receiver<()>,
) -> Result<String> {
    let mut command = CommandBuilder::new(executable("powershell.exe")?);
    command.args(["-NoLogo", "-NoProfile"]);
    // Keep the normalized key in the UI, but give PowerShell a regular Windows path.
    command.cwd(dunce::simplified(dir));
    let mut size = *dimensions.borrow_and_update();
    let mut emulator = Emulator::new(size.0, size.1, *theme.borrow_and_update())?;
    let mut encoder = Encoder::new()?;
    let mut event = Event::new()?;
    let job = process_job().context("无法创建终端进程作业")?;
    let pair = native_pty_system()
        .openpty(pty_size(size))
        .context("无法创建 Windows 伪终端")?;
    let mut reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;
    let (output, mut frames) = mpsc::channel(32);
    std::thread::spawn(move || {
        let mut buffer = [0; 8192];
        while let Ok(n @ 1..) = reader.read(&mut buffer) {
            if output.blocking_send(buffer[..n].to_vec()).is_err() {
                // ConPTY may flush its final frame while the master is closing.
                let _ = std::io::copy(&mut reader, &mut std::io::sink());
                break;
            }
        }
    });
    let mut child = pair
        .slave
        .spawn_command(command)
        .context("无法启动 PowerShell")?;
    drop(pair.slave);
    if let Err(error) = child
        .as_raw_handle()
        .context("缺少 PowerShell 进程句柄")
        .and_then(|process| assign_job(&job, process).context("无法管理 PowerShell 进程"))
    {
        let _ = child.kill();
        return Err(error);
    }
    let (input, mut writes) = mpsc::channel::<Vec<u8>>(256);
    std::thread::spawn(move || {
        while let Some(bytes) = writes.blocking_recv() {
            if writer.write_all(&bytes).is_err() {
                break;
            }
        }
    });
    let mut tick = interval(Duration::from_millis(16));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut dirty = true;
    let result = loop {
        tokio::select! {
            _ = &mut stopped => break Ok("终端已关闭".into()),
            frame = frames.recv() => {
                let Some(bytes) = frame else { break Ok("终端已退出".into()) };
                let reply = emulator.feed(&bytes);
                queue_write(&input, reply)?;
                dirty = true;
            }
            _ = tick.tick() => {
                if dirty {
                    updates.send_replace(Update {
                        screen: Some(Arc::new(emulator.screen()?)),
                        status: Status::Running,
                    });
                    dirty = false;
                }
                if let Some(status) = child.try_wait()? {
                    break Ok(format!("终端已退出（{}）", status.exit_code()));
                }
            }
            change = dimensions.changed() => {
                change?;
                let next = *dimensions.borrow_and_update();
                if size != next {
                    resize(&*pair.master, &mut emulator, next)?;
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
                let Some(key) = key else { break Ok("终端已关闭".into()) };
                let bytes = match key {
                    Input::Key { keystroke, repeat } => encode_key(&mut encoder, &mut event, &emulator, keystroke, repeat)?,
                    Input::Text(text) => text.into_bytes(),
                    Input::Paste(text) => emulator.paste(text)?,
                    Input::Scroll(lines) => {
                        emulator.scroll(lines);
                        dirty = true;
                        continue;
                    }
                };
                if !bytes.is_empty() {
                    emulator.scroll_to_bottom();
                    queue_write(&input, bytes)?;
                    dirty = true;
                }
            }
        }
    };
    // Drain the reader even when output is no longer rendered during shutdown.
    drop(frames);
    drop(job);
    drop(pair.master);
    result
}

fn queue_write(input: &mpsc::Sender<Vec<u8>>, bytes: Vec<u8>) -> Result<()> {
    if !bytes.is_empty() {
        input.try_send(bytes).context("终端输入队列不可用")?;
    }
    Ok(())
}

fn resize(master: &dyn MasterPty, emulator: &mut Emulator, size: (u16, u16)) -> Result<()> {
    master.resize(pty_size(size)).context("无法调整终端大小")?;
    emulator.resize(size.0, size.1)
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
