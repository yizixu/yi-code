use anyhow::{Context, Result, bail, ensure};
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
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

pub fn codex_npm_entry(prefix: &Path) -> PathBuf {
    prefix.join("node_modules/@openai/codex/bin/codex.js")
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
