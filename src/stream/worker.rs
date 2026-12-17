use crate::{
    command::{assign_job, job_active_processes, process_job},
    terminal::{CELL_H, CELL_W},
};
use anyhow::{Context, Result, bail, ensure};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer},
    sync::mpsc,
    time::{MissedTickBehavior, interval, sleep, timeout},
};
use uuid::Uuid;

const WORKER_FLAG: &str = "--terminal-worker";
const START_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
const MAX_HISTORY_BYTES: usize = 1024 * 1024;

const CLIENT_TAG_INPUT: u8 = 1;
const CLIENT_TAG_RESIZE: u8 = 2;
const CLIENT_TAG_DETACH: u8 = 3;
const CLIENT_TAG_TERMINATE: u8 = 4;

const SERVER_TAG_HISTORY: u8 = 1;
const SERVER_TAG_OUTPUT: u8 = 2;
const SERVER_TAG_EXITED: u8 = 3;
const SERVER_TAG_DETACHED: u8 = 4;
const SERVER_TAG_ACTIVITY: u8 = 5;

pub fn worker_id() -> Option<Uuid> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != WORKER_FLAG {
        return None;
    }
    args.next()?.to_str()?.parse().ok()
}

pub fn pipe(id: Uuid) -> String {
    format!(r"\\.\pipe\yi-code-terminal-{id}")
}

pub fn is_alive(id: Uuid) -> bool {
    Path::new(&pipe(id)).exists()
}

fn executable() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    if yi_code::cli::background::is_host() {
        return Ok(exe);
    }
    yi_code::cli::background::worker_executable(&exe)
}

#[derive(Serialize, Deserialize)]
pub(super) struct Open {
    pub dir: PathBuf,
    pub shell_path: PathBuf,
    pub shell_name: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
    pub state_path: PathBuf,
}

