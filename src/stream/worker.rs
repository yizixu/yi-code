use super::LocalService;
use crate::{
    command::{
        ListeningSocket, assign_job, job_active_processes, job_process_ids,
        listening_tcp_sockets_for_pids, process_job, process_name_for_pid,
    },
    terminal::{CELL_H, CELL_W},
};
use anyhow::{Context, Result, bail, ensure};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
    time::{MissedTickBehavior, interval, sleep, timeout},
};
use url::Url;
use uuid::Uuid;
use yi_engine::cli::background::worker_executable;
use yi_engine::cli::ipc::{self, ClientStream, ServerStream};
use yi_session::{i18n::t, tf};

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
const SERVER_TAG_SERVICES: u8 = 6;
const SERVICE_HINT_TAIL_BYTES: usize = 24 * 1024;
const EPHEMERAL_PORT_START: u16 = 49_152;
const IGNORED_SERVICE_PROCESSES: &[&str] = &[
    "postgres",
    "mysqld",
    "mariadbd",
    "redis-server",
    "mongod",
    "sshd",
    "sqlservr",
    "epmd",
    "memcached",
];

pub fn worker_id() -> Option<Uuid> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != WORKER_FLAG {
        return None;
    }
    args.next()?.to_str()?.parse().ok()
}

pub fn pipe(id: Uuid) -> String {
    ipc::endpoint(&format!("terminal-{id}"))
}

