use super::{ChatHost, Connection, Conversation, Event};
use crate::cli::background::engine_worker;
use crate::cli::ipc::{self, ClientStream};
use crate::i18n::t;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use yi_session::{
    Session,
    worker::{Delivery, Record, Worker, read, relay, write},
};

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
    ipc::endpoint(&format!("session-{id}"))
}

#[derive(Serialize, Deserialize)]
struct Open {
    task: Conversation,
    directory: PathBuf,
    host: Option<ChatHost>,
    state_path: PathBuf,
}

pub fn open(
    task: Conversation,
    directory: PathBuf,
    host: Option<ChatHost>,
    state_path: PathBuf,
    resume: Option<Uuid>,
) -> Result<(Session, async_channel::Receiver<Delivery>)> {
    let id = resume.unwrap_or_else(Uuid::new_v4);
    let (session, inbox, ack) = Session::connected(id);
    if resume.is_some()
        && let (Some(connection), Some(host)) = (session.connection(), &host)
    {
        connection.set_extensions(host.cli.extensions.clone());
    }
    let (events, output) = async_channel::unbounded();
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
                    let client = timeout(START_TIMEOUT, connect(id, open)).await.context(t(
                        "Timed out connecting to background session",
                        "连接后台会话超时",
                    ))??;
                    relay(client, inbox, &events, ack).await
                })
            });
            if let Err(error) = result {
                let _ = events.try_send(Delivery {
                    previous: false,
                    record: Record::Event(Event::Disconnected(crate::tf!(
                        "Failed to connect to background session: {error:#}",
                        "后台会话连接失败：{error:#}"
                    ))),
                });
            }
        })?;
    Ok((session, output))
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}

async fn connect(id: Uuid, open: Option<Open>) -> Result<ClientStream> {
    let mut child = if open.is_some() {
        let executable = engine_worker()?;
        Some(
            crate::command::worker_command(&executable)
                .arg(WORKER_FLAG)
                .arg(id.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .context(t(
                    "Failed to start background session process",
                    "无法启动后台会话进程",
                ))?,
        )
    } else {
        None
    };
    let mut stream = loop {
        match ipc::connect(&pipe(id)).await {
            Ok(stream) => break stream,
            Err(e)
                if e.raw_os_error() == Some(231)
                    || (child.is_some() && e.kind() == std::io::ErrorKind::NotFound) =>
            {
                if let Some(child) = &mut child
                    && let Some(code) = child.try_wait()?
                {
                    bail!(
                        "{}",
                        crate::tf!(
                            "Background session process failed to start ({code})",
                            "后台会话进程启动失败 {code}"
                        )
                    );
                }
                sleep(Duration::from_millis(20)).await;
            }
            Err(e) => return Err(e.into()),
        }
    };
    #[cfg(target_os = "macos")]
    if let Some(child) = child {
        crate::command::reap_worker(child);
    }
    if let Some(open) = open {
        write(&mut stream, &serde_json::to_vec(&open)?).await?;
    }
    Ok(stream)
}

pub fn run(id: Uuid) -> Result<()> {
    runtime()?.block_on(async {
        let mut listener = ipc::Listener::bind(&pipe(id))?;
        let mut server = timeout(START_TIMEOUT, listener.accept()).await??;
        let open: Open = timeout(START_TIMEOUT, async {
            Result::<Open>::Ok(serde_json::from_slice(&read(&mut server).await?)?)
        }).await??;
        let slug = open.task.slug.clone();
        let (connection, events) = Connection::open(open.task, open.directory, open.host)?;
        let mut worker = Worker::new()?;
        loop {
            worker.attached(&mut server, &events, |input| connection.send(input)).await?;
            drop(server);
            let mut check = tokio::time::interval(Duration::from_secs(30));
            loop {
                tokio::select! {
                    connected = listener.accept() => {
                        server = connected?;
                        break;
                    }
                    Ok(event) = events.recv(), if !events.is_closed() || !events.is_empty() => {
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
