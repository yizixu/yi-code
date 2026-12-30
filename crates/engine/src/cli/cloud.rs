//! One host owns the engine. The relay only routes encrypted channels by public key.
use super::*;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use tokio::sync::watch;
use url::Url;

mod cache;
mod client;
mod identity;
mod server;
mod transport;
mod upload;
mod views;

pub use client::Device;
use identity::Registration;
pub use identity::{Host, Peer, Role, devices, forget, hosts, local_name, revoke, set_delegation};

pub const DEFAULT_RELAY: &str = "https://mobile.yicode.dev";
pub const INVITE_TTL: Duration = Duration::from_secs(120);
const RELAY_FILE: &str = "relay.json";
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(70);
const MAX_REQUESTS: usize = 32;

#[derive(Serialize, Deserialize)]
pub struct Relay {
    url: String,
    token: String,
}

impl Relay {
    fn origin(url: &str) -> Result<String> {
        let invalid = t(
            "Enter an HTTPS origin with an optional port, e.g. https://relay.example.com",
            "请输入 HTTPS 中继地址，可包含端口，例如 https://relay.example.com",
        );
        let url = url.trim();
        // 与手机地址解析保持一致，拒绝 URL 解析器自动折叠的路径和非标准 IPv4 地址。
        let address =
            regex::Regex::new(r"(?i-u)^https://(\[[0-9a-f:.]+\]|[a-z0-9.-]+)(?::[0-9]{1,5})?/?$")?;
        let supplied_host = &address.captures(url).context(invalid)?[1];
        let origin = Url::parse(url).context(invalid)?;
        let host = origin.host_str().context(invalid)?;
        ensure!(
            origin.port() != Some(0)
                && (supplied_host.starts_with('[') || supplied_host.eq_ignore_ascii_case(host))
                && !host.starts_with('.')
                && !host.ends_with('.')
                && !host.contains(".."),
            invalid
        );
        Ok(origin.origin().ascii_serialization())
    }

    fn validate(mut self) -> Result<Self> {
        self.url = Self::origin(&self.url)?;
        ensure!(
            self.token.len() == 43 && self.token.bytes().all(is_identifier_byte),
            t(
                "Enter a 43-character base64url relay token",
                "请输入 43 位 Base64URL 中继令牌"
            )
        );
        Ok(self)
    }

    pub fn load(dir: &Path) -> Result<Option<Self>> {
        let path = dir.join(RELAY_FILE);
        if !path.try_exists()? {
            return Ok(None);
        }
        let bytes = std::fs::read(path)?;
        let relay: Self = serde_json::from_slice(&bytes).map_err(|_| {
            anyhow::anyhow!(t("Invalid relay.json", "中继配置 relay.json 格式错误"))
        })?;
        relay.validate().map(Some)
    }

    pub fn save(dir: &Path, url: &str, token: &str) -> Result<Self> {
        let relay = Self {
            url: url.to_owned(),
            token: token.trim().to_owned(),
        }
        .validate()?;
        std::fs::create_dir_all(dir)?;
        yi_session::storage::save_json(dir, RELAY_FILE, &relay)?;
        Ok(relay)
    }

    pub fn url(&self) -> &str {
        &self.url
    }
}

pub(super) fn delegated(dir: &Path, host: &str) -> Result<Client> {
    Ok(Client::Cloud(Device::load(dir, host, true)?))
}
fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn check_command(command: &Command) -> Result<()> {
    ensure!(
        !matches!(
            command,
            Command::Host { .. }
                | Command::Fleet { .. }
                | Command::Serve(_)
                | Command::Mcp { .. }
                | Command::Skill { .. }
                | Command::Whoami
        ),
        ErrorCode::Unsupported.message(t(
            "Run this command on the host",
            "请直接在主机上执行此命令"
        ))
    );
    Ok(())
}

