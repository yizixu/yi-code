use super::*;
use std::fs::{File, OpenOptions};
use yi_session::storage::{read_json, save_json};

const STATE: &str = "connections.json";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Owner,
    Operator,
    Viewer,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Host {
    pub id: String,
    pub name: String,
    pub url: String,
    pub role: Role,
    pub workspace: Option<String>,
    pub delegate: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub role: Role,
    pub workspace: Option<String>,
    pub(super) grant: Uuid,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Connection {
    pub host: Host,
    pub secret: String,
    pub name: String,
}

#[derive(Serialize, Deserialize)]
struct Invitation {
    digest: String,
    expires: i64,
    role: Role,
    workspace: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Sharing {
    url: String,
    invite: Option<Invitation>,
}

#[derive(Serialize, Deserialize)]
struct LocalIdentity {
    name: String,
    secret: String,
    id: String,
}

#[derive(Serialize, Deserialize, Default)]
struct State {
    local: Option<LocalIdentity>,
    sharing: Option<Sharing>,
    devices: Vec<Peer>,
    connections: Vec<Connection>,
}

fn load(dir: &Path) -> Result<State> {
    let path = dir.join(STATE);
    if !path.try_exists()? {
        return Ok(State::default());
    }
    read_json(&path)
        .map_err(|_| anyhow::anyhow!(t("Cannot read device identities", "无法读取设备身份")))
}

fn lock_file(dir: &Path, name: &str) -> Result<File> {
    std::fs::create_dir_all(dir)?;
    Ok(OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(dir.join(name))?)
}

// The GUI, the sharing task and independent CLI processes all edit this file.
fn edit<T>(dir: &Path, f: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
    let lock = lock_file(dir, "connections.lock")?;
    lock.lock()?;
    let mut state = load(dir)?;
    let result = f(&mut state)?;
    save_json(dir, STATE, &state)?;
    Ok(result)
}

pub(super) fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty()
            && name.trim() == name
            && name.chars().count() <= 48
            && !name.contains(['/', '\\'])
            && !name.chars().any(char::is_control),
        t(
            "Enter a device name of 1–48 characters without slashes or control characters",
            "请输入 1 至 48 个字符的设备名，不能包含斜杠或控制字符"
        )
    );
    Ok(())
}

pub(super) fn offline() -> CommandError {
    ErrorCode::Disconnected.message(t(
        "Start sharing this computer first",
        "请先开启共享本机并等待上线",
    ))
}

pub(super) fn denied() -> CommandError {
    ErrorCode::Forbidden.message(t(
        "Invalid invitation or access revoked. Pair again.",
        "邀请无效或设备授权已撤销，请重新配对",
    ))
}

pub fn hosts(dir: &Path) -> Result<Vec<Host>> {
    Ok(load(dir)?.connections.into_iter().map(|c| c.host).collect())
}

pub fn local_name(dir: &Path) -> Result<Option<String>> {
    Ok(load(dir)?.local.map(|local| local.name))
}

pub fn devices(dir: &Path) -> Result<Vec<Peer>> {
    Ok(load(dir)?.devices)
}

pub(super) fn client_secret(dir: &Path, host: &str) -> Result<String> {
    // Re-pairing an existing host updates the grant on that device.
    if let Some(existing) = load(dir)?
        .connections
        .into_iter()
        .find(|c| c.host.id == host)
    {
        return Ok(existing.secret);
    }
    Ok(transport::keypair()?.0)
}

pub(super) fn connection(dir: &Path, target: &str, delegated: bool) -> Result<Connection> {
    let state = load(dir)?;
    let found = if let Some(c) = state.connections.iter().find(|c| c.host.id == target) {
        c
    } else {
        let mut matches = state
            .connections
            .iter()
            .filter(|c| !delegated && !valid_key(target) && c.host.name == target);
        let found = matches
            .next()
            .context(ErrorCode::Forbidden.message(t("Pair this host first", "请先配对该主机")))?;
        ensure!(
            matches.next().is_none(),
            ErrorCode::Conflict.message(t(
                "Ambiguous host name, use the host ID",
                "主机名重复，请指定主机 ID"
            ))
        );
        found
    };
    ensure!(
        found.host.role == Role::Owner
            && found.host.workspace.is_none()
            && (!delegated || found.host.delegate),
        denied()
    );
    Ok(found.clone())
}