pub(super) enum ClientMsg {
    Input(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Detach,
    Terminate,
}

pub(super) enum ServerMsg {
    History {
        cols: u16,
        rows: u16,
        data: Vec<u8>,
    },
    Output(Vec<u8>),
    Exited(String),
    Detached,
    Activity(bool),
}

pub(super) async fn write_client_msg(
    writer: &mut (impl AsyncWriteExt + Unpin),
    msg: &ClientMsg,
) -> Result<()> {
    match msg {
        ClientMsg::Input(bytes) => write_tagged(writer, CLIENT_TAG_INPUT, bytes).await,
        ClientMsg::Resize { cols, rows } => {
            let mut payload = [0u8; 4];
            payload[..2].copy_from_slice(&cols.to_le_bytes());
            payload[2..].copy_from_slice(&rows.to_le_bytes());
            write_tagged(writer, CLIENT_TAG_RESIZE, &payload).await
        }
        ClientMsg::Detach => write_tagged(writer, CLIENT_TAG_DETACH, &[]).await,
        ClientMsg::Terminate => write_tagged(writer, CLIENT_TAG_TERMINATE, &[]).await,
    }
}

pub(super) async fn read_client_msg(
    reader: &mut (impl AsyncReadExt + Unpin),
) -> Result<ClientMsg> {
    let (tag, payload) = read_tagged(reader).await?;
    match tag {
        CLIENT_TAG_INPUT => Ok(ClientMsg::Input(payload)),
        CLIENT_TAG_RESIZE => {
            ensure!(payload.len() == 4, "终端尺寸数据长度无效");
            let cols = u16::from_le_bytes([payload[0], payload[1]]);
            let rows = u16::from_le_bytes([payload[2], payload[3]]);
            Ok(ClientMsg::Resize { cols, rows })
        }
        CLIENT_TAG_DETACH => Ok(ClientMsg::Detach),
        CLIENT_TAG_TERMINATE => Ok(ClientMsg::Terminate),
        other => bail!("未知的终端客户端消息类型：{other}"),
    }
}

pub(super) async fn write_server_msg(
    writer: &mut (impl AsyncWriteExt + Unpin),
    msg: &ServerMsg,
) -> Result<()> {
    match msg {
        ServerMsg::History { cols, rows, data } => {
            let mut payload = Vec::with_capacity(4 + data.len());
            payload.extend_from_slice(&cols.to_le_bytes());
            payload.extend_from_slice(&rows.to_le_bytes());
            payload.extend_from_slice(data);
            write_tagged(writer, SERVER_TAG_HISTORY, &payload).await
        }
        ServerMsg::Output(bytes) => write_tagged(writer, SERVER_TAG_OUTPUT, bytes).await,
        ServerMsg::Exited(reason) => {
            write_tagged(writer, SERVER_TAG_EXITED, reason.as_bytes()).await
        }
        ServerMsg::Detached => write_tagged(writer, SERVER_TAG_DETACHED, &[]).await,
        ServerMsg::Activity(busy) => write_tagged(writer, SERVER_TAG_ACTIVITY, &[u8::from(*busy)]).await,
    }
}

pub(super) async fn read_server_msg(
    reader: &mut (impl AsyncReadExt + Unpin),
) -> Result<ServerMsg> {
    let (tag, payload) = read_tagged(reader).await?;
    match tag {
        SERVER_TAG_HISTORY => {
            ensure!(payload.len() >= 4, "终端历史数据长度无效");
            let cols = u16::from_le_bytes([payload[0], payload[1]]);
            let rows = u16::from_le_bytes([payload[2], payload[3]]);
            Ok(ServerMsg::History {
                cols,
                rows,
                data: payload[4..].to_vec(),
            })
        }
        SERVER_TAG_OUTPUT => Ok(ServerMsg::Output(payload)),
        SERVER_TAG_EXITED => Ok(ServerMsg::Exited(
            String::from_utf8_lossy(&payload).into_owned(),
        )),
        SERVER_TAG_DETACHED => Ok(ServerMsg::Detached),
        SERVER_TAG_ACTIVITY => {
            ensure!(payload.len() == 1, "终端活跃状态长度无效");
            Ok(ServerMsg::Activity(payload[0] != 0))
        }
        other => bail!("未知的终端服务端消息类型：{other}"),
    }
}

async fn write_frame(writer: &mut (impl AsyncWriteExt + Unpin), bytes: &[u8]) -> Result<()> {
    let len = u32::try_from(bytes.len()).context("终端消息长度超出上限")?;
    writer.write_u32_le(len).await?;
    writer.write_all(bytes).await?;
    Ok(())
}

async fn read_frame(reader: &mut (impl AsyncReadExt + Unpin)) -> Result<Vec<u8>> {
    let len = reader.read_u32_le().await? as usize;
    ensure!(len <= MAX_FRAME_BYTES, "终端消息过大");
    let mut bytes = vec![0; len];
    reader.read_exact(&mut bytes).await?;
    Ok(bytes)
}

async fn write_tagged(
    writer: &mut (impl AsyncWriteExt + Unpin),
    tag: u8,
    payload: &[u8],
) -> Result<()> {
    let len = u32::try_from(1 + payload.len()).context("终端消息长度超出上限")?;
    writer.write_u32_le(len).await?;
    writer.write_u8(tag).await?;
    writer.write_all(payload).await?;
    Ok(())
}

async fn read_tagged(reader: &mut (impl AsyncReadExt + Unpin)) -> Result<(u8, Vec<u8>)> {
    let len = reader.read_u32_le().await? as usize;
    ensure!((1..=MAX_FRAME_BYTES).contains(&len), "终端消息长度无效");
    let tag = reader.read_u8().await?;
    let mut payload = vec![0; len - 1];
    reader.read_exact(&mut payload).await?;
    Ok((tag, payload))
}

pub(super) async fn connect_new(id: Uuid, open: Open) -> Result<NamedPipeClient> {
    let mut child = crate::command::command(&executable()?)
        .arg(WORKER_FLAG)
        .arg(id.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("无法启动后台终端进程")?;
    let mut stream = timeout(START_TIMEOUT, async {
        loop {
            match ClientOptions::new().open(pipe(id)) {
                Ok(stream) => return Ok(stream),
                Err(e)
                    if e.raw_os_error() == Some(231)
                        || e.kind() == std::io::ErrorKind::NotFound =>
                {
                    if let Some(code) = child.try_wait()? {
                        bail!("后台终端进程启动失败（{code}）");
                    }
                    sleep(Duration::from_millis(20)).await;
                }
                Err(e) => return Err(e.into()),
            }
        }
    })
    .await
    .context("连接后台终端超时")??;
    write_frame(&mut stream, &serde_json::to_vec(&open)?).await?;
    Ok(stream)
}

pub(super) async fn connect_existing(id: Uuid) -> Result<NamedPipeClient> {
    timeout(Duration::from_secs(3), async {
        loop {
            match ClientOptions::new().open(pipe(id)) {
                Ok(stream) => return Ok(stream),
                Err(e) if e.raw_os_error() == Some(231) => {
                    sleep(Duration::from_millis(20)).await;
                }
                Err(e) => return Err(e.into()),
            }
        }
    })
    .await
    .context("重连后台终端超时")?
}

fn pty_size((cols, rows): (u16, u16)) -> PtySize {
    PtySize {
        cols: cols.max(2),
        rows: rows.max(2),
        pixel_width: cols.max(2) * CELL_W as u16,
        pixel_height: rows.max(2) * CELL_H as u16,
    }
}

struct OutputRing {
    chunks: VecDeque<Vec<u8>>,
    total: usize,
    limit: usize,
}

impl OutputRing {
    fn new(limit: usize) -> Self {
        Self {
            chunks: VecDeque::new(),
            total: 0,
            limit,
        }
    }

    fn push(&mut self, mut chunk: Vec<u8>) {
        if chunk.is_empty() || self.limit == 0 {
            return;
        }
        if chunk.len() > self.limit {
            let start = chunk.len() - self.limit;
            chunk = chunk.split_off(start);
            self.chunks.clear();
            self.total = chunk.len();
            self.chunks.push_back(chunk);
            return;
        }
        self.total += chunk.len();
        self.chunks.push_back(chunk);
        while self.total > self.limit {
            if let Some(front) = self.chunks.pop_front() {
                self.total -= front.len();
            } else {
                break;
            }
        }
    }

    fn snapshot(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.total);
        for chunk in &self.chunks {
            out.extend_from_slice(chunk);
        }
        out
    }
}

#[derive(Deserialize)]
struct PersistedUiState {
    #[serde(default)]
    background_terminals: HashMap<String, PersistedTerminalGroup>,
}

#[derive(Deserialize)]
struct PersistedTerminalGroup {
    #[serde(default)]
    tabs: Vec<PersistedTerminalTab>,
}

#[derive(Deserialize)]
struct PersistedTerminalTab {
    worker_id: Uuid,
}

fn state_keeps_worker(state_path: &Path, id: Uuid) -> bool {
    if !state_path.try_exists().unwrap_or(false) {
        return false;
    }
    let Ok(state) = crate::command::read_json::<PersistedUiState>(state_path) else {
        // 文件可能正在写入，保守起见保留到下一轮检查。
        return true;
    };
    state
        .background_terminals
        .values()
        .any(|group| group.tabs.iter().any(|tab| tab.worker_id == id))
}

enum AttachOutcome {
    Detached,
    Terminate,
}

pub fn run(id: Uuid) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("无法启动后台终端运行时")?;
    runtime.block_on(run_async(id))
}

