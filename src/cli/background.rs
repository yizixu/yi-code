use super::{CLI_PATH, Command, DATA_DIR, Group, GroupMember, Session};
use anyhow::{Context, Result, ensure};
#[cfg(windows)]
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle, process::CommandExt};
#[cfg(windows)]
use std::sync::Mutex;
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
#[cfg(windows)]
use uuid::Uuid;
#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation},
    Storage::FileSystem::FILE_SHARE_READ,
};

const HOST_FLAG: &str = "--cli-host";
pub const MCP_FLAG: &str = "--mcp-worker";

pub fn is_mcp_worker() -> bool {
    std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == MCP_FLAG)
}

pub fn is_headless() -> bool {
    std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--headless" || arg == HOST_FLAG)
}

pub fn is_host() -> bool {
    std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == HOST_FLAG)
}

impl Command {
    pub fn background_capable(&self) -> bool {
        match self {
            Self::Status
            | Self::Catalog { .. }
            | Self::Memory { .. }
            | Self::Schedule { .. }
            | Self::Provider {
                action: super::Provider::Models { refresh: false, .. },
            } => true,
            Self::Session { action } => !matches!(
                action,
                Session::Open { .. }
                    | Session::Close { .. }
                    | Session::Approve { .. }
                    | Session::New { activate: true, .. }
            ),
            Self::Group { action } => !matches!(
                action,
                Group::Open { .. }
                    | Group::Close { .. }
                    | Group::Member {
                        action: GroupMember::Open { .. } | GroupMember::Approve { .. }
                    }
            ),
            Self::Bot { action } => !matches!(action, super::Bot::Run { activate: true, .. }),
            _ => false,
        }
    }
}

fn lock_file(dir: &Path, name: &str) -> Result<File> {
    Ok(File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(name))?)
}

fn acquire(file: &File) -> Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(fs::TryLockError::WouldBlock) => Ok(false),
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

pub struct Lease {
    _owner: File,
    foreground: Option<File>,
}

impl Lease {
    pub fn enter(dir: &Path) -> Result<Option<Self>> {
        fs::create_dir_all(dir)?;
        let foreground = lock_file(dir, "window.lock")?;
        let owner = lock_file(dir, "controller.lock")?;
        if is_headless() {
            if !acquire(&owner)? || !acquire(&foreground)? {
                return Ok(None);
            }
            foreground.unlock()?;
            return Ok(Some(Self {
                _owner: owner,
                foreground: Some(foreground),
            }));
        }
        let start = Instant::now();
        while !acquire(&foreground)? {
            ensure!(
                start.elapsed() < Duration::from_millis(250),
                "此数据目录已有工作台窗口"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        while !acquire(&owner)? {
            ensure!(
                start.elapsed() < Duration::from_secs(15),
                "等待后台会话交接超时"
            );
            std::thread::sleep(Duration::from_millis(40));
        }
        Ok(Some(Self {
            _owner: foreground,
            foreground: None,
        }))
    }

    pub fn handoff_requested(&self) -> bool {
        let Some(window) = &self.foreground else {
            return false;
        };
        if acquire(window).unwrap_or(false) {
            let _ = window.unlock();
            false
        } else {
            true
        }
    }
}

pub(super) fn start(dir: &Path) -> Result<bool> {
    ensure!(
        dir.join("workspace.lock").is_file(),
        "没有运行中的工作台或后台会话"
    );
    let window = lock_file(dir, "window.lock")?;
    let controller = lock_file(dir, "controller.lock")?;
    if !acquire(&controller)? || !acquire(&window)? {
        return Ok(false);
    }
    drop(window);
    let state = fs::read(dir.join("ui_state.json")).context("没有运行中的工作台或后台会话")?;
    let state: serde_json::Value = serde_json::from_slice(&state)?;
    ensure!(
        state["background_sessions"]
            .as_object()
            .is_some_and(|map| !map.is_empty()),
        "没有运行中的工作台或后台会话"
    );
    let (cli, path) = if is_mcp_worker() {
        let cli = std::env::var_os(CLI_PATH).context("缺少工作台 CLI 路径")?;
        (PathBuf::from(cli), std::env::current_exe()?)
    } else {
        let cli = std::env::current_exe()?;
        let path = worker_executable(
            &cli.with_file_name(format!("yi-code{}", std::env::consts::EXE_SUFFIX)),
        )?;
        (cli, path)
    };
    drop(controller);
    #[cfg(windows)]
    for handle in [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
    }
    let mut command = std::process::Command::new(&path);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    command
        .arg(HOST_FLAG)
        .current_dir(path.parent().context("无法定位后台会话目录")?)
        .env(DATA_DIR, std::path::absolute(dir)?)
        .env(CLI_PATH, cli)
        .env_remove(super::SESSION_ID)
        .env_remove(super::WORKSPACE_ID)
        .env_remove(super::SKILLS)
        .env_remove(super::TOOLS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("无法启动后台会话控制器")?;
    Ok(true)
}

#[cfg(target_os = "macos")]
pub fn worker_executable(source: &Path) -> Result<PathBuf> {
    Ok(source.to_owned())
}

#[cfg(windows)]
pub fn worker_executable(source: &Path) -> Result<PathBuf> {
    static COPY: Mutex<Option<(PathBuf, File)>> = Mutex::new(None);
    let mut copy = COPY.lock().unwrap();
    if let Some((path, _)) = copy.as_ref() {
        return Ok(path.clone());
    }
    let dir = std::env::temp_dir().join("yi-code-workers");
    fs::create_dir_all(&dir)?;
    for entry in fs::read_dir(&dir)?.flatten() {
        let name = entry.file_name();
        if name
            .to_str()
            .and_then(|s| s.strip_suffix(".exe"))
            .is_some_and(|id| id.parse::<Uuid>().is_ok())
        {
            let _ = fs::remove_file(entry.path());
        }
    }
    let path = dir.join(format!("{}.exe", Uuid::new_v4()));
    let mut file = File::options()
        .create_new(true)
        .write(true)
        .share_mode(FILE_SHARE_READ)
        .open(&path)?;
    std::io::copy(&mut File::open(source)?, &mut file)?;
    drop(file);
    let guard = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&path)?;
    *copy = Some((path.clone(), guard));
    Ok(path)
}