pub(super) fn remember(dir: &Path, connection: Connection) -> Result<Host> {
    edit(dir, |state| {
        let host = connection.host.clone();
        state.connections.retain(|c| c.host.id != host.id);
        state.connections.push(connection);
        Ok(host)
    })
}

pub(super) fn rename_host(dir: &Path, connection: &Connection, name: &str) -> Result<()> {
    edit(dir, |state| {
        let saved = state
            .connections
            .iter_mut()
            .find(|c| c.host.id == connection.host.id && c.secret == connection.secret)
            .context(denied())?;
        saved.host.name = name.to_owned();
        Ok(())
    })
}

pub(super) fn cache_snapshot(
    dir: &Path,
    host: &str,
    cache: &cache::Cache,
    command: &Command,
    snapshot: &cache::Snapshot,
) -> Result<()> {
    // Serialize against forget/revoke so a late response can't resurrect a deleted cache.
    let lock = lock_file(dir, "connections.lock")?;
    lock.lock_shared()?;
    connection(dir, host, false)?;
    cache.put(command, snapshot)
}

pub fn set_delegation(dir: &Path, id: &str, enabled: bool) -> Result<()> {
    edit(dir, |state| {
        let c = state
            .connections
            .iter_mut()
            .find(|c| c.host.id == id && c.host.role == Role::Owner && c.host.workspace.is_none())
            .context(denied())?;
        c.host.delegate = enabled;
        Ok(())
    })
}

pub fn revoke(dir: &Path, id: &str) -> Result<()> {
    edit(dir, |state| {
        let index = state
            .devices
            .iter()
            .position(|d| d.id == id)
            .context(denied())?;
        state.devices.remove(index);
        Ok(())
    })
}

pub fn forget(dir: &Path, id: &str) -> Result<()> {
    remove(dir, id, None)
}

pub(super) fn remove(dir: &Path, id: &str, secret: Option<&str>) -> Result<()> {
    edit(dir, |state| {
        let index = state
            .connections
            .iter()
            .position(|c| c.host.id == id && secret.is_none_or(|s| s == c.secret))
            .context(denied())?;
        cache::Cache::new(dir, id).clear()?;
        state.connections.remove(index);
        Ok(())
    })
}

pub(super) struct Registration {
    pub dir: PathBuf,
    pub name: String,
    pub secret: String,
    pub id: String,
    url: String,
    _lease: File,
}

impl Registration {
    pub fn start(dir: &Path, name: &str, url: &str) -> Result<Self> {
        validate_name(name)?;
        let lease = lock_file(dir, "sharing.lock")?;
        lease
            .try_lock()
            .context(t("Already sharing this host", "本机已开启共享"))?;
        let (secret, id) = edit(dir, |state| {
            state.sharing = None;
            let local = match &mut state.local {
                Some(local) => {
                    local.name = name.to_owned();
                    local
                }
                None => {
                    let (secret, id) = transport::keypair()?;
                    state.local.insert(LocalIdentity {
                        name: name.to_owned(),
                        secret,
                        id,
                    })
                }
            };
            Ok((local.secret.clone(), local.id.clone()))
        })?;
        Ok(Self {
            dir: dir.to_owned(),
            name: name.to_owned(),
            secret,
            id,
            url: url.to_owned(),
            _lease: lease,
        })
    }
    pub fn online(&self, active: bool) -> Result<()> {
        edit(&self.dir, |state| {
            state.sharing = active.then(|| Sharing {
                url: self.url.clone(),
                invite: None,
            });
            Ok(())
        })
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        let _ = self.online(false);
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Link {
    v: u8,
    pub host: String,
    name: String,
    pub invite: String,
}
impl Link {
    pub fn parse(link: &str) -> Result<(String, Self)> {
        let invalid = || ErrorCode::Rejected.message(t("Invalid pairing link", "配对链接无效"));
        let (url, encoded) = link.split_once("/#pair=").context(invalid())?;
        ensure!(encoded.len() <= 4096 && !url.ends_with('/'), invalid());
        let bytes = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| invalid())?;
        let data: Self = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        ensure!(
            data.v == 2 && valid_key(&data.host) && valid_key(&data.invite),
            invalid()
        );
        validate_name(&data.name)?;
        Ok((Relay::origin(url)?, data))
    }
}

fn valid_key(s: &str) -> bool {
    s.len() == 43 && URL_SAFE_NO_PAD.decode(s).is_ok_and(|v| v.len() == 32)
}
fn hash(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(value))
}