async fn run_async(id: Uuid) -> Result<()> {
    let mut server = yi_code::cli::make_pipe(&pipe(id), true)?;
    let open: Open = timeout(START_TIMEOUT, async {
        server.connect().await?;
        let raw = read_frame(&mut server).await?;
        Result::<Open>::Ok(serde_json::from_slice(&raw)?)
    })
    .await??;

    let mut size = (open.cols.max(2), open.rows.max(2));
    let job = process_job().context("无法创建终端进程作业")?;
    let pair = native_pty_system()
        .openpty(pty_size(size))
        .context("无法创建 Windows 伪终端")?;
    let mut reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;

    let (output_tx, mut frames) = mpsc::channel::<Vec<u8>>(128);
    std::thread::spawn(move || {
        let mut buffer = [0; 8192];
        while let Ok(n @ 1..) = reader.read(&mut buffer) {
            if output_tx.blocking_send(buffer[..n].to_vec()).is_err() {
                let _ = std::io::copy(&mut reader, &mut std::io::sink());
                break;
            }
        }
    });

    let mut command = CommandBuilder::new(&open.shell_path);
    command.args(&open.args);
    for (key, value) in &open.env {
        command.env(key, value);
    }
    command.cwd(dunce::simplified(&open.dir));

    let mut child = pair
        .slave
        .spawn_command(command)
        .with_context(|| format!("无法启动 {}", open.shell_name))?;
    drop(pair.slave);
    if let Err(error) = child
        .as_raw_handle()
        .with_context(|| format!("缺少 {} 进程句柄", open.shell_name))
        .and_then(|process| {
            assign_job(&job, process).with_context(|| format!("无法管理 {} 进程", open.shell_name))
        })
    {
        let _ = child.kill();
        return Err(error);
    }

    let (input_tx, mut writes) = mpsc::channel::<Vec<u8>>(256);
    std::thread::spawn(move || {
        while let Some(bytes) = writes.blocking_recv() {
            if writer.write_all(&bytes).is_err() {
                break;
            }
        }
    });

    let mut ring = OutputRing::new(MAX_HISTORY_BYTES);
    let mut exited: Option<String> = None;
    let mut frames_closed = false;

    loop {
        let outcome = run_attached(
            &mut server,
            &*pair.master,
            &mut *child,
            &job,
            &mut frames,
            &mut frames_closed,
            &input_tx,
            &mut size,
            &mut ring,
            &mut exited,
        )
        .await;
        match outcome {
            AttachOutcome::Terminate => break,
            AttachOutcome::Detached => {}
        }
        if server.disconnect().is_err() {
            break;
        }
        let mut exit_tick = interval(Duration::from_millis(200));
        exit_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut check_tick = interval(Duration::from_secs(30));
        check_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        // 跳过第 0 秒的立即触发，避免刚 detach 落盘瞬间误判。
        check_tick.tick().await;
        let reconnected = loop {
            tokio::select! {
                connected = server.connect() => {
                    break connected.is_ok();
                }
                frame = frames.recv(), if !frames_closed => {
                    match frame {
                        Some(bytes) => ring.push(bytes),
                        None => {
                            frames_closed = true;
                            if exited.is_none() {
                                exited = Some("终端已退出".into());
                            }
                        }
                    }
                }
                _ = exit_tick.tick(), if exited.is_none() => {
                    if let Ok(Some(status)) = child.try_wait() {
                        exited = Some(format!("终端已退出（{}）", status.exit_code()));
                    }
                }
                _ = check_tick.tick() => {
                    if !state_keeps_worker(&open.state_path, id) {
                        break false;
                    }
                }
            }
        };
        if !reconnected {
            break;
        }
    }

    drop(frames);
    drop(input_tx);
    drop(job);
    drop(pair.master);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_attached(
    server: &mut NamedPipeServer,
    master: &dyn portable_pty::MasterPty,
    child: &mut dyn portable_pty::Child,
    job: &std::os::windows::io::OwnedHandle,
    frames: &mut mpsc::Receiver<Vec<u8>>,
    frames_closed: &mut bool,
    input_tx: &mpsc::Sender<Vec<u8>>,
    size: &mut (u16, u16),
    ring: &mut OutputRing,
    exited: &mut Option<String>,
) -> AttachOutcome {
    let history = ServerMsg::History {
        cols: size.0,
        rows: size.1,
        data: ring.snapshot(),
    };
    if write_server_msg(server, &history).await.is_err() {
        return AttachOutcome::Detached;
    }
    let mut last_busy = false;
    if let Some(reason) = exited.as_ref() {
        if write_server_msg(server, &ServerMsg::Exited(reason.clone()))
            .await
            .is_err()
        {
            return AttachOutcome::Detached;
        }
    } else {
        last_busy = job_active_processes(job).is_ok_and(|count| count > 1);
        if write_server_msg(server, &ServerMsg::Activity(last_busy))
            .await
            .is_err()
        {
            return AttachOutcome::Detached;
        }
    }

    let (mut reader, mut writer) = tokio::io::split(server);
    let mut exit_tick = interval(Duration::from_millis(100));
    exit_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut client_req = Box::pin(read_client_msg(&mut reader));

    loop {
        tokio::select! {
            msg = &mut client_req => {
                drop(client_req);
                match msg {
                    Ok(ClientMsg::Input(bytes)) => {
                        if !bytes.is_empty() {
                            let _ = input_tx.try_send(bytes);
                        }
                    }
                    Ok(ClientMsg::Resize { cols, rows }) => {
                        let next = (cols.max(2), rows.max(2));
                        if *size != next {
                            let _ = master.resize(pty_size(next));
                            *size = next;
                        }
                    }
                    Ok(ClientMsg::Detach) => {
                        let _ = write_server_msg(&mut writer, &ServerMsg::Detached).await;
                        let _ = timeout(Duration::from_secs(2), reader.read_u8()).await;
                        return AttachOutcome::Detached;
                    }
                    Ok(ClientMsg::Terminate) => {
                        return AttachOutcome::Terminate;
                    }
                    Err(_) => {
                        // 客户端意外断开：回到等待重连状态，由 30 秒 state_path 检查决定保活或清理。
                        return AttachOutcome::Detached;
                    }
                }
                client_req = Box::pin(read_client_msg(&mut reader));
            }
            frame = frames.recv(), if !*frames_closed => {
                match frame {
                    Some(bytes) => {
                        ring.push(bytes.clone());
                        if write_server_msg(&mut writer, &ServerMsg::Output(bytes)).await.is_err() {
                            return AttachOutcome::Detached;
                        }
                    }
                    None => {
                        *frames_closed = true;
                        if exited.is_none() {
                            let reason = match child.try_wait() {
                                Ok(Some(status)) => format!("终端已退出（{}）", status.exit_code()),
                                _ => "终端已退出".into(),
                            };
                            *exited = Some(reason.clone());
                            if write_server_msg(&mut writer, &ServerMsg::Exited(reason)).await.is_err() {
                                return AttachOutcome::Detached;
                            }
                        }
                    }
                }
            }
            _ = exit_tick.tick(), if exited.is_none() => {
                if let Ok(Some(status)) = child.try_wait() {
                    let reason = format!("终端已退出（{}）", status.exit_code());
                    *exited = Some(reason.clone());
                    if write_server_msg(&mut writer, &ServerMsg::Exited(reason)).await.is_err() {
                        return AttachOutcome::Detached;
                    }
                } else {
                    let busy = job_active_processes(job).is_ok_and(|count| count > 1);
                    if busy != last_busy {
                        last_busy = busy;
                        if write_server_msg(&mut writer, &ServerMsg::Activity(busy)).await.is_err() {
                            return AttachOutcome::Detached;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn output_ring_caps_size_and_keeps_latest_chunks() {
        let mut ring = OutputRing::new(10);
        ring.push(b"1234".to_vec());
        ring.push(b"5678".to_vec());
        ring.push(b"90ab".to_vec());
        assert_eq!(ring.snapshot(), b"567890ab");

        // 超出上限的单块数据仅保留尾部
        ring.push(b"0123456789XYZ".to_vec());
        assert_eq!(ring.snapshot(), b"3456789XYZ");
    }

    #[test]
    fn state_keeps_worker_matches_saved_worker_id() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("ui_state.json");
        let kept = Uuid::new_v4();
        let other = Uuid::new_v4();
        let json = serde_json::json!({
            "background_terminals": {
                "D:\\code\\repo": {
                    "tabs": [
                        { "worker_id": kept.to_string(), "title": "PowerShell 7" }
                    ],
                    "active": 0,
                    "next_index": 1
                }
            }
        });
        fs::write(&path, serde_json::to_vec(&json)?)?;
        assert!(state_keeps_worker(&path, kept));
        assert!(!state_keeps_worker(&path, other));
        fs::remove_file(&path)?;
        assert!(!state_keeps_worker(&path, kept));
        Ok(())
    }
}