fn require_operator() -> Result<()> {
    // A managed session cannot act as the human operator of another engine.
    ensure!(
        std::env::var_os(SESSION_ID).is_none(),
        ErrorCode::Forbidden.message(t(
            "Use cloud sync from the workbench or a regular terminal",
            "请从工作台或普通终端使用云同步",
        ))
    );
    Ok(())
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Action {
    /// Create a single-use link valid for two minutes
    Invite {
        #[arg(long, value_enum, default_value = "operator")]
        role: Role,
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Read an Owner invitation link from stdin
    Pair {
        #[arg(long, default_value = "")]
        name: String,
    },
    /// List paired hosts
    List,
    /// Show devices authorized on this host
    Devices,
    /// Disconnect a device and revoke its authorization
    Revoke {
        #[arg(allow_hyphen_values = true)]
        id: String,
    },
    /// Remove a paired host and its local cache
    Forget {
        #[arg(allow_hyphen_values = true)]
        id: String,
    },
    /// Allow or block agent delegation to a paired host
    Delegate {
        #[arg(allow_hyphen_values = true)]
        id: String,
        #[arg(value_parser=["on", "off"])]
        mode: String,
    },
}

pub(super) fn run(dir: &Path, action: Action) -> Result<Value> {
    require_operator()?;
    match action {
        Action::Invite { role, workspace } => {
            let link = identity::invite(dir, role, workspace)?;
            return Ok(json!({"link":link,"expires_in": INVITE_TTL.as_secs()}));
        }
        Action::Pair { name } => {
            let mut link = String::new();
            std::io::BufRead::read_line(&mut std::io::stdin().lock().take(8192), &mut link)?;
            return Ok(json!(pair(dir, link.trim(), &name)?));
        }
        Action::List => return Ok(json!(hosts(dir)?)),
        Action::Devices => return Ok(json!(devices(dir)?)),
        Action::Revoke { id } => revoke(dir, &id)?,
        Action::Forget { id } => forget(dir, &id)?,
        Action::Delegate { id, mode } => set_delegation(dir, &id, mode == "on")?,
    }
    Ok(json!({"ok":true}))
}

pub fn pair(dir: &Path, link: &str, name: &str) -> Result<Host> {
    require_operator()?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(client::pair(dir, link, name))
}

pub struct Share {
    dir: PathBuf,
    device: String,
    status: watch::Receiver<(bool, String)>,
}

impl Share {
    pub fn start(dir: PathBuf, device: String) -> Result<Self> {
        require_operator()?;
        let relay = Relay::load(&dir)?.context(t(
            "Configure the relay in Settings → Multi-device sync",
            "请先在设置 → 多机同步中配置中继",
        ))?;
        let registration = Registration::start(&dir, &device, &relay.url)?;
        let (status, updates) = watch::channel((false, t("Connecting…", "正在连接…").to_owned()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        std::thread::Builder::new()
            .name("yi-cloud".into())
            .spawn(move || {
                runtime.block_on(async {
                    tokio::select! {
                        biased;
                        _ = status.closed() => {},
                        _ = server::serve(&registration, relay, &status) => {},
                    }
                });
            })?;
        Ok(Self {
            dir,
            device,
            status: updates,
        })
    }
    pub fn device(&self) -> &str {
        &self.device
    }
    pub fn status(&self) -> String {
        self.status.borrow().1.clone()
    }
    pub fn online(&self) -> bool {
        self.status.borrow().0 && self.status.has_changed().is_ok()
    }
    pub fn invite(&self, role: Role, workspace: Option<String>) -> Result<String> {
        ensure!(self.online(), identity::offline());
        identity::invite(&self.dir, role, workspace)
    }
    pub fn cancel_invite(&self, link: &str) -> Result<()> {
        identity::cancel(&self.dir, link)
    }
    pub fn invite_active(&self, link: &str) -> bool {
        self.online() && identity::active(&self.dir, link)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_is_bound_to_the_data_directory_and_requires_a_valid_origin_and_token() -> Result<()> {
        let host = tempfile::tempdir()?;
        let client = tempfile::tempdir()?;
        assert!(Relay::load(host.path())?.is_none());
        let token = "ab_5-".repeat(8) + "xyz";
        let initial = Relay::save(host.path(), "https://Relay.Example.org:8443/", &token)?;
        assert_eq!(initial.url(), "https://relay.example.org:8443");
        assert!(Relay::load(client.path())?.is_none());
        for invalid in [
            "http://localhost",
            "wss://relay.test",
            "https://",
            "https://a.test:0",
            "https://a.test:65536",
            "https://a.test/x/..",
            "https://a.test/path",
            "https://a.test/?key=private",
            "https://a.test#private",
            "https://user:private@host",
            "https://a.test\\bad",
            "https://a.test@b.test",
            "https://a..test",
            "https://relay_site.test",
            "https://127.1",
        ] {
            let error = Relay::save(host.path(), invalid, &token).err().unwrap();
            assert!(!format!("{error:#}").contains("private"));
        }
        for invalid in ["", "short", &"a".repeat(44), &("a".repeat(42) + "/")] {
            assert!(Relay::save(host.path(), "https://other.test", invalid).is_err());
        }
        let saved = Relay::load(host.path())?.unwrap();
        assert_eq!(saved.token, token);
        assert_eq!(saved.url(), initial.url());
        Relay::save(host.path(), "https://[::1]:9443", &"x".repeat(43))?;
        assert_eq!(
            Relay::load(host.path())?.unwrap().url(),
            "https://[::1]:9443"
        );
        assert_eq!(initial.url(), "https://relay.example.org:8443");
        let malformed = json!({"url":"https://test.invalid", "token": [token]});
        std::fs::write(host.path().join(RELAY_FILE), malformed.to_string())?;
        let error = Relay::load(host.path()).err().unwrap();
        assert!(!format!("{error:#}").contains(&token));
        Ok(())
    }

    #[test]
    fn cloud_destinations_are_explicit_and_cannot_choose_a_host_path() -> Result<()> {
        let args = Arguments::try_parse_from([
            "yi",
            "--cloud",
            "-work-2",
            "session",
            "watch-list",
            "--all",
        ])?;
        assert_eq!(args.cloud.as_deref(), Some("-work-2"));
        assert!(matches!(
            args.command,
            Command::Session {
                action: Session::WatchList { all: true, .. }
            }
        ));
        assert!(
            Arguments::try_parse_from(["yi", "--cloud", "work-2", "--data-dir", "local", "status"])
                .is_err()
        );
        for id in ["", "../other", "bad\nname", "   ", &"x".repeat(49)] {
            assert!(identity::validate_name(id).is_err());
        }
        let host = Arguments::try_parse_from(["yi", "serve", "--share", "-office"])?;
        assert!(check_command(&host.command).is_err());
        Ok(())
    }
}
