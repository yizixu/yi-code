use super::{CLI_PATH, Command, DATA_DIR, Group, GroupMember, Session};
use crate::i18n::t;
use anyhow::{Context, Result, ensure};
#[cfg(windows)]
use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle, process::CommandExt};
#[cfg(windows)]
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};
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
    Storage::FileSystem::{DeleteFileW, FILE_SHARE_READ},
};

const HOST_FLAG: &str = "--cli-host";
pub const MCP_FLAG: &str = "--mcp-worker";

pub fn is_mcp_worker() -> bool {
    std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == MCP_FLAG)
}

pub fn is_host() -> bool {
    std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == HOST_FLAG)
}

pub(super) fn cli_executable() -> Result<PathBuf> {
    if is_host()
        || is_mcp_worker()
        || crate::acp::worker::worker_id().is_some()
        || crate::acp::mux::is_mux_worker()
    {
        return Ok(PathBuf::from(std::env::var_os(CLI_PATH).context(t(
            "Missing workbench CLI path",
            "缺少工作台 CLI 路径",
        ))?));
    }
    let exe = std::env::current_exe()?;
    let bin_name = format!("yi{}", std::env::consts::EXE_SUFFIX);
    let sibling = exe.with_file_name(&bin_name);
    if !sibling.is_file()
        && let Some(parent) = exe.parent()
        && parent.file_name().is_some_and(|n| n == "deps")
        && let Some(target_dir) = parent.parent()
    {
        let candidate = target_dir.join(&bin_name);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Ok(sibling)
}

pub(crate) fn engine_worker() -> Result<PathBuf> {
    if is_host()
        || is_mcp_worker()
        || crate::acp::worker::worker_id().is_some()
        || crate::acp::mux::is_mux_worker()
    {
        return Ok(std::env::current_exe()?);
    }
    worker_executable(&cli_executable()?)
}

impl Command {
    pub fn background_capable(&self) -> bool {
        match self {
            Self::Status
            | Self::Catalog { .. }
            | Self::Project { .. }
            | Self::Workspace { .. }
            | Self::Settings { .. }
            | Self::Git { .. }
            | Self::Memory { .. }
            | Self::Schedule { .. }
            | Self::Flow { .. }
            | Self::Provider {
                action:
                    super::Provider::List
                    | super::Provider::Models { .. }
                    | super::Provider::Enable { .. }
                    | super::Provider::Disable { .. },
            } => true,
            Self::Script { action } => !matches!(action, super::Script::Run { .. }),
            Self::Session { action } => !matches!(
                action,
                Session::Open { .. } | Session::Close { .. } | Session::New { activate: true, .. }
            ),
            Self::Group { action } => !matches!(
                action,
                Group::Open { .. }
                    | Group::Close { .. }
                    | Group::Member {
                        action: GroupMember::Open { .. }
                            | GroupMember::Approve { confirm: false, .. }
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
    pub fn desktop(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let foreground = lock_file(dir, "window.lock")?;
        let owner = lock_file(dir, "controller.lock")?;
        let start = Instant::now();
        while !acquire(&foreground)? {
            ensure!(
                start.elapsed() < Duration::from_millis(250),
                t(
                    "A workbench window is already open for this data directory",
                    "此数据目录已有工作台窗口"
                )
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        while !acquire(&owner)? {
            ensure!(
                start.elapsed() < Duration::from_secs(15),
                t(
                    "Timed out waiting for background session handoff",
                    "等待后台会话交接超时"
                )
            );
            std::thread::sleep(Duration::from_millis(40));
        }
        Ok(Self {
            _owner: foreground,
            foreground: None,
        })
    }

    pub fn headless(dir: &Path) -> Result<Option<Self>> {
        fs::create_dir_all(dir)?;
        let foreground = lock_file(dir, "window.lock")?;
        let owner = lock_file(dir, "controller.lock")?;
        if !acquire(&owner)? || !acquire(&foreground)? {
            return Ok(None);
        }
        foreground.unlock()?;
        Ok(Some(Self {
            _owner: owner,
            foreground: Some(foreground),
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
        t(
            "No running workbench or background session",
            "没有运行中的工作台或后台会话"
        )
    );
    let window = lock_file(dir, "window.lock")?;
    let controller = lock_file(dir, "controller.lock")?;
    if !acquire(&controller)? || !acquire(&window)? {
        return Ok(false);
    }
    drop(window);
    let state = fs::read(dir.join("ui_state.json")).context(t(
        "No running workbench or background session",
        "没有运行中的工作台或后台会话",
    ))?;
    let state: serde_json::Value = serde_json::from_slice(&state)?;
    ensure!(
        state["background_sessions"]
            .as_object()
            .is_some_and(|map| !map.is_empty()),
        t(
            "No running workbench or background session",
            "没有运行中的工作台或后台会话"
        )
    );
    let cli = cli_executable()?;
    let path = engine_worker()?;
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
        .current_dir(path.parent().context(t(
            "Failed to locate background session directory",
            "无法定位后台会话目录",
        ))?)
        .env(DATA_DIR, std::path::absolute(dir)?)
        .env(CLI_PATH, cli)
        .env_remove(super::SESSION_ID)
        .env_remove(super::WORKSPACE_ID)
        .env_remove(super::MANAGED_RUNTIME)
        .env_remove(super::SKILLS)
        .env_remove(super::TOOLS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context(t(
            "Failed to start background session controller",
            "无法启动后台会话控制器",
        ))?;
    Ok(true)
}

#[cfg(target_os = "macos")]
pub fn worker_executable(source: &Path) -> Result<PathBuf> {
    Ok(source.to_owned())
}

#[cfg(windows)]
pub fn worker_executable(source: &Path) -> Result<PathBuf> {
    static COPIES: LazyLock<Mutex<HashMap<PathBuf, (PathBuf, File)>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let source = std::path::absolute(source)?;
    let mut copies = COPIES.lock().unwrap();
    if let Some((path, _)) = copies.get(&source) {
        return Ok(path.clone());
    }
    let mut executable = File::open(&source).with_context(|| {
        crate::tf!(
            "Failed to open worker executable: {}",
            "无法打开 Worker 程序：{}",
            source.display()
        )
    })?;
    let dir = std::env::temp_dir().join("yi-code-workers");
    fs::create_dir_all(&dir)?;
    // 新副本取得防删除句柄前，其他进程不能开始清理。
    let cleanup = lock_file(&dir, "cleanup.lock")?;
    cleanup.lock()?;
    for entry in fs::read_dir(dir.canonicalize()?)?.flatten() {
        let name = entry.file_name();
        if name
            .to_str()
            .and_then(|s| s.strip_suffix(".exe"))
            .is_some_and(|id| id.parse::<Uuid>().is_ok())
        {
            // 启动者退出后，DeleteFileW 仍会拒绝删除正在运行的映像。
            let path: Vec<u16> = entry.path().as_os_str().encode_wide().chain([0]).collect();
            unsafe { DeleteFileW(path.as_ptr()) };
        }
    }
    let path = dir.join(format!("{}.exe", Uuid::new_v4()));
    let mut file = File::options()
        .create_new(true)
        .write(true)
        .share_mode(FILE_SHARE_READ)
        .open(&path)?;
    std::io::copy(&mut executable, &mut file)?;
    drop(file);
    let guard = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&path)?;
    copies.insert(source, (path.clone(), guard));
    Ok(path)
}
