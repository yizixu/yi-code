use super::*;
use async_tungstenite::tungstenite::Message;
use futures_util::StreamExt;
use std::{collections::VecDeque, sync::Mutex};
use tokio::{
    sync::mpsc,
    task::{JoinHandle, JoinSet},
};
use transport::{Channel, Socket};
use views::View;

pub(super) async fn serve(
    registration: &Registration,
    relay: Relay,
    status: &watch::Sender<(bool, String)>,
) {
    let host = Arc::new(HostServer {
        relay,
        dir: registration.dir.clone(),
        id: registration.id.clone(),
        name: registration.name.clone(),
        secret: registration.secret.clone(),
        histories: Mutex::default(),
    });
    let mut delay = 1;
    loop {
        let error = match host.connect("host", &host.id).await {
            Ok(socket) => {
                delay = 1;
                let result = async {
                    registration.online(true)?;
                    status.send_replace((true, t("Sharing online", "共享已上线").to_owned()));
                    eprintln!(
                        "{}",
                        crate::tf!(
                            "Sharing {0} via {1}",
                            "正在共享 {0}，中继 {1}",
                            host.name,
                            host.relay.url()
                        )
                    );
                    host.accept(socket).await
                }
                .await;
                let _ = registration.online(false);
                match result {
                    Err(error) => error,
                    Ok(()) => return,
                }
            }
            Err(error) => error,
        };
        let detail = crate::tf!(
            "{error:#}. Retrying in {delay}s",
            "{error:#}，{delay} 秒后重试"
        );
        eprintln!("yi: {detail}");
        status.send_replace((false, detail));
        tokio::time::sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(30);
    }
}

struct HostServer {
    relay: Relay,
    dir: PathBuf,
    id: String,
    name: String,
    secret: String,
    // A cursor can only refer to data already available to this exact authorization.
    histories: Mutex<VecDeque<(Uuid, cache::History)>>,
}

impl HostServer {
    async fn connect(&self, role: &str, id: &str) -> Result<Socket> {
        transport::connect(&self.relay.url, role, id, Some(&self.relay.token)).await
    }
    async fn accept(self: &Arc<Self>, mut socket: Socket) -> Result<()> {
        let mut channels = JoinSet::new();
        loop {
            let id = match timeout(HEARTBEAT_TIMEOUT, socket.next()).await? {
                Some(Ok(Message::Text(id))) => id,
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                Some(Err(error)) => return Err(error.into()),
                _ => bail!(t("Cloud relay disconnected", "云中继已断开")),
            };
            while channels.try_join_next().is_some() {}
            if channels.len() >= 32 {
                continue;
            }
            let host = self.clone();
            channels.spawn(async move {
                let _ = host.channel(&id).await;
            });
        }
    }
    async fn channel(self: Arc<Self>, id: &str) -> Result<()> {
        let socket = self.connect("channel", id).await?;
        let (mut channel, login) = timeout(Duration::from_secs(15), async {
            let (mut channel, client) = Channel::accept(socket, &self.secret).await?;
            let login: identity::Login = serde_json::from_value(channel.recv().await?)?;
            let authorized = login.authorize(&self.dir, client);
            Ok::<_, anyhow::Error>((channel, authorized))
        })
        .await??;
        let peer = match login {
            Ok(peer) => peer,
            Err(error) => {
                channel.send(&error_response(&error)).await?;
                channel.close().await;
                return Ok(());
            }
        };
        channel
            .send(&json!({
                "host": self.id,
                "name": self.name,
                "role": peer.role,
                "workspace": peer.workspace,
            }))
            .await?;
        let session = Arc::new(SessionContext { host: self, peer });
        tokio::select! {
            result = session.run(&mut channel) => result,
            result = session.until_revoked() => result,
        }
    }
    fn snapshot(&self, grant: Uuid, id: u32, base: Option<&str>, value: Value) -> Value {
        let mut histories = self.histories.lock().unwrap();
        let mut history = histories
            .iter()
            .position(|(key, _)| *key == grant)
            .and_then(|index| histories.remove(index))
            .map(|(_, h)| h)
            .unwrap_or_default();
        let packet = history.reply(id, base, value);
        histories.push_front((grant, history));
        histories.truncate(8);
        packet
    }
}

struct SessionContext {
    host: Arc<HostServer>,
    peer: Peer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    id: u32,
    command: Option<Command>,
    view: Option<View>,
    #[serde(default)]
    watch: bool,
    #[serde(default)]
    delegated: bool,
    #[serde(default)]
    files: Vec<(String, u64)>,
    base: Option<String>,
}

struct Task {
    handle: JoinHandle<()>,
    ack: mpsc::Sender<()>,
}
impl Drop for Task {
    fn drop(&mut self) {
        self.handle.abort();
    }
}
struct Response {
    id: u32,
    task: tokio::task::Id,
    packet: Value,
    done: bool,
}
impl Response {
    fn new(id: u32, packet: Value, done: bool) -> Self {
        Self {
            id,
            task: tokio::task::id(),
            packet,
            done,
        }
    }
}

