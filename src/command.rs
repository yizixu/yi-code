use anyhow::{Context, Result, bail, ensure};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP_STATE_LISTEN, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID,
    MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_PROCESS_ID_LIST,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
    JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};

pub fn executable(name: &str) -> Result<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .map(|p| p.join(name))
        .find(|p| p.is_file())
        .with_context(|| format!("PATH 中找不到 {name}"))
}

pub fn command(exe: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.creation_flags(0x08000000);
    cmd
}

pub fn run(cmd: &mut Command, input: Option<&[u8]>, accepted: &[i32]) -> Result<Vec<u8>> {
    let exe = cmd.get_program().to_owned();
    cmd.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .with_context(|| format!("无法启动 {}", exe.to_string_lossy()))?;
    if let Some(data) = input {
        let written = child
            .stdin
            .take()
            .context("子进程没有标准输入")?
            .write_all(data);
        if let Err(e) = written {
            let _ = child.wait_with_output();
            return Err(e.into());
        }
    }
    let output = child.wait_with_output()?;
    if !output.status.code().is_some_and(|n| accepted.contains(&n)) {
        let mut cause = String::from_utf8_lossy(&output.stderr);
        if cause.trim().is_empty() {
            cause = String::from_utf8_lossy(&output.stdout);
        }
        bail!(
            "{} ({}) {}",
            Path::new(&exe)
                .file_name()
                .unwrap_or(OsStr::new("命令"))
                .to_string_lossy(),
            output.status,
            cause.trim()
        );
    }
    Ok(output.stdout)
}

pub fn text(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes)
        .trim_end_matches(['\r', '\n'])
        .to_string()
}

pub fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let mut data = Vec::new();
    std::fs::File::open(path)?.read_to_end(&mut data)?;
    serde_json::from_slice(&data).with_context(|| format!("无法读取 {}", path.display()))
}

pub fn codex_command() -> Result<Command> {
    // The npm distribution exposes a .cmd wrapper. Run its official JS entry
    // with Node directly, avoiding cmd.exe interpolation and shell quoting.
    if let Ok(exe) = executable("codex.exe") {
        return Ok(command(&exe));
    }
    let prefix = codex_npm_prefix().context("未发现 Codex CLI")?;
    let mut cmd = command(&executable("node.exe")?);
    cmd.arg(codex_npm_entry(&prefix));
    Ok(cmd)
}

pub fn npm_command() -> Result<Command> {
    let shim = executable("npm.cmd").context("请先安装 Node.js 和 npm")?;
    let entry = shim.with_file_name("node_modules/npm/bin/npm-cli.js");
    ensure!(entry.is_file(), "找不到 npm 的命令入口");
    let mut cmd = command(&executable("node.exe")?);
    cmd.arg(entry);
    Ok(cmd)
}

pub fn npm_global_prefix() -> Result<PathBuf> {
    let bytes = run(npm_command()?.args(["prefix", "--global"]), None, &[0])?;
    let prefix = PathBuf::from(text(bytes));
    ensure!(prefix.is_absolute(), "npm 返回的全局安装目录无效");
    Ok(prefix)
}

pub fn codex_npm_package_dir(prefix: &Path) -> PathBuf {
    prefix.join("node_modules/@openai/codex")
}

pub fn codex_npm_entry(prefix: &Path) -> PathBuf {
    codex_npm_package_dir(prefix).join("bin/codex.js")
}

pub fn codex_npm_prefix() -> Result<PathBuf> {
    if let Ok(shim) = executable("codex.cmd")
        && let Some(prefix) = shim.parent()
        && codex_npm_entry(prefix).is_file()
    {
        return Ok(prefix.to_path_buf());
    }
    let prefix = npm_global_prefix()?;
    ensure!(
        codex_npm_entry(&prefix).is_file(),
        "找不到 Codex 的 npm 入口"
    );
    Ok(prefix)
}

pub fn opencode_npm_package_dir(prefix: &Path) -> PathBuf {
    prefix.join("node_modules/opencode-ai")
}

pub fn opencode_npm_entries(prefix: &Path) -> [PathBuf; 3] {
    [
        prefix.join("node_modules/opencode-ai/bin/opencode.exe"),
        prefix.join("node_modules/opencode-windows-x64/bin/opencode.exe"),
        prefix.join("node_modules/opencode-ai/bin/opencode"),
    ]
}