pub fn is_alive(id: Uuid) -> bool {
    Path::new(&pipe(id)).exists()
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
    History { cols: u16, rows: u16, data: Vec<u8> },
    Output(Vec<u8>),
    Exited(String),
    Detached,
    Activity(bool),
    Services(Vec<LocalService>),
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

pub(super) async fn read_client_msg(reader: &mut (impl AsyncReadExt + Unpin)) -> Result<ClientMsg> {
    let (tag, payload) = read_tagged(reader).await?;
    match tag {
        CLIENT_TAG_INPUT => Ok(ClientMsg::Input(payload)),
        CLIENT_TAG_RESIZE => {
            ensure!(
                payload.len() == 4,
                t(
                    "Invalid terminal resize payload length",
                    "终端尺寸数据长度无效"
                )
            );
            let cols = u16::from_le_bytes([payload[0], payload[1]]);
            let rows = u16::from_le_bytes([payload[2], payload[3]]);
            Ok(ClientMsg::Resize { cols, rows })
        }
        CLIENT_TAG_DETACH => Ok(ClientMsg::Detach),
        CLIENT_TAG_TERMINATE => Ok(ClientMsg::Terminate),
        other => bail!(tf!(
            "Unknown terminal client message type: {other}",
            "未知的终端客户端消息类型：{other}"
        )),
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
        ServerMsg::Activity(busy) => {
            write_tagged(writer, SERVER_TAG_ACTIVITY, &[u8::from(*busy)]).await
        }
        ServerMsg::Services(services) => {
            let payload = serde_json::to_vec(services)?;
            write_tagged(writer, SERVER_TAG_SERVICES, &payload).await
        }
    }
}

pub(super) async fn read_server_msg(reader: &mut (impl AsyncReadExt + Unpin)) -> Result<ServerMsg> {
    let (tag, payload) = read_tagged(reader).await?;
    match tag {
        SERVER_TAG_HISTORY => {
            ensure!(
                payload.len() >= 4,
                t(
                    "Invalid terminal history payload length",
                    "终端历史数据长度无效"
                )
            );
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
            ensure!(
                payload.len() == 1,
                t(
                    "Invalid terminal activity payload length",
                    "终端活跃状态长度无效"
                )
            );
            Ok(ServerMsg::Activity(payload[0] != 0))
        }
        SERVER_TAG_SERVICES => {
            let services = serde_json::from_slice(&payload)
                .context(t("Invalid terminal service payload", "终端服务数据无效"))?;
            Ok(ServerMsg::Services(services))
        }
        other => bail!(tf!(
            "Unknown terminal server message type: {other}",
            "未知的终端服务端消息类型：{other}"
        )),
    }
}

async fn write_frame(writer: &mut (impl AsyncWriteExt + Unpin), bytes: &[u8]) -> Result<()> {
    let len = u32::try_from(bytes.len()).context(t(
        "Terminal message length exceeds limit",
        "终端消息长度超出上限",
    ))?;
    writer.write_u32_le(len).await?;
    writer.write_all(bytes).await?;
    Ok(())
}

async fn read_frame(reader: &mut (impl AsyncReadExt + Unpin)) -> Result<Vec<u8>> {
    let len = reader.read_u32_le().await? as usize;
    ensure!(
        len <= MAX_FRAME_BYTES,
        t("Terminal message is too large", "终端消息过大")
    );
    let mut bytes = vec![0; len];
    reader.read_exact(&mut bytes).await?;
    Ok(bytes)
}

async fn write_tagged(
    writer: &mut (impl AsyncWriteExt + Unpin),
    tag: u8,
    payload: &[u8],
) -> Result<()> {
    let len = u32::try_from(1 + payload.len()).context(t(
        "Terminal message length exceeds limit",
        "终端消息长度超出上限",
    ))?;
    writer.write_u32_le(len).await?;
    writer.write_u8(tag).await?;
    writer.write_all(payload).await?;
    Ok(())
}

async fn read_tagged(reader: &mut (impl AsyncReadExt + Unpin)) -> Result<(u8, Vec<u8>)> {
    let len = reader.read_u32_le().await? as usize;
    ensure!(
        (1..=MAX_FRAME_BYTES).contains(&len),
        t("Invalid terminal message length", "终端消息长度无效")
    );
    let tag = reader.read_u8().await?;
    let mut payload = vec![0; len - 1];
    reader.read_exact(&mut payload).await?;
    Ok((tag, payload))
}

pub(super) async fn connect_pipe(id: Uuid) -> Result<ClientStream> {
    let executable = worker_executable(&std::env::current_exe()?)?;
    let mut child = crate::command::worker_command(&executable)
        .arg(WORKER_FLAG)
        .arg(id.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context(t(
            "Failed to start background terminal process",
            "无法启动后台终端进程",
        ))?;
    let stream = timeout(START_TIMEOUT, async {
        loop {
            match ipc::connect(&pipe(id)).await {
                Ok(stream) => return Ok(stream),
                Err(e)
                    if e.raw_os_error() == Some(231)
                        || e.kind() == std::io::ErrorKind::NotFound =>
                {
                    if let Some(code) = child.try_wait()? {
                        bail!(tf!(
                            "Background terminal process failed to start ({code})",
                            "后台终端进程启动失败（{code}）"
                        ));
                    }
                    sleep(Duration::from_millis(20)).await;
                }
                Err(e) => return Err(e.into()),
            }
        }
    })
    .await
    .context(t(
        "Timed out connecting to background terminal",
        "连接后台终端超时",
    ))??;
    #[cfg(target_os = "macos")]
    crate::command::reap_worker(child);
    Ok(stream)
}

pub(super) async fn send_open(stream: &mut ClientStream, open: &Open) -> Result<()> {
    write_frame(stream, &serde_json::to_vec(open)?).await
}

pub(super) async fn connect_existing(id: Uuid) -> Result<ClientStream> {
    timeout(Duration::from_secs(3), async {
        loop {
            match ipc::connect(&pipe(id)).await {
                Ok(stream) => return Ok(stream),
                Err(e) if e.raw_os_error() == Some(231) => {
                    sleep(Duration::from_millis(20)).await;
                }
                Err(e) => return Err(e.into()),
            }
        }
    })
    .await
    .context(t(
        "Timed out reconnecting to background terminal",
        "重连后台终端超时",
    ))?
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

    fn tail(&self, max_bytes: usize) -> Vec<u8> {
        if max_bytes == 0 || self.total == 0 {
            return Vec::new();
        }
        let mut skip = self.total.saturating_sub(max_bytes);
        let mut out = Vec::with_capacity(self.total.min(max_bytes));
        for chunk in &self.chunks {
            if skip >= chunk.len() {
                skip -= chunk.len();
                continue;
            }
            out.extend_from_slice(&chunk[skip..]);
            skip = 0;
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct UrlHint {
    scheme: String,
    host: Option<String>,
}

fn strip_ansi_sequences(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            out.push(ch);
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                let mut prev_esc = false;
                for next in chars.by_ref() {
                    if next == '\x07' || (prev_esc && next == '\\') {
                        break;
                    }
                    prev_esc = next == '\x1b';
                }
            }
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    out
}

fn is_local_hint_host(host: &str) -> bool {
    let lower = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") {
        return true;
    }
    if let Ok(ip) = lower.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => {
                v4.is_loopback() || v4.is_unspecified() || v4.is_private() || v4.is_link_local()
            }
            IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || (v6.segments()[0] & 0xfe00) == 0xfc00
                    || (v6.segments()[0] & 0xffc0) == 0xfe80
            }
        };
    }
    false
}

