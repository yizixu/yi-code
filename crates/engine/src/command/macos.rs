use super::*;
use std::{collections::HashSet, io, os::unix::fs::PermissionsExt, sync::OnceLock};

pub fn load_login_path() {
    if let Ok(out) = Command::new("/bin/zsh")
        .args(["-lic", "print -rn -- $PATH"])
        .output()
        && out.status.success()
        && let Ok(path) = String::from_utf8(out.stdout)
        && !path.is_empty()
        && !path.contains(['\n', '\0'])
    {
        // 仅在 main 启动任何线程前设置，后台工作进程继承这个环境。
        unsafe { std::env::set_var("PATH", path) };
    }

    // Volta 的 shim 目录不包含 npm --prefix 安装的命令，终端和会话进程也需要这些目录。
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<_> = std::env::split_paths(&path).collect();
    for dir in [
        std::env::home_dir().map(|home| home.join(".local/bin")),
        npm_global_prefix().ok().map(|prefix| prefix.join("bin")),
    ]
    .into_iter()
    .flatten()
    {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    if let Ok(path) = std::env::join_paths(dirs) {
        // 与上方登录环境一起在启动工作线程前设置。
        unsafe { std::env::set_var("PATH", path) };
    }
}

pub fn executable(name: &str) -> Result<PathBuf> {
    let name = name.trim_end_matches(".exe");
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(name))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .with_context(|| crate::tf!("Command not found: {name}", "未找到命令 {name}"))
}

pub fn command(exe: &Path) -> Command {
    Command::new(exe)
}