pub(super) fn invite(dir: &Path, role: Role, workspace: Option<String>) -> Result<String> {
    ensure!(
        workspace
            .as_deref()
            .is_none_or(|id| role != Role::Owner && views::workspace_id(id)),
        t("Invalid workspace or permission", "工作区或授权范围无效")
    );
    edit(dir, |state| {
        let shared = state.sharing.as_mut().context(offline())?;
        // A killed process can leave its last state on disk, but cannot retain this lock.
        match lock_file(dir, "sharing.lock")?.try_lock() {
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
            Ok(()) => bail!(offline()),
        }
        let local = state.local.as_ref().context(offline())?;
        let (invite, _) = transport::keypair()?;
        shared.invite = Some(Invitation {
            digest: hash(&invite),
            expires: chrono::Utc::now().timestamp() + INVITE_TTL.as_secs() as i64,
            role,
            workspace,
        });
        let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&Link {
            v: 2,
            host: local.id.clone(),
            name: local.name.clone(),
            invite,
        })?);
        Ok(format!("{}/#pair={encoded}", shared.url))
    })
}

impl Invitation {
    fn matches(&self, token: &str) -> bool {
        self.expires > chrono::Utc::now().timestamp() && self.digest == hash(token)
    }
}

pub(super) fn active(dir: &Path, link: &str) -> bool {
    let Ok((_, data)) = Link::parse(link) else {
        return false;
    };
    load(dir)
        .ok()
        .and_then(|s| s.sharing?.invite)
        .is_some_and(|i| i.matches(&data.invite))
}
pub(super) fn cancel(dir: &Path, link: &str) -> Result<()> {
    let (_, data) = Link::parse(link)?;
    edit(dir, |state| {
        if let Some(sharing) = &mut state.sharing
            && sharing
                .invite
                .as_ref()
                .is_some_and(|i| i.matches(&data.invite))
        {
            sharing.invite = None;
        }
        Ok(())
    })
}