pub fn opencode_npm_prefix() -> Result<PathBuf> {
    if let Ok(shim) = executable("opencode.cmd")
        && let Some(prefix) = shim.parent()
        && opencode_npm_entries(prefix).iter().any(|p| p.is_file())
    {
        return Ok(prefix.to_path_buf());
    }
    let prefix = npm_global_prefix()?;
    ensure!(
        opencode_npm_entries(&prefix).iter().any(|p| p.is_file()),
        "找不到 OpenCode 的 npm 入口"
    );
    Ok(prefix)
}

pub fn opencode_command() -> Result<Command> {
    if let Ok(exe) = executable("opencode.exe") {
        return Ok(command(&exe));
    }
    if let Ok(prefix) = opencode_npm_prefix() {
        for entry in opencode_npm_entries(&prefix) {
            if entry.is_file() {
                if entry
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
                {
                    return Ok(command(&entry));
                }
                let mut cmd = command(&executable("node.exe")?);
                cmd.arg(entry);
                return Ok(cmd);
            }
        }
    }
    if let Ok(shim) = executable("opencode.cmd") {
        let mut cmd = command(&executable("cmd.exe")?);
        cmd.args(["/d", "/s", "/c"]).arg(shim);
        return Ok(cmd);
    }
    bail!("未发现 OpenCode CLI")
}

pub fn codebuddy_npm_package_dir(prefix: &Path) -> PathBuf {
    prefix.join("node_modules/@tencent-ai/codebuddy-code")
}

pub fn codebuddy_npm_entry(prefix: &Path) -> PathBuf {
    codebuddy_npm_package_dir(prefix).join("bin/codebuddy")
}

pub fn codebuddy_npm_package_healthy(prefix: &Path) -> bool {
    codebuddy_npm_entry(prefix).is_file()
        && codebuddy_npm_package_dir(prefix)
            .join("package.json")
            .is_file()
}

pub fn codebuddy_npm_prefix() -> Result<PathBuf> {
    for shim_name in ["codebuddy.cmd", "cbc.cmd", "codebuddy-code.cmd"] {
        if let Ok(shim) = executable(shim_name)
            && let Some(prefix) = shim.parent()
            && codebuddy_npm_package_healthy(prefix)
        {
            return Ok(prefix.to_path_buf());
        }
    }
    let prefix = npm_global_prefix()?;
    ensure!(
        codebuddy_npm_package_healthy(&prefix),
        "找不到完整的 CodeBuddy npm 安装"
    );
    Ok(prefix)
}

pub fn codebuddy_command() -> Result<Command> {
    if let Ok(exe) = executable("codebuddy.exe") {
        return Ok(command(&exe));
    }
    if let Ok(prefix) = codebuddy_npm_prefix() {
        let mut cmd = command(&executable("node.exe")?);
        cmd.arg(codebuddy_npm_entry(&prefix));
        return Ok(cmd);
    }
    for shim_name in ["codebuddy.cmd", "cbc.cmd"] {
        if let Ok(shim) = executable(shim_name) {
            let mut cmd = command(&executable("cmd.exe")?);
            cmd.args(["/d", "/s", "/c"]).arg(shim);
            return Ok(cmd);
        }
    }
    bail!("未发现 CodeBuddy CLI")
}

pub const PI_NPM_PACKAGE: &str = "@earendil-works/pi-coding-agent";
pub const PI_LEGACY_NPM_PACKAGE: &str = "@mariozechner/pi-coding-agent";

pub fn pi_npm_package_dir(prefix: &Path) -> PathBuf {
    let primary = prefix.join("node_modules/@earendil-works/pi-coding-agent");
    if primary.join("package.json").is_file() {
        return primary;
    }
    let legacy = prefix.join("node_modules/@mariozechner/pi-coding-agent");
    if legacy.join("package.json").is_file() {
        return legacy;
    }
    primary
}

pub fn pi_npm_entry(prefix: &Path) -> PathBuf {
    let primary = prefix.join("node_modules/@earendil-works/pi-coding-agent");
    for candidate in [
        primary.join("dist/bundle/cli.js"),
        primary.join("dist/cli.js"),
    ] {
        if candidate.is_file() {
            return candidate;
        }
    }
    let legacy = prefix.join("node_modules/@mariozechner/pi-coding-agent/dist/cli.js");
    if legacy.is_file() {
        return legacy;
    }
    primary.join("dist/bundle/cli.js")
}