// macOS pipe() and setting FD_CLOEXEC are separate operations. A worker spawned
// concurrently with Git must never keep the write end of a Git pipe alive.
pub fn worker_command(exe: &Path) -> Command {
    use std::os::unix::process::CommandExt;
    let mut command = command(exe);
    let limit = unsafe { libc::getdtablesize() };
    // Only async-signal-safe operations are allowed after fork. Marking rather
    // than closing also preserves Rust's own exec error pipe until exec succeeds.
    unsafe {
        command.pre_exec(move || {
            for fd in 3..limit {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            Ok(())
        });
    }
    command
}

pub fn reap_worker(mut child: std::process::Child) {
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

pub fn external_executable(name: &str) -> Result<PathBuf> {
    let path = executable(name)?;
    let resolved = path.canonicalize()?;
    ensure!(
        !resolved
            .components()
            .any(|p| p.as_os_str() == "node_modules"),
        "{}",
        t("Managed by npm", "由 npm 管理")
    );
    Ok(path)
}

pub fn npm_command() -> Result<Command> {
    Ok(command(&executable("npm")?))
}

macro_rules! provider {
    ($launch:ident, $prefix:ident, $dir:ident, $exe:literal, $package:expr) => {
        pub fn $launch() -> Result<Command> {
            Ok(command(&executable($exe)?))
        }
        pub fn $dir(prefix: &Path) -> PathBuf {
            prefix.join("lib/node_modules").join($package)
        }
        pub fn $prefix() -> Result<PathBuf> {
            let prefix = npm_global_prefix()?;
            ensure!(
                $dir(&prefix).join("package.json").is_file(),
                "{}",
                crate::tf!(
                    "Global npm package {} not found",
                    "未找到 npm 全局包 {}",
                    $package
                )
            );
            Ok(prefix)
        }
    };
    ($launch:ident, $prefix:ident, $dir:ident, $exe:literal, $package:expr, $legacy:expr) => {
        pub fn $launch() -> Result<Command> {
            Ok(command(&executable($exe)?))
        }
        pub fn $dir(prefix: &Path) -> PathBuf {
            let primary = prefix.join("lib/node_modules").join($package);
            if primary.join("package.json").is_file() {
                return primary;
            }
            let legacy = prefix.join("lib/node_modules").join($legacy);
            if legacy.join("package.json").is_file() {
                return legacy;
            }
            primary
        }
        pub fn $prefix() -> Result<PathBuf> {
            let prefix = npm_global_prefix()?;
            ensure!(
                $dir(&prefix).join("package.json").is_file(),
                "{}",
                crate::tf!(
                    "Global npm package {} not found",
                    "未找到 npm 全局包 {}",
                    $package
                )
            );
            Ok(prefix)
        }
    };
}
provider!(
    codex_command,
    codex_npm_prefix,
    codex_npm_package_dir,
    "codex",
    "@openai/codex"
);
provider!(
    opencode_command,
    opencode_npm_prefix,
    opencode_npm_package_dir,
    "opencode",
    OPENCODE_NPM_PACKAGE,
    OPENCODE_LEGACY_NPM_PACKAGE
);
provider!(
    codebuddy_command,
    codebuddy_npm_prefix,
    codebuddy_npm_package_dir,
    "codebuddy",
    "@tencent-ai/codebuddy-code"
);
provider!(
    pi_command,
    pi_npm_prefix,
    pi_npm_package_dir,
    "pi",
    PI_NPM_PACKAGE,
    PI_LEGACY_NPM_PACKAGE
);

pub fn run_interactive_console(
    cmd: Command,
    _title: &str,
    banner: &str,
    mut is_complete: impl FnMut() -> bool,
) -> Result<InteractiveConsoleOutcome> {
    let script = tempfile::Builder::new()
        .prefix("yi-login-")
        .suffix(".command")
        .tempfile()?;
    let done = script.path().with_extension("status");
    let quote = |value: &OsStr| format!("'{}'", value.to_string_lossy().replace('\'', "'\\''"));
    let args = std::iter::once(cmd.get_program())
        .chain(cmd.get_args())
        .map(quote)
        .collect::<Vec<_>>()
        .join(" ");
    let mut writer = script.as_file();
    writeln!(
        writer,
        "#!/bin/zsh -l\nprint -r -- {}\n{}\nprint $? > {}",
        quote(OsStr::new(banner)),
        args,
        quote(done.as_os_str())
    )?;
    writer.set_permissions(std::fs::Permissions::from_mode(0o700))?;
    run(
        Command::new("/usr/bin/open")
            .arg("-a")
            .arg("Terminal")
            .arg(script.path()),
        None,
        &[0],
    )?;
    let start = std::time::Instant::now();
    loop {
        if let Ok(status) = std::fs::read_to_string(&done)
            && let Ok(code) = status.trim().parse::<i32>()
        {
            use std::os::unix::process::ExitStatusExt;
            let _ = std::fs::remove_file(&done);
            return Ok(InteractiveConsoleOutcome::Exited(
                std::process::ExitStatus::from_raw(code << 8),
            ));
        }
        if is_complete() {
            return Ok(InteractiveConsoleOutcome::Completed);
        }
        ensure!(
            start.elapsed().as_secs() < 600,
            "{}",
            t("Login timed out", "登录等待超时")
        );
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

pub struct Job(OnceLock<i32>);

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(&pid) = self.0.get() {
            unsafe {
                libc::killpg(pid, libc::SIGHUP);
            }
        }
    }
}

pub fn process_job() -> io::Result<Job> {
    Ok(Job(OnceLock::new()))
}

pub(crate) fn assign_child_job(job: &Job, child: &tokio::process::Child) -> io::Result<()> {
    let pid = child
        .id()
        .ok_or_else(|| io::Error::other(t("Process has already exited", "进程已退出")))?;
    assign_job(job, pid)
}

pub fn assign_job(job: &Job, pid: u32) -> io::Result<()> {
    let pid = pid as i32;
    if pid <= 1 || unsafe { libc::getpgid(pid) } != pid {
        return Err(io::Error::other(t(
            "Independent process group was not created",
            "未建立独立进程组",
        )));
    }
    job.0.set(pid).map_err(|_| {
        io::Error::other(t(
            "Session is already bound to a process group",
            "会话已绑定进程组",
        ))
    })
}

pub fn job_process_ids(job: &Job) -> io::Result<Vec<u32>> {
    let pid = job
        .0
        .get()
        .ok_or_else(|| io::Error::other(t("Process group has not started", "进程组未启动")))?;
    let out = Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid="])
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut ids = vec![*pid as u32];
    let mut i = 0;
    while i < ids.len() {
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            if let (Some(child), Some(parent)) = (fields.next(), fields.next())
                && parent.parse::<u32>() == Ok(ids[i])
                && let Ok(id) = child.parse()
            {
                ids.push(id);
            }
        }
        i += 1;
    }
    Ok(ids)
}

pub fn job_active_processes(job: &Job) -> io::Result<u32> {
    let pid = job
        .0
        .get()
        .ok_or_else(|| io::Error::other(t("Process group has not started", "进程组未启动")))?;
    let mut child = 0i32;
    let count = unsafe {
        libc::proc_listchildpids(
            *pid,
            std::ptr::from_mut(&mut child).cast(),
            size_of::<i32>() as i32,
        )
    };
    Ok(1 + u32::from(count > 0))
}

pub fn listening_tcp_sockets_for_pids(pids: &HashSet<u32>) -> Vec<ListeningSocket> {
    let mut sockets = Vec::new();
    if pids.is_empty() {
        return sockets;
    }
    let list = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    if let Ok(out) = Command::new("/usr/sbin/lsof")
        .args(["-nP", "-a", "-p", &list, "-iTCP", "-sTCP:LISTEN", "-Fpn"])
        .output()
    {
        let mut pid = None;
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some(number) = line.strip_prefix('p') {
                pid = number.parse().ok();
            }
            if let (Some(pid), Some(address)) = (pid, line.strip_prefix('n'))
                && let Ok(socket) = address
                    .replace("*:", "0.0.0.0:")
                    .parse::<std::net::SocketAddr>()
            {
                sockets.push(ListeningSocket {
                    pid,
                    addr: socket.ip(),
                    port: socket.port(),
                });
            }
        }
    }
    sockets
}

pub fn process_name_for_pid(pid: u32) -> Option<String> {
    let out = Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .output()
        .ok()?;
    Some(
        Path::new(&text(out.stdout))
            .file_name()?
            .to_string_lossy()
            .into_owned(),
    )
}
