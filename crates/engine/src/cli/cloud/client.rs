use super::*;
use cache::{Cache, Snapshot};
use identity::Connection;
use std::sync::atomic::{AtomicU32, Ordering};
use transport::Channel;
use upload::Upload;

fn disconnected() -> CommandError {
    ErrorCode::Disconnected.message(t(
        "Connection interrupted. Check the host before retrying.",
        "连接中断，请先查询主机状态再决定是否重试",
    ))
}
fn timed_out() -> CommandError {
    ErrorCode::Timeout.message(t(
        "Cloud request timed out. Check the host before retrying.",
        "云端请求超时，请先查询主机状态再决定是否重试",
    ))
}

#[derive(Deserialize)]
struct Access {
    host: String,
    name: String,
    role: Role,
    workspace: Option<String>,
}

async fn login(
    dir: &Path,
    connection: &Connection,
    invite: Option<&str>,
) -> Result<(Channel, Access)> {
    let host = &connection.host;
    let socket = transport::connect(&host.url, "client", &host.id, None).await?;
    timeout(Duration::from_secs(20), async {
        let mut channel = Channel::initiate(socket, &connection.secret, &host.id).await?;
        channel
            .send(&json!({"name":connection.name,"kind":"desktop","invite":invite}))
            .await?;
        let response = channel.recv().await?;
        if response.get("error").is_some() {
            let error = serde_json::from_value::<CommandError>(response)?;
            // Only the authenticated host can invalidate the saved pairing.
            if invite.is_none() && error.code == ErrorCode::Forbidden {
                identity::remove(dir, &host.id, Some(&connection.secret))?;
            }
            return Err(error.into());
        }
        let access: Access = serde_json::from_value(response)?;
        identity::validate_name(&access.name)?;
        ensure!(
            access.host == host.id && access.role == Role::Owner && access.workspace.is_none(),
            identity::denied()
        );
        if invite.is_none() && access.name != host.name {
            identity::rename_host(dir, connection, &access.name)?;
        }
        Ok((channel, access))
    })
    .await
    .context(timed_out())?
}

pub(super) async fn pair(dir: &Path, link: &str, name: &str) -> Result<Host> {
    let (url, link) = identity::Link::parse(link)?;
    let name = if name.trim().is_empty() {
        std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| t("Computer", "电脑").to_owned())
    } else {
        name.trim().to_owned()
    };
    identity::validate_name(&name)?;
    let secret = identity::client_secret(dir, &link.host)?;
    let mut connection = Connection {
        host: Host {
            id: link.host,
            name: String::new(),
            url,
            role: Role::Owner,
            workspace: None,
            delegate: false,
        },
        secret,
        name,
    };
    let (mut channel, access) = login(dir, &connection, Some(&link.invite)).await?;
    connection.host.name = access.name;
    let host = identity::remember(dir, connection)?;
    channel.close().await;
    Ok(host)
}

#[derive(Clone)]
pub struct Device {
    pub(in crate::cli) host: Host,
    dir: PathBuf,
    delegated: bool,
    sender: async_channel::Sender<Event>,
    next: Arc<AtomicU32>,
}

enum Event {
    Send {
        id: u32,
        packet: Value,
        files: Upload,
        reply: async_channel::Sender<Result<Value>>,
    },
    Ack(u32),
    Cancel(u32),
}

// Cancelling a tab while it is waiting for data must also release the host IPC watch.
struct Pending<'a> {
    device: &'a Device,
    id: u32,
    receiver: async_channel::Receiver<Result<Value>>,
    cache: Cache,
    command: Command,
    last: Option<Snapshot>,
}
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let _ = self.device.sender.try_send(Event::Cancel(self.id));
    }
}
impl Pending<'_> {
    async fn read(&mut self) -> Result<Value> {
        let mut packet = self.receiver.recv().await.context(disconnected())??;
        if packet.get("error").is_some() {
            return Err(serde_json::from_value::<CommandError>(packet)?.into());
        }
        if packet.get("revision").is_none() {
            return packet
                .get_mut("result")
                .map(Value::take)
                .context(disconnected());
        }
        let snapshot = Snapshot::apply(self.last.as_ref(), &packet)?;
        let _ = identity::cache_snapshot(
            &self.device.dir,
            &self.device.host.id,
            &self.cache,
            &self.command,
            &snapshot,
        );
        let result = snapshot.value.clone();
        self.last = Some(snapshot);
        Ok(result)
    }
}

impl Device {
    /// Release this device's transport, including an idle socket held by a hidden view.
    pub fn disconnect(&self) {
        self.sender.close();
    }