pub fn pi_npm_package_healthy(prefix: &Path) -> bool {
    let primary = prefix.join("node_modules/@earendil-works/pi-coding-agent");
    if primary.join("package.json").is_file()
        && (primary.join("dist/bundle/cli.js").is_file() || primary.join("dist/cli.js").is_file())
    {
        return true;
    }
    let legacy = prefix.join("node_modules/@mariozechner/pi-coding-agent");
    legacy.join("package.json").is_file() && legacy.join("dist/cli.js").is_file()
}

pub fn pi_npm_prefix() -> Result<PathBuf> {
    if let Ok(shim) = executable("pi.cmd")
        && let Some(prefix) = shim.parent()
        && pi_npm_package_healthy(prefix)
    {
        return Ok(prefix.to_path_buf());
    }
    let prefix = npm_global_prefix()?;
    ensure!(pi_npm_package_healthy(&prefix), "找不到完整的 Pi npm 安装");
    Ok(prefix)
}

pub fn pi_command() -> Result<Command> {
    if let Ok(exe) = executable("pi.exe") {
        return Ok(command(&exe));
    }
    if let Ok(prefix) = pi_npm_prefix() {
        let mut cmd = command(&executable("node.exe")?);
        cmd.arg(pi_npm_entry(&prefix));
        return Ok(cmd);
    }
    if let Ok(shim) = executable("pi.cmd") {
        let mut cmd = command(&executable("cmd.exe")?);
        cmd.args(["/d", "/s", "/c"]).arg(shim);
        return Ok(cmd);
    }
    bail!("未发现 Pi CLI")
}

pub enum InteractiveConsoleOutcome {
    Exited(std::process::ExitStatus),
    Completed,
}

/// Runs a command inside a visible Windows console window with UTF-8 output,
/// a friendly guidance banner, and pause-on-error so users can read failures
/// when launched from the GUI subsystem.
///
/// While the console is open, `is_complete` is polled periodically; as soon as
/// it returns `true`, the console process tree is closed cleanly so the user
/// does not have to exit an interactive REPL manually.
pub fn run_interactive_console(
    cmd: Command,
    title: &str,
    banner: &str,
    mut is_complete: impl FnMut() -> bool,
) -> Result<InteractiveConsoleOutcome> {
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    let program = cmd.get_program().to_os_string();
    let args: Vec<_> = cmd.get_args().map(ToOwned::to_owned).collect();
    let envs: Vec<_> = cmd
        .get_envs()
        .map(|(k, v)| (k.to_os_string(), v.map(ToOwned::to_owned)))
        .collect();
    let current_dir = cmd.get_current_dir().map(Path::to_path_buf);

    let script_path =
        std::env::temp_dir().join(format!("yi-code-auth-{}.cmd", uuid::Uuid::new_v4()));
    let mut invoke = String::from("\"%YI_AUTH_EXE%\"");
    for i in 0..args.len() {
        invoke.push_str(&format!(" \"%YI_AUTH_ARG_{i}%\""));
    }
    let safe_title = title.replace(['\r', '\n', '&', '|', '<', '>', '^', '%'], " ");
    let safe_banner = banner.replace(['\r', '\n', '&', '|', '<', '>', '^', '%'], " ");
    let script = format!(
        "@echo off\r\nchcp 65001 >nul\r\ntitle {safe_title}\r\necho.\r\necho   {safe_banner}\r\necho.\r\n{invoke}\r\nset \"YI_EXIT=%ERRORLEVEL%\"\r\nif not \"%YI_EXIT%\"==\"0\" (\r\n  echo.\r\n  echo   命令已退出（错误码 %YI_EXIT%），按任意键关闭窗口…\r\n  pause >nul\r\n)\r\nexit /b %YI_EXIT%\r\n"
    );
    std::fs::write(&script_path, script.as_bytes()).context("无法创建终端启动脚本")?;

    let mut launcher = Command::new(executable("cmd.exe")?);
    launcher
        .creation_flags(CREATE_NEW_CONSOLE)
        .args(["/d", "/c"])
        .arg(&script_path)
        .env("YI_AUTH_EXE", &program);
    for (i, arg) in args.iter().enumerate() {
        launcher.env(format!("YI_AUTH_ARG_{i}"), arg);
    }
    for (key, value) in envs {
        match value {
            Some(v) => {
                launcher.env(key, v);
            }
            None => {
                launcher.env_remove(key);
            }
        }
    }
    if let Some(dir) = current_dir {
        launcher.current_dir(dir);
    }
    let job = process_job().ok();
    let mut child = match launcher.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = std::fs::remove_file(&script_path);
            return Err(error).context("无法打开终端窗口");
        }
    };
    if let Some(job) = &job {
        let _ = assign_job(job, child.as_raw_handle());
    }
    let outcome = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(InteractiveConsoleOutcome::Exited(status)),
            Ok(None) => {
                if is_complete() {
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    drop(job);
                    let _ = child.kill();
                    let _ = child.wait();
                    break Ok(InteractiveConsoleOutcome::Completed);
                }
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
            Err(error) => break Err(error).context("等待终端窗口退出失败"),
        }
    };
    let _ = std::fs::remove_file(&script_path);
    outcome
}