fn extract_local_url_hints(raw_bytes: &[u8]) -> HashMap<u16, UrlHint> {
    let text = String::from_utf8_lossy(raw_bytes);
    let cleaned = strip_ansi_sequences(&text);
    let mut hints = HashMap::new();
    let bytes = cleaned.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &cleaned[i..];
        let matched = rest.starts_with("http://") || rest.starts_with("https://");
        if !matched {
            i += cleaned[i..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        let end = rest
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '"' | '\'' | '<' | '>' | '(' | ')' | '{' | '}' | ',' | ';' | '`'
                    )
            })
            .unwrap_or(rest.len());
        let candidate = rest[..end].trim_end_matches(['.', ':', ']', ')']);
        if let Ok(parsed) = Url::parse(candidate)
            && matches!(parsed.scheme(), "http" | "https")
            && let Some(port) = parsed.port_or_known_default()
            && let Some(host) = parsed.host_str()
            && is_local_hint_host(host)
        {
            let preferred_host = if host.eq_ignore_ascii_case("localhost") {
                Some("localhost".to_owned())
            } else if host == "127.0.0.1" {
                Some("127.0.0.1".to_owned())
            } else {
                None
            };
            hints.insert(
                port,
                UrlHint {
                    scheme: parsed.scheme().to_owned(),
                    host: preferred_host,
                },
            );
        }
        i += end.max(1);
    }
    hints
}

fn is_loopback_or_wildcard(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => v4 == Ipv4Addr::LOCALHOST || v4.is_unspecified(),
        IpAddr::V6(v6) => {
            v6 == Ipv6Addr::LOCALHOST
                || v6.is_unspecified()
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| v4 == Ipv4Addr::LOCALHOST || v4.is_unspecified())
        }
    }
}

fn format_service_url(scheme: &str, host: &str, port: u16) -> String {
    let default_port = match scheme {
        "https" => 443,
        _ => 80,
    };
    if port == default_port {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}:{port}")
    }
}

fn build_local_services(
    sockets: &[ListeningSocket],
    url_hints: &HashMap<u16, UrlHint>,
    mut process_name_lookup: impl FnMut(u32) -> Option<String>,
) -> Vec<LocalService> {
    struct PortEntry {
        pid: u32,
        addrs: Vec<IpAddr>,
    }

    let mut by_port: BTreeMap<u16, PortEntry> = BTreeMap::new();
    for sock in sockets {
        by_port
            .entry(sock.port)
            .and_modify(|entry| entry.addrs.push(sock.addr))
            .or_insert_with(|| PortEntry {
                pid: sock.pid,
                addrs: vec![sock.addr],
            });
    }

    let mut pid_names: HashMap<u32, String> = HashMap::new();
    let mut services = Vec::new();
    for (port, entry) in by_port {
        let hint = url_hints.get(&port);
        if port >= EPHEMERAL_PORT_START && hint.is_none() {
            continue;
        }
        let process_name = pid_names
            .entry(entry.pid)
            .or_insert_with(|| process_name_lookup(entry.pid).unwrap_or_default())
            .clone();
        if IGNORED_SERVICE_PROCESSES
            .iter()
            .any(|ignored| process_name.eq_ignore_ascii_case(ignored))
        {
            continue;
        }

        let scheme =
            hint.map(|h| h.scheme.as_str())
                .unwrap_or(if port == 443 { "https" } else { "http" });
        let host = if entry.addrs.iter().copied().any(is_loopback_or_wildcard) {
            hint.and_then(|h| h.host.as_deref())
                .unwrap_or("localhost")
                .to_owned()
        } else {
            match entry.addrs[0] {
                IpAddr::V4(v4) => v4.to_string(),
                IpAddr::V6(v6) => {
                    if let Some(v4) = v6.to_ipv4_mapped() {
                        v4.to_string()
                    } else {
                        format!("[{v6}]")
                    }
                }
            }
        };
        let url = format_service_url(scheme, &host, port);
        services.push(LocalService {
            port,
            url,
            process_name,
        });
    }
    services
}