#[derive(Deserialize)]
pub(super) struct Login {
    name: String,
    kind: String,
    invite: Option<String>,
}
impl Login {
    fn allowed(&self, role: Role) -> bool {
        matches!(
            (self.kind.as_str(), role),
            ("desktop", Role::Owner) | ("mobile", Role::Viewer | Role::Operator)
        )
    }
    pub fn authorize(self, dir: &Path, id: String) -> Result<Peer> {
        if let Some(token) = &self.invite {
            validate_name(&self.name)?;
            return edit(dir, |state| {
                let invitation = state
                    .sharing
                    .as_mut()
                    .and_then(|s| s.invite.take())
                    .context(denied())?;
                ensure!(
                    invitation.matches(token) && self.allowed(invitation.role),
                    denied()
                );
                let peer = Peer {
                    id,
                    name: self.name.clone(),
                    role: invitation.role,
                    workspace: invitation.workspace,
                    grant: Uuid::new_v4(),
                };
                state.devices.retain(|d| d.id != peer.id);
                state.devices.push(peer.clone());
                Ok(peer)
            });
        }
        devices(dir)?
            .into_iter()
            .find(|d| d.id == id && self.allowed(d.role))
            .context(denied())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login(kind: &str, invite: Option<&str>) -> Login {
        Login {
            name: "测试设备".into(),
            kind: kind.into(),
            invite: invite.map(str::to_owned),
        }
    }

    #[test]
    fn invitation_is_bound_to_role_scope_and_sharing_lifetime() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let host = Registration::start(dir, "主机", DEFAULT_RELAY)?;
        let id = host.id.clone();
        assert!(invite(dir, Role::Owner, None).is_err());
        host.online(true)?;
        assert!(invite(dir, Role::Owner, Some("work".into())).is_err());
        let link = invite(dir, Role::Viewer, Some("work".into()))?;
        let (origin, data) = Link::parse(&link)?;
        assert_eq!(origin, DEFAULT_RELAY);
        assert_eq!(data.host, id);
        assert!(!std::fs::read_to_string(dir.join(STATE))?.contains(&data.invite));
        assert!(
            login("desktop", Some(&data.invite))
                .authorize(dir, "wrong".into())
                .is_err()
        );
        let peer = login("mobile", Some(&data.invite)).authorize(dir, "phone".into())?;
        assert_eq!(peer.workspace.as_deref(), Some("work"));
        assert_eq!(peer.role, Role::Viewer);
        assert!(!active(dir, &link));
        let link = invite(dir, Role::Owner, None)?;
        let token = Link::parse(&link)?.1.invite;
        drop(host);
        let restarted = Registration::start(dir, "办公室", DEFAULT_RELAY)?;
        restarted.online(true)?;
        assert_eq!(restarted.id, id);
        assert!(
            login("desktop", Some(&token))
                .authorize(dir, "pc".into())
                .is_err()
        );
        assert_eq!(login("mobile", None).authorize(dir, "phone".into())?, peer);
        assert!(
            login("desktop", None)
                .authorize(dir, "phone".into())
                .is_err()
        );
        revoke(dir, "phone")?;
        assert!(
            login("mobile", None)
                .authorize(dir, "phone".into())
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn racing_pairings_consume_the_invitation_once() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let host = Registration::start(dir, "主机", DEFAULT_RELAY)?;
        host.online(true)?;
        let old = invite(dir, Role::Owner, None)?;
        let link = invite(dir, Role::Owner, None)?;
        cancel(dir, &old)?;
        assert!(active(dir, &link));
        let token = Link::parse(&link)?.1.invite;
        let success = std::thread::scope(|scope| {
            let pair = |id| {
                login("desktop", Some(&token))
                    .authorize(dir, String::from(id))
                    .is_ok()
            };
            let first = scope.spawn(move || pair("first"));
            let second = scope.spawn(move || pair("second"));
            [first.join().unwrap(), second.join().unwrap()]
        });
        assert_ne!(success[0], success[1]);
        assert_eq!(devices(dir)?.len(), 1);
        assert!(!active(dir, &link));
        let link = invite(dir, Role::Operator, None)?;
        edit(dir, |state| {
            state
                .sharing
                .as_mut()
                .unwrap()
                .invite
                .as_mut()
                .unwrap()
                .expires = 0;
            Ok(())
        })?;
        assert!(!active(dir, &link));
        let expired = Link::parse(&link)?.1.invite;
        assert!(
            login("mobile", Some(&expired))
                .authorize(dir, "phone".into())
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn duplicate_names_require_an_id_and_delegation_is_per_host() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        for id in ["one", "two"] {
            let host = Host {
                id: id.into(),
                name: "主机".into(),
                url: DEFAULT_RELAY.into(),
                role: Role::Owner,
                workspace: None,
                delegate: false,
            };
            remember(
                dir,
                Connection {
                    host,
                    secret: "local".into(),
                    name: "笔记本".into(),
                },
            )?;
        }
        assert!(connection(dir, "主机", false).is_err());
        assert!(connection(dir, "one", true).is_err());
        set_delegation(dir, "one", true)?;
        assert!(connection(dir, "one", true).is_ok());
        assert!(connection(dir, "two", true).is_err());
        assert!(remove(dir, "one", Some("stale")).is_err());
        forget(dir, "one")?;
        assert_eq!(connection(dir, "主机", false)?.host.id, "two");
        Ok(())
    }
}