    pub(in crate::cli) fn new(name: String, dir: &Path) -> Result<Self> {
        require_operator()?;
        Self::load(dir, &name, false)
    }
    pub(super) fn load(dir: &Path, target: &str, delegated: bool) -> Result<Self> {
        let connection = identity::connection(dir, target, delegated)?;
        let (sender, inbox) = async_channel::bounded(MAX_REQUESTS * 2);
        let worker = Worker {
            dir: dir.to_owned(),
            connection: connection.clone(),
            delegated,
            inbox,
            pending: BTreeMap::new(),
        };
        // The UI and CLI use separate short-lived runtimes. All clones of this client
        // send commands and subscriptions through a single long-lived socket.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        std::thread::Builder::new()
            .name("yi-client".into())
            .spawn(move || runtime.block_on(worker.run()))?;
        Ok(Self {
            host: connection.host,
            dir: dir.to_owned(),
            delegated,
            sender,
            next: Arc::new(AtomicU32::new(0)),
        })
    }
    pub(in crate::cli) fn cached(&self, command: &Command) -> Option<Value> {
        identity::connection(&self.dir, &self.host.id, self.delegated).ok()?;
        Cache::new(&self.dir, &self.host.id)
            .get(command)
            .map(|s| s.value)
    }
    async fn start(&self, mut command: Command) -> Result<Pending<'_>> {
        check_command(&command)?;
        if self.delegated {
            fleet::check_delegated(&command)?;
        }
        let files = Upload::open(prepare_inputs(&mut command)?)?;
        let cache = Cache::new(&self.dir, &self.host.id);
        let last = if self.delegated {
            None
        } else {
            cache.get(&command)
        };
        let id = self.next.fetch_add(1, Ordering::Relaxed) % i32::MAX as u32 + 1;
        let packet = json!({
            "id": id,
            "command": command,
            "files": files.files(),
            "delegated": self.delegated,
            "watch": command.is_watch(),
            "base": last.as_ref().map(|s| &s.revision),
        });
        let (reply, receiver) = async_channel::bounded(1);
        self.sender
            .send(Event::Send {
                id,
                packet,
                files,
                reply,
            })
            .await
            .map_err(|_| disconnected())?;
        Ok(Pending {
            device: self,
            id,
            receiver,
            cache,
            command,
            last,
        })
    }
    pub(in crate::cli) async fn request(&self, command: Command) -> Result<Value> {
        let wait = wait_duration(&command);
        timeout(DEADLINE + wait, async {
            self.start(command).await?.read().await
        })
        .await
        .context(timed_out())?
    }
    pub(in crate::cli) async fn watch(
        &self,
        command: Command,
        mut on_event: impl FnMut(Value) -> Result<()>,
    ) -> Result<()> {
        let mut watch = self.start(command).await?;
        let mut value = timeout(DEADLINE, watch.read())
            .await
            .context(timed_out())??;
        loop {
            on_event(value)?;
            self.sender
                .send(Event::Ack(watch.id))
                .await
                .map_err(|_| disconnected())?;
            value = watch.read().await?;
        }
    }
}

struct Worker {
    dir: PathBuf,
    connection: Connection,
    delegated: bool,
    inbox: async_channel::Receiver<Event>,
    pending: BTreeMap<u32, async_channel::Sender<Result<Value>>>,
}
impl Worker {
    fn check(&self) -> Result<()> {
        let saved = identity::connection(&self.dir, &self.connection.host.id, self.delegated)?;
        ensure!(
            saved.secret == self.connection.secret && saved.host.url == self.connection.host.url,
            identity::denied()
        );
        Ok(())
    }
    async fn run(mut self) {
        while let Ok(event) = self.inbox.recv().await {
            let Event::Send { ref reply, .. } = event else {
                continue;
            };
            if reply.is_closed() {
                continue;
            }
            let connected = async {
                self.connection =
                    identity::connection(&self.dir, &self.connection.host.id, self.delegated)?;
                login(&self.dir, &self.connection, None).await
            }
            .await;
            let (mut channel, access) = match connected {
                Ok(pair) => pair,
                Err(error) => {
                    let _ = reply.try_send(Err(error));
                    continue;
                }
            };
            self.connection.host.name = access.name;
            let result = self.connected(&mut channel, event).await;
            // A write might have reached the host. Never replay a pending request.
            let error = result.err().unwrap_or_else(|| disconnected().into());
            for (_, reply) in std::mem::take(&mut self.pending) {
                let _ = reply.try_send(Err(CommandError::from_error(&error).into()));
            }
        }
    }
    async fn connected(&mut self, channel: &mut Channel, first: Event) -> Result<()> {
        self.send(channel, first).await?;
        let mut checks = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                _ = checks.tick() => self.check()?,
                event = self.inbox.recv() => match event {
                    Ok(event) => self.send(channel, event).await?,
                    Err(_) => return Ok(()),
                },
                packet = channel.recv() => {
                    let packet = packet.context(disconnected())?;
                    let id = serde_json::from_value::<u32>(packet["id"].clone())?;
                    if let Some(reply) = self.pending.get(&id) {
                        let _ = reply.try_send(Ok(packet));
                    }
                }
            }
        }
    }
    async fn send(&mut self, channel: &mut Channel, event: Event) -> Result<()> {
        match event {
            Event::Send {
                id,
                packet,
                files,
                reply,
            } => {
                if reply.is_closed() {
                    return Ok(());
                }
                if self.pending.len() >= MAX_REQUESTS {
                    let _ = reply.try_send(Err(ErrorCode::Busy
                        .message(t("Too many concurrent requests", "并发请求过多"))
                        .into()));
                    return Ok(());
                }
                self.pending.insert(id, reply);
                self.check()?;
                channel.send(&packet).await?;
                files.send(channel).await?;
            }
            Event::Ack(id) => channel.send(&json!({"ack":id})).await?,
            Event::Cancel(id) => {
                if self.pending.remove(&id).is_some() {
                    channel.send(&json!({"cancel":id})).await?;
                }
            }
        }
        Ok(())
    }
}