fn detect_job_services(job: &crate::command::Job, ring: &OutputRing) -> Vec<LocalService> {
    let Ok(pids) = job_process_ids(job) else {
        return Vec::new();
    };
    let pid_set: HashSet<u32> = pids.into_iter().collect();
    let sockets = listening_tcp_sockets_for_pids(&pid_set);
    if sockets.is_empty() {
        return Vec::new();
    }
    let tail = ring.tail(SERVICE_HINT_TAIL_BYTES);
    let hints = extract_local_url_hints(&tail);
    build_local_services(&sockets, &hints, process_name_for_pid)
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
        .context(t(
            "Failed to start background terminal runtime",
            "无法启动后台终端运行时",
        ))?;
    runtime.block_on(run_async(id))
}

async fn run_async(id: Uuid) -> Result<()> {
    let mut listener = ipc::Listener::bind(&pipe(id))?;
    let mut server = timeout(START_TIMEOUT, listener.accept()).await??;
    let open: Open = timeout(START_TIMEOUT, async {
        let raw = read_frame(&mut server).await?;
        Result::<Open>::Ok(serde_json::from_slice(&raw)?)
    })
    .await??;

    let mut size = (open.cols.max(2), open.rows.max(2));
    let job = process_job().context(t(
        "Failed to create terminal process job",
        "无法创建终端进程作业",
    ))?;
    let pair = native_pty_system()
        .openpty(pty_size(size))
        .context(t("Failed to create pseudo-terminal", "无法创建伪终端"))?;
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
        .with_context(|| tf!("Failed to launch {}", "无法启动 {}", open.shell_name))?;
    drop(pair.slave);
    #[cfg(windows)]
    let process = child.as_raw_handle().map(|handle| {
        // 终端子进程在绑定作业期间持有句柄。
        unsafe { std::os::windows::io::BorrowedHandle::borrow_raw(handle) }
    });
    #[cfg(unix)]
    let process = child.process_id();
    if let Err(error) = process
        .with_context(|| {
            tf!(
                "Missing process handle for {}",
                "缺少 {} 进程句柄",
                open.shell_name
            )
        })
        .and_then(|process| {
            assign_job(&job, process).with_context(|| {
                tf!(
                    "Failed to manage {} process",
                    "无法管理 {} 进程",
                    open.shell_name
                )
            })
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
        drop(server);
        let mut exit_tick = interval(Duration::from_millis(200));
        exit_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut check_tick = interval(Duration::from_secs(30));
        check_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        // 跳过第 0 秒的立即触发，避免刚 detach 落盘瞬间误判。
        check_tick.tick().await;
        let reconnected = loop {
            tokio::select! {
                connected = listener.accept() => {
                    break connected.ok();
                }
                frame = frames.recv(), if !frames_closed => {
                    match frame {
                        Some(bytes) => ring.push(bytes),
                        None => {
                            frames_closed = true;
                            if exited.is_none() {
                                exited = Some(t("Terminal exited", "终端已退出").into());
                            }
                        }
                    }
                }
                _ = exit_tick.tick(), if exited.is_none() => {
                    if let Ok(Some(status)) = child.try_wait() {
                        exited = Some(tf!("Terminal exited ({})", "终端已退出（{}）", status.exit_code()));
                    }
                }
                _ = check_tick.tick() => {
                    if !state_keeps_worker(&open.state_path, id) {
                        break None;
                    }
                }
            }
        };
        let Some(next) = reconnected else { break };
        server = next;
    }

    drop(frames);
    drop(input_tx);
    drop(job);
    drop(pair.master);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_attached(
    server: &mut ServerStream,
    master: &dyn portable_pty::MasterPty,
    child: &mut dyn portable_pty::Child,
    job: &crate::command::Job,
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
    let mut last_services: Vec<LocalService> = Vec::new();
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
        last_services = detect_job_services(job, ring);
        if write_server_msg(server, &ServerMsg::Services(last_services.clone()))
            .await
            .is_err()
        {
            return AttachOutcome::Detached;
        }
    }

    let (mut reader, mut writer) = tokio::io::split(server);
    let mut exit_tick = interval(Duration::from_millis(100));
    exit_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut service_scan_ticks: u8 = 0;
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
                                Ok(Some(status)) => {
                                    tf!("Terminal exited ({})", "终端已退出（{}）", status.exit_code())
                                }
                                _ => t("Terminal exited", "终端已退出").into(),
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
                    let reason = tf!("Terminal exited ({})", "终端已退出（{}）", status.exit_code());
                    *exited = Some(reason.clone());
                    if write_server_msg(&mut writer, &ServerMsg::Exited(reason)).await.is_err() {
                        return AttachOutcome::Detached;
                    }
                } else {
                    let busy = job_active_processes(job).is_ok_and(|count| count > 1);
                    let busy_changed = busy != last_busy;
                    if busy_changed {
                        last_busy = busy;
                        if write_server_msg(&mut writer, &ServerMsg::Activity(busy)).await.is_err() {
                            return AttachOutcome::Detached;
                        }
                    }
                    service_scan_ticks = service_scan_ticks.saturating_add(1);
                    let scan_interval = if busy { 5 } else { 15 };
                    if busy_changed || service_scan_ticks >= scan_interval {
                        service_scan_ticks = 0;
                        let next_services = detect_job_services(job, ring);
                        if next_services != last_services {
                            last_services = next_services.clone();
                            if write_server_msg(&mut writer, &ServerMsg::Services(next_services))
                                .await
                                .is_err()
                            {
                                return AttachOutcome::Detached;
                            }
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
        assert_eq!(ring.tail(5), b"890ab");
        assert_eq!(ring.tail(100), b"567890ab");

        // 超出上限的单块数据仅保留尾部
        ring.push(b"0123456789XYZ".to_vec());
        assert_eq!(ring.snapshot(), b"3456789XYZ");
        assert_eq!(ring.tail(3), b"XYZ");
    }

    #[test]
    fn extracts_ansi_colored_local_url_hints_and_ignores_public_urls() {
        let output = concat!(
            "  \x1b[32m➜\x1b[39m  \x1b[1mLocal\x1b[22m:   \x1b[36mhttp://localhost:\x1b[1m5173\x1b[22m/\x1b[39m\r\n",
            "  Docs: https://vitejs.dev/guide/\r\n",
            "  API: https://127.0.0.1:8443/health\r\n"
        );
        let hints = extract_local_url_hints(output.as_bytes());
        assert_eq!(
            hints.get(&5173),
            Some(&UrlHint {
                scheme: "http".into(),
                host: Some("localhost".into()),
            })
        );
        assert_eq!(
            hints.get(&8443),
            Some(&UrlHint {
                scheme: "https".into(),
                host: Some("127.0.0.1".into()),
            })
        );
        assert!(!hints.contains_key(&443));
    }

    #[test]
    fn builds_deduped_and_filtered_local_services() {
        let sockets = vec![
            // Dual-stack Vite listener on 5173 -> single localhost entry
            ListeningSocket {
                pid: 100,
                addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
                port: 5173,
            },
            ListeningSocket {
                pid: 100,
                addr: IpAddr::V6(Ipv6Addr::LOCALHOST),
                port: 5173,
            },
            // Random ephemeral internal IPC port without URL hint -> filtered out
            ListeningSocket {
                pid: 100,
                addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
                port: 54321,
            },
            // Ephemeral port WITH explicit URL hint -> kept
            ListeningSocket {
                pid: 100,
                addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
                port: 55000,
            },
            // Database daemon -> filtered out
            ListeningSocket {
                pid: 200,
                addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
                port: 5432,
            },
            // Specific LAN bind -> preserves explicit IP
            ListeningSocket {
                pid: 300,
                addr: IpAddr::V4(Ipv4Addr::new(10, 2, 126, 135)),
                port: 8080,
            },
        ];
        let hints = extract_local_url_hints(
            b"Ready on https://localhost:5173/ and http://127.0.0.1:55000/",
        );
        let services = build_local_services(&sockets, &hints, |pid| match pid {
            100 => Some("node".into()),
            200 => Some("postgres".into()),
            300 => Some("python".into()),
            _ => None,
        });
        assert_eq!(
            services,
            vec![
                LocalService {
                    port: 5173,
                    url: "https://localhost:5173".into(),
                    process_name: "node".into(),
                },
                LocalService {
                    port: 8080,
                    url: "http://10.2.126.135:8080".into(),
                    process_name: "python".into(),
                },
                LocalService {
                    port: 55000,
                    url: "http://127.0.0.1:55000".into(),
                    process_name: "node".into(),
                },
            ]
        );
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