impl SessionContext {
    fn check(&self) -> Result<()> {
        ensure!(
            devices(&self.host.dir)?.contains(&self.peer),
            identity::denied()
        );
        Ok(())
    }
    async fn until_revoked(&self) -> Result<()> {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            self.check()?;
        }
    }
    async fn run(self: &Arc<Self>, channel: &mut Channel) -> Result<()> {
        let (sender, mut outgoing) = mpsc::channel::<Response>(4);
        let mut tasks = BTreeMap::<u32, Task>::new();
        loop {
            let packet = tokio::select! {
                Some(response) = outgoing.recv() => {
                    // A cancelled subscription can still have a frame in the queue.
                    let id = response.id;
                    if tasks.get(&id).is_some_and(|task| task.handle.id() == response.task) {
                        self.check()?;
                        channel.send(&response.packet).await?;
                        if response.done {
                            tasks.remove(&id);
                        }
                    }
                    continue;
                }
                packet = channel.recv() => packet?,
            };
            if let Some(id) = packet.get("cancel") {
                tasks.remove(&serde_json::from_value::<u32>(id.clone())?);
                continue;
            }
            if let Some(id) = packet.get("ack") {
                if let Some(task) = tasks.get(&serde_json::from_value::<u32>(id.clone())?) {
                    let _ = task.ack.try_send(());
                }
                continue;
            }
            let mut request: Call = serde_json::from_value(packet)?;
            let id = request.id;
            ensure!(
                (1..=i32::MAX as u32).contains(&id) && !tasks.contains_key(&id),
                "Invalid request ID"
            );
            self.check()?;
            let staged = match (&mut request.command, &request.view) {
                (Some(command), None)
                    if self.peer.role == Role::Owner && self.peer.workspace.is_none() =>
                {
                    check_command(command)?;
                    ensure!(
                        !request.delegated || request.files.is_empty(),
                        identity::denied()
                    );
                    // Attachments follow the request without interleaving other messages.
                    let files = std::mem::take(&mut request.files);
                    timeout(
                        DEADLINE,
                        upload::receive(&self.host.dir, channel, command, files),
                    )
                    .await??
                }
                (None, Some(_)) if !request.delegated && request.files.is_empty() => Vec::new(),
                _ => {
                    let mut denied = json!(identity::denied());
                    denied["id"] = json!(id);
                    channel.send(&denied).await?;
                    continue;
                }
            };
            if tasks.len() >= MAX_REQUESTS {
                let error =
                    ErrorCode::Busy.message(t("Too many concurrent requests", "并发请求过多"));
                let mut packet = json!(error);
                packet["id"] = json!(id);
                channel.send(&packet).await?;
                continue;
            }
            let (ack, acknowledged) = mpsc::channel(1);
            let context = self.clone();
            let reply = sender.clone();
            let handle = tokio::spawn(async move {
                let result = context.execute(request, staged, &reply, acknowledged).await;
                let packet = result.unwrap_or_else(|error| {
                    let mut packet = error_response(&error);
                    packet["id"] = json!(id);
                    packet
                });
                let _ = reply.send(Response::new(id, packet, true)).await;
            });
            tasks.insert(id, Task { handle, ack });
        }
    }

    async fn execute(
        &self,
        mut call: Call,
        staged: Vec<tempfile::TempDir>,
        sender: &mpsc::Sender<Response>,
        mut ack: mpsc::Receiver<()>,
    ) -> Result<Value> {
        self.check()?;
        let dir = &self.host.dir;
        let scope = self.peer.workspace.as_deref();
        let id = call.id;
        let mut base = call.base;
        let (command, cacheable) = if let Some(mut command) = call.command.take() {
            ensure!(
                call.watch == command.is_watch(),
                "Expected matching subscription flag"
            );
            if call.delegated {
                fleet::check_target(dir, &mut command, &self.peer.name).await?;
            }
            let cacheable = !call.delegated && cache::Cache::supports(&command);
            (Some(command), cacheable)
        } else {
            let view = call.view.as_ref().context("Missing view")?;
            let command = if call.watch {
                Some(Command::Session {
                    action: views::subscription(scope, view)?,
                })
            } else {
                None
            };
            (command, view.method == "GET")
        };
        if !call.watch {
            let result = if let Some(command) = command {
                let redact =
                    call.delegated && matches!(command, Command::Bot { action: Bot::List });
                let mut result = dispatch_prepared(dir, command, false, staged).await?;
                if redact {
                    fleet::redact_bot_prompts(&mut result);
                }
                result
            } else {
                views::call(
                    dir,
                    self.peer.role,
                    scope,
                    call.view.as_ref().context("Missing view")?,
                )
                .await?
            };
            if cacheable {
                return Ok(self
                    .host
                    .snapshot(self.peer.grant, id, base.as_deref(), result));
            }
            return Ok(json!({"id":id,"result":result}));
        }
        let request = Request::new(command.context("Missing subscription")?);
        let mut stream = open_request(&pipe_name(dir)?, &request, None).await?;
        let mut initial = true;
        loop {
            let reply: Reply = read_packet(&mut stream).await.context(
                ErrorCode::Disconnected
                    .message(t("Session subscription disconnected", "会话订阅已断开")),
            )?;
            let mut value = reply.map_err(anyhow::Error::new)?;
            if let Some(view) = &call.view {
                value = views::call(dir, self.peer.role, scope, view).await?;
            }
            let packet = self
                .host
                .snapshot(self.peer.grant, id, base.as_deref(), value);
            let revision = packet["revision"].as_str().context("Missing revision")?;
            if initial || Some(revision) != base.as_deref() {
                base = Some(revision.to_owned());
                initial = false;
                sender.send(Response::new(id, packet, false)).await?;
                ack.recv().await.context("Subscription closed")?;
            }
            // The engine keeps only the latest update until the remote consumer is ready.
            stream.write_u8(1).await?;
            stream.flush().await?;
        }
    }
}
