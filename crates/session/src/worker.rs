//! Framed JSON transport and replay for a session worker and its attached frontend.
pub mod turn;

use crate::i18n::t;
use crate::{Event, Input, Phase, Session, attachment::ImageAttachment};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{BufWriter, Read, Seek, Write},
    sync::mpsc,
    time::{Duration, Instant},
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct ReplyTiming {
    pub completed_at_ms: i64,
    pub elapsed: Duration,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_tokens_per_sec: Option<f32>,
}

#[derive(Clone, Serialize, Deserialize)]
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

impl Posted {
    pub fn new(
        display: String,
        message: Option<(Uuid, bool)>,
        group: Option<Uuid>,
        steer: Option<usize>,
    ) -> Self {
        Self {
            display,
            notification: message.is_some_and(|(_, notify)| notify),
            images: Vec::new(),
            message: message.map(|(id, _)| id),
            group,
            steer,
            at: chrono::Utc::now(),
        }
    }
}

/// The attached session owns the command port. The host supplies the byte stream to relay.
pub struct Connection {
    pub id: Uuid,
    requests: async_channel::Sender<Request>,
    detached: mpsc::Receiver<()>,
}

impl Connection {
    pub fn set_extensions(&self, selection: crate::ExtensionSelection) {
        let _ = self
            .requests
            .try_send(Request::Send(Input::Extensions(selection), None));
    }

    pub fn detach(&self, park: bool) {
        let _ = self
            .requests
            .try_send(if park { Request::Park } else { Request::Detach });
    }

    pub fn wait_detached(&self, deadline: Instant) -> bool {
        self.detached
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .is_ok()
    }
}

impl Session {
    pub fn connected(id: Uuid) -> (Self, async_channel::Receiver<Request>, mpsc::Sender<()>) {
        let (requests, inbox) = async_channel::unbounded();
        let (ack, detached) = mpsc::channel();
        let mut session = Self::new(Phase::Connecting);
        session.worker = Some(Connection {
            id,
            requests,
            detached,
        });
        (session, inbox, ack)
    }

    pub fn connection(&self) -> Option<&Connection> {
        self.worker.as_ref()
    }

    pub fn release(&mut self) {
        self.worker = None;
        self.phase = Phase::Offline;
    }

    /// A stale action or closed port must never start a turn or consume a pending input.
    pub fn send(&mut self, input: Input, post: Option<Posted>) -> Result<bool> {
        match (&input, &post) {
            (Input::Prompt(..), Some(post)) if post.steer.is_none() => {}
            (Input::Steer { entry, .. }, Some(post)) if post.steer == Some(*entry) => {}
            (Input::Prompt(..) | Input::Steer { .. }, _) | (_, Some(_)) => {
                anyhow::bail!(
                    "{}",
                    t(
                        "Session command does not match replay record",
                        "会话命令与回放记录不一致"
                    )
                )
            }
            _ => {}
        }
        let message = post.as_ref().and_then(|post| post.message);
        let requests = self.worker.as_ref().map(|worker| worker.requests.clone());
        self.submit(input, message, |input| {
            requests
                .context(t("Session is not connected yet", "会话尚未连接"))?
                .try_send(Request::Send(input, post.map(Box::new)))
                .map_err(|_| {
                    anyhow::anyhow!(
                        "{}",
                        t(
                            "Session connection lost; check the worktree and session for actual message delivery status",
                            "会话连接已断开，消息发送状态请以工作树和会话为准"
                        )
                    )
                })
        })
    }
}

#[derive(Serialize, Deserialize)]
pub enum Request {
    Send(Input, Option<Box<Posted>>),
    Detach,
    Park,
}

#[derive(Serialize, Deserialize)]
pub enum Record {
    Event(Event),
    Finished(Event, ReplyTiming),
    Posted(Posted),
    Cancelling,
    Idle,
    Detached,
}

pub struct Delivery {
    pub record: Record,
    pub previous: bool,
}

impl From<Event> for Delivery {
    fn from(event: Event) -> Self {
        Self {
            record: Record::Event(event),
            previous: false,
        }
    }
}

pub async fn relay(
    stream: impl AsyncRead + AsyncWrite + Unpin,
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

pub async fn write(writer: &mut (impl AsyncWriteExt + Unpin), bytes: &[u8]) -> Result<()> {
    writer.write_u32_le(bytes.len().try_into()?).await?;
    writer.write_all(bytes).await?;
    Ok(())
}

pub async fn read(reader: &mut (impl AsyncReadExt + Unpin)) -> Result<Vec<u8>> {
    let len = reader.read_u32_le().await? as usize;
    ensure!(
        len <= 256 * 1024 * 1024,
        "{}",
        t("Session packet is too large", "会话数据包过大")
    );
    let mut bytes = vec![0; len];
    reader.read_exact(&mut bytes).await?;
    Ok(bytes)
}

pub struct Worker {
    history: BufWriter<fs::File>,
    records: u64,
    turn_start: u64,
    started: Option<Instant>,
}

impl Worker {
    pub fn new() -> Result<Self> {
        Ok(Self {
            history: BufWriter::new(tempfile::tempfile()?),
            records: 0,
            turn_start: 0,
            started: None,
        })
    }

    fn record(&mut self, record: &Record) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(record)?;
        let len = u32::try_from(bytes.len())?;
        self.history.write_all(&len.to_le_bytes())?;
        self.history.write_all(&bytes)?;
        self.records += 1;
        Ok(bytes)
    }

    pub fn record_event(&mut self, event: Event) -> Result<Vec<u8>> {
        if matches!(
            event,
            Event::End(_) | Event::PromptError(_) | Event::Disconnected(_)
        ) && let Some(started) = self.started.take()
        {
            let timing = ReplyTiming {
                completed_at_ms: chrono::Utc::now().timestamp_millis(),
                elapsed: started.elapsed(),
                avg_tokens_per_sec: None,
            };
            return self.record(&Record::Finished(event, timing));
        }
        self.record(&Record::Event(event))
    }

    pub async fn attached(
        &mut self,
        server: &mut (impl AsyncRead + AsyncWrite + Unpin),
        events: &async_channel::Receiver<Event>,
        send: impl Fn(Input) -> bool,
    ) -> Result<()> {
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
                                if let Input::Prompt(_, attachments) | Input::Steer { attachments, .. } = &input {
                                    posted.images.clone_from(&attachments.images);
                                }
                                if posted.steer.is_none() {
                                    self.turn_start = self.records;
                                    self.started = Some(Instant::now());
                                }
                                self.record(&Record::Posted(*posted))?;
                            } else if matches!(input, Input::Cancel) && self.started.is_some() {
                                self.record(&Record::Cancelling)?;
                            }
                            ensure!(send(input), "{}", t("Session process has exited", "会话进程已退出"));
                        }
                    }
                    request = Box::pin(read(&mut reader));
                }
                event = events.recv() => {
                    let event = event.context(t("Session disconnected", "会话已断开"))?;
                    let bytes = self.record_event(event)?;
                    write(&mut writer, &bytes).await?;
                }
            }
        }
    }
}
