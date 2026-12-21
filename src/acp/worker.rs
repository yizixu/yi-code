use super::{ChatHost, Connection, Conversation, Event, Input};
use crate::attachment::ImageAttachment;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{BufWriter, Read, Seek, Write},
    path::PathBuf,
    process::Stdio,
    sync::mpsc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer},
    time::{sleep, timeout},
};
use uuid::Uuid;

const WORKER_FLAG: &str = "--session-worker";
const START_TIMEOUT: Duration = Duration::from_secs(10);

pub fn worker_id() -> Option<Uuid> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != WORKER_FLAG {
        return None;
    }
    args.next()?.to_str()?.parse().ok()
}

fn pipe(id: Uuid) -> String {
    format!(r"\\.\pipe\yi-code-session-{id}")
}

fn executable() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    if yi_code::cli::background::is_host() {
        return Ok(exe);
    }
    yi_code::cli::background::worker_executable(&exe)
}

#[derive(Serialize, Deserialize)]
struct Open {
    task: Conversation,
    directory: PathBuf,
    host: Option<ChatHost>,
    state_path: PathBuf,
}

#[derive(Serialize, Deserialize)]
pub struct Posted {
    pub display: String,
    pub notification: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageAttachment>,
    pub message: Option<Uuid>,
    pub group: Option<Uuid>,
    pub steer: Option<usize>,
    pub at: chrono::DateTime<chrono::Utc>,
}

#[derive(Serialize, Deserialize)]
enum Request {
    Send(Input, Option<Posted>),
    Detach,
    Park,
}

#[derive(Serialize, Deserialize)]
pub enum Record {
    Event(Event),
    Finished(Event, crate::store::ReplyTiming),
    Posted(Posted),
    Cancelling,
    Idle,
    Detached,
}

pub struct Delivery {
    pub record: Record,
    pub previous: bool,
}

pub struct Client {
    pub id: Uuid,
    requests: async_channel::Sender<Request>,
    detached: mpsc::Receiver<()>,
}

impl Client {
    pub fn open(
        task: Conversation,
        directory: PathBuf,
        host: Option<ChatHost>,
        state_path: PathBuf,
        resume: Option<Uuid>,
    ) -> Result<(Self, async_channel::Receiver<Delivery>)> {
        let id = resume.unwrap_or_else(Uuid::new_v4);
        let (requests, inbox) = async_channel::unbounded();
        let (events, output) = async_channel::unbounded();
        let (ack, detached) = mpsc::channel();
        std::thread::Builder::new()
            .name("session-client".into())
            .spawn(move || {
                let result = runtime().and_then(|rt| {
                    rt.block_on(async {
                        let open = resume.is_none().then_some(Open {
                            task,
                            directory,
                            host,
                            state_path,
                        });
                        let client = timeout(START_TIMEOUT, connect(id, open))
                            .await
                            .context("连接后台会话超时")??;
                        relay(client, inbox, &events, ack).await
                    })
                });
                if let Err(error) = result {
                    let _ = events.try_send(Delivery {
                        previous: false,
                        record: Record::Event(Event::Disconnected(format!(
                            "后台会话连接失败：{error:#}"
                        ))),
                    });
                }
            })?;
        Ok((
            Self {
                id,
                requests,
                detached,
            },
            output,
        ))
    }

    pub fn send(&self, input: Input, posted: Option<Posted>) -> bool {
        self.requests.try_send(Request::Send(input, posted)).is_ok()
    }

    pub fn detach(&self, park: bool) {
        let _ = self
            .requests
            .try_send(if park { Request::Park } else { Request::Detach });
    }

    pub fn wait_detached(&self, deadline: Instant) {
        let _ = self
            .detached
            .recv_timeout(deadline.saturating_duration_since(Instant::now()));
    }

    #[cfg(test)]
    pub(crate) fn test_client() -> (Self, TestInbox) {
        let (requests, inbox) = async_channel::unbounded();
        let (_ack, detached) = mpsc::channel();
        (
            Self {
                id: Uuid::new_v4(),
                requests,
                detached,
            },
            TestInbox(inbox),
        )
    }
}

#[cfg(test)]
pub(crate) struct TestInbox(async_channel::Receiver<Request>);

#[cfg(test)]
impl TestInbox {
    pub(crate) fn try_recv_input(&self) -> Option<Input> {
        while let Ok(request) = self.0.try_recv() {
            if let Request::Send(input, _) = request {
                return Some(input);
            }
        }
        None
    }
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}