pub fn process_job() -> io::Result<OwnedHandle> {
    // The job is only held by yi-code. Closing its handle ends all assigned processes.
    let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if unsafe {
        SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

pub fn assign_job(job: &OwnedHandle, process: RawHandle) -> io::Result<()> {
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn job_active_processes(job: &OwnedHandle) -> io::Result<u32> {
    let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    if unsafe {
        QueryInformationJobObject(
            job.as_raw_handle(),
            JobObjectBasicAccountingInformation,
            (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
            size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(info.ActiveProcesses)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListeningSocket {
    pub pid: u32,
    pub addr: IpAddr,
    pub port: u16,
}

pub fn job_process_ids(job: &OwnedHandle) -> io::Result<Vec<u32>> {
    let list_offset = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList);
    let header_words = list_offset.div_ceil(size_of::<usize>());
    let mut capacity: usize = 32;
    for _ in 0..6 {
        let mut buf = vec![0usize; header_words + capacity];
        let bytes = u32::try_from(buf.len() * size_of::<usize>())
            .map_err(|_| io::Error::other("job pid buffer too large"))?;
        let ok = unsafe {
            QueryInformationJobObject(
                job.as_raw_handle(),
                JobObjectBasicProcessIdList,
                buf.as_mut_ptr().cast(),
                bytes,
                std::ptr::null_mut(),
            )
        };
        let header = unsafe { &*buf.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
        if ok != 0 {
            let count = (header.NumberOfProcessIdsInList as usize).min(capacity);
            let list_ptr = unsafe { buf.as_ptr().cast::<u8>().add(list_offset).cast::<usize>() };
            let slice = unsafe { std::slice::from_raw_parts(list_ptr, count) };
            return Ok(slice
                .iter()
                .filter_map(|&pid| u32::try_from(pid).ok())
                .collect());
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_MORE_DATA as i32) {
            capacity = (header.NumberOfAssignedProcesses as usize)
                .max(capacity.saturating_mul(2))
                .saturating_add(8);
            continue;
        }
        return Err(err);
    }
    Err(io::Error::other("job pid list grew repeatedly"))
}

pub fn listening_tcp_sockets_for_pids(pids: &HashSet<u32>) -> Vec<ListeningSocket> {
    if pids.is_empty() {
        return Vec::new();
    }
    let mut sockets = Vec::new();
    collect_listening_tcp_v4(pids, &mut sockets);
    collect_listening_tcp_v6(pids, &mut sockets);
    sockets
}

fn collect_listening_tcp_v4(pids: &HashSet<u32>, out: &mut Vec<ListeningSocket>) {
    let mut size: u32 = 0;
    let first = unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            u32::from(AF_INET),
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if first != ERROR_INSUFFICIENT_BUFFER || size == 0 {
        return;
    }
    for _ in 0..4 {
        let mut buf = vec![0u32; (size as usize).div_ceil(size_of::<u32>())];
        let mut buf_size = (buf.len() * size_of::<u32>()) as u32;
        let status = unsafe {
            GetExtendedTcpTable(
                buf.as_mut_ptr().cast(),
                &mut buf_size,
                0,
                u32::from(AF_INET),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if status == ERROR_INSUFFICIENT_BUFFER {
            size = buf_size.max(size.saturating_mul(2));
            continue;
        }
        if status != NO_ERROR {
            return;
        }
        let table_offset = std::mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table);
        let total_bytes = buf.len() * size_of::<u32>();
        if total_bytes < table_offset {
            return;
        }
        let table = unsafe { &*buf.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>() };
        let max_rows = (total_bytes - table_offset) / size_of::<MIB_TCPROW_OWNER_PID>();
        let count = (table.dwNumEntries as usize).min(max_rows);
        let rows_ptr = unsafe {
            buf.as_ptr()
                .cast::<u8>()
                .add(table_offset)
                .cast::<MIB_TCPROW_OWNER_PID>()
        };
        let rows = unsafe { std::slice::from_raw_parts(rows_ptr, count) };
        for row in rows {
            if row.dwState != MIB_TCP_STATE_LISTEN as u32 || !pids.contains(&row.dwOwningPid) {
                continue;
            }
            let port = u16::from_be((row.dwLocalPort & 0xFFFF) as u16);
            if port == 0 {
                continue;
            }
            let addr = IpAddr::V4(Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes()));
            out.push(ListeningSocket {
                pid: row.dwOwningPid,
                addr,
                port,
            });
        }
        return;
    }
}

fn collect_listening_tcp_v6(pids: &HashSet<u32>, out: &mut Vec<ListeningSocket>) {
    let mut size: u32 = 0;
    let first = unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            u32::from(AF_INET6),
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if first != ERROR_INSUFFICIENT_BUFFER || size == 0 {
        return;
    }
    for _ in 0..4 {
        let mut buf = vec![0u32; (size as usize).div_ceil(size_of::<u32>())];
        let mut buf_size = (buf.len() * size_of::<u32>()) as u32;
        let status = unsafe {
            GetExtendedTcpTable(
                buf.as_mut_ptr().cast(),
                &mut buf_size,
                0,
                u32::from(AF_INET6),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if status == ERROR_INSUFFICIENT_BUFFER {
            size = buf_size.max(size.saturating_mul(2));
            continue;
        }
        if status != NO_ERROR {
            return;
        }
        let table_offset = std::mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, table);
        let total_bytes = buf.len() * size_of::<u32>();
        if total_bytes < table_offset {
            return;
        }
        let table = unsafe { &*buf.as_ptr().cast::<MIB_TCP6TABLE_OWNER_PID>() };
        let max_rows = (total_bytes - table_offset) / size_of::<MIB_TCP6ROW_OWNER_PID>();
        let count = (table.dwNumEntries as usize).min(max_rows);
        let rows_ptr = unsafe {
            buf.as_ptr()
                .cast::<u8>()
                .add(table_offset)
                .cast::<MIB_TCP6ROW_OWNER_PID>()
        };
        let rows = unsafe { std::slice::from_raw_parts(rows_ptr, count) };
        for row in rows {
            if row.dwState != MIB_TCP_STATE_LISTEN as u32 || !pids.contains(&row.dwOwningPid) {
                continue;
            }
            let port = u16::from_be((row.dwLocalPort & 0xFFFF) as u16);
            if port == 0 {
                continue;
            }
            let addr = IpAddr::V6(Ipv6Addr::from(row.ucLocalAddr));
            out.push(ListeningSocket {
                pid: row.dwOwningPid,
                addr,
                port,
            });
        }
        return;
    }
}

pub fn process_name_for_pid(pid: u32) -> Option<String> {
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return None;
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle.as_raw_handle(), 0, buf.as_mut_ptr(), &mut len) };
    if ok == 0 || len == 0 {
        return None;
    }
    let path = PathBuf::from(OsString::from_wide(&buf[..len as usize]));
    path.file_stem()
        .and_then(OsStr::to_str)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn detects_listening_tcp_sockets_for_current_process() {
        let listener_v4 = TcpListener::bind("127.0.0.1:0").expect("bind ipv4 loopback");
        let port_v4 = listener_v4.local_addr().unwrap().port();
        let pids = HashSet::from([std::process::id()]);
        let sockets = listening_tcp_sockets_for_pids(&pids);
        assert!(
            sockets.iter().any(|sock| {
                sock.pid == std::process::id()
                    && sock.port == port_v4
                    && sock.addr == IpAddr::V4(Ipv4Addr::LOCALHOST)
            }),
            "expected IPv4 listener on port {port_v4}, got {sockets:?}"
        );
        assert!(process_name_for_pid(std::process::id()).is_some());
    }
}