async fn connect(id: Uuid, open: Option<Open>) -> Result<NamedPipeClient> {
    let mut child = if open.is_some() {
        Some(
            crate::command::command(&executable()?)
                .arg(WORKER_FLAG)
                .arg(id.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .context("无法启动后台会话进程")?,
        )
    } else {
        None
    };
    let mut stream = loop {
        match ClientOptions::new().open(pipe(id)) {
            Ok(stream) => break stream,
            Err(e)
                if e.raw_os_error() == Some(231)
                    || (child.is_some() && e.kind() == std::io::ErrorKind::NotFound) =>
            {
                if let Some(child) = &mut child
                    && let Some(code) = child.try_wait()?
                {
                    bail!("后台会话进程启动失败 {code}");
                }
                sleep(Duration::from_millis(20)).await;
            }
            Err(e) => return Err(e.into()),
        }
    };
    if let Some(open) = open {
        write(&mut stream, &serde_json::to_vec(&open)?).await?;
    }
    Ok(stream)
}

async fn relay(
    stream: NamedPipeClient,
    inbox: async_channel::Receiver<Request>,
    events: &async_channel::Sender<Delivery>,
    ack: mpsc::Sender<()>,
) -> Result<()> {
    let (mut reader, mut writer) = tokio::io::split(stream);
    let receive = async {
        let mut previous = reader.read_u64_le().await?;
        loop {
            let record = serde_json::from_slice(&read(&mut reader).await?)?;
            if matches!(record, Record::Detached) {
                let _ = ack.send(());
                return Ok(());
            }
            let disconnected = matches!(
                record,
                Record::Event(Event::Disconnected(_)) | Record::Finished(Event::Disconnected(_), _)
            );
            if events
                .try_send(Delivery {
                    record,
                    previous: previous > 0,
                })
                .is_err()
                || disconnected
            {
                return Ok(());
            }
            previous = previous.saturating_sub(1);
        }
    };
    let send = async {
        while let Ok(request) = inbox.recv().await {
            write(&mut writer, &serde_json::to_vec(&request)?).await?;
        }
        Ok(())
    };
    tokio::select! { result = receive => result, result = send => result }
}

async fn write(writer: &mut (impl AsyncWriteExt + Unpin), bytes: &[u8]) -> Result<()> {
    writer.write_u32_le(bytes.len().try_into()?).await?;
    writer.write_all(bytes).await?;
    Ok(())
}

async fn read(reader: &mut (impl AsyncReadExt + Unpin)) -> Result<Vec<u8>> {
    let len = reader.read_u32_le().await? as usize;
    ensure!(len <= 256 * 1024 * 1024, "会话数据包过大");
    let mut bytes = vec![0; len];
    reader.read_exact(&mut bytes).await?;
    Ok(bytes)
}

pub fn run(id: Uuid) -> Result<()> {
    runtime()?.block_on(async {
        let mut server = yi_code::cli::make_pipe(&pipe(id), true)?;
        let open: Open = timeout(START_TIMEOUT, async {
            server.connect().await?;
            Result::<Open>::Ok(serde_json::from_slice(&read(&mut server).await?)?)
        }).await??;
        let slug = open.task.slug.clone();
        let (connection, events) = Connection::open(open.task, open.directory, open.host)?;
        let mut worker = Worker {
            connection,
            events,
            history: BufWriter::new(tempfile::tempfile()?),
            records: 0,
            turn_start: 0,
            started: None,
        };
        loop {
            worker.attached(&mut server).await?;
            server.disconnect()?;
            let mut check = tokio::time::interval(Duration::from_secs(30));
            loop {
                tokio::select! {
                    connected = server.connect() => {
                        connected?;
                        break;
                    }
                    Ok(event) = worker.events.recv(), if !worker.events.is_closed() || !worker.events.is_empty() => {
                        worker.record_event(event)?;
                    }
                    _ = check.tick() => {
                        if !open.state_path.try_exists()? {
                            return Ok(());
                        }
                        if let Ok(state) = crate::command::read_json::<serde_json::Value>(&open.state_path)
                            && state["background_sessions"][&slug] != id.to_string() {
                            return Ok(());
                        }
                    }
                }
            }
        }
    })
}

struct Worker {
    connection: Connection,
    events: async_channel::Receiver<Event>,
    history: BufWriter<fs::File>,
    records: u64,
    turn_start: u64,
    started: Option<Instant>,
}

impl Worker {
    fn record(&mut self, record: &Record) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(record)?;
        let len = u32::try_from(bytes.len())?;
        self.history.write_all(&len.to_le_bytes())?;
        self.history.write_all(&bytes)?;
        self.records += 1;
        Ok(bytes)
    }

    fn record_event(&mut self, event: Event) -> Result<Vec<u8>> {
        if matches!(
            event,
            Event::End(_) | Event::PromptError(_) | Event::Disconnected(_)
        ) && let Some(started) = self.started.take()
        {
            let timing = crate::store::ReplyTiming {
                completed_at_ms: chrono::Utc::now().timestamp_millis(),
                elapsed: started.elapsed(),
            };
            return self.record(&Record::Finished(event, timing));
        }
        self.record(&Record::Event(event))
    }

    async fn attached(&mut self, server: &mut NamedPipeServer) -> Result<()> {
        server.write_u64_le(self.turn_start).await?;
        self.history.rewind()?;
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let count = self.history.get_mut().read(&mut buffer)?;
            if count == 0 {
                break;
            }
            server.write_all(&buffer[..count]).await?;
        }
        let (mut reader, mut writer) = tokio::io::split(server);
        let mut request = Box::pin(read(&mut reader));
        loop {
            tokio::select! {
                bytes = &mut request => {
                    drop(request);
                    match serde_json::from_slice(&bytes?)? {
                        mode @ (Request::Detach | Request::Park) => {
                            if matches!(mode, Request::Park) {
                                self.turn_start = self.records;
                                self.record(&Record::Idle)?;
                            }
                            write(&mut writer, &serde_json::to_vec(&Record::Detached)?).await?;
                            reader.read_u8().await.ok();
                            return Ok(());
                        }
                        Request::Send(input, posted) => {
                            if let Some(mut posted) = posted {
                                if let Input::Prompt(_, attachments) | Input::Steer {attachments, ..} = &input {
                                    posted.images.clone_from(&attachments.images);
                                }
                                if posted.steer.is_none() {
                                    self.turn_start = self.records;
                                    self.started = Some(Instant::now());
                                }
                                self.record(&Record::Posted(posted))?;
                            } else if matches!(input, Input::Cancel) {
                                self.record(&Record::Cancelling)?;
                            }
                            ensure!(self.connection.send(input), "会话进程已退出");
                        }
                    }
                    request = Box::pin(read(&mut reader));
                }
                event = self.events.recv() => {
                    let event = event.context("会话已断开")?;
                    let bytes = self.record_event(event)?;
                    write(&mut writer, &bytes).await?;
                }
            }
        }
    }
}
