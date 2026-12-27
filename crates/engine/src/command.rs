use crate::i18n::t;
use anyhow::{Context, Result, bail, ensure};
#[cfg(windows)]
use std::io::Read;
use std::{
    ffi::OsStr,
    io::Write,
    net::IpAddr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
pub use yi_session::storage::read_json;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::command as worker_command;
#[cfg(windows)]
pub use windows::*;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

pub fn redact_sensitive_text(raw: &str) -> String {
    let mut out = raw.to_owned();
    let patterns = [
        (r"(?i)(authorization\s*[:=]\s*bearer\s+)\S+", "$1[REDACTED]"),
        (r"(?i)(bearer\s+)[A-Za-z0-9._~+/=-]{8,}", "$1[REDACTED]"),
        (
            r"(?i)((?:api[_-]?key|access[_-]?token|refresh[_-]?token|auth[_-]?token|secret|password)\s*[:=]\s*)['\x22]?[^\s,'\x22;}{]+['\x22]?",
            "$1[REDACTED]",
        ),
        (
            r"\b(?:sk-[A-Za-z0-9_-]{12,}|gh[pousr]_[A-Za-z0-9]{12,}|AIza[0-9A-Za-z_-]{20,})\b",
            "[REDACTED]",
        ),
    ];
    for (pat, rep) in patterns {
        if let Ok(re) = regex::Regex::new(pat) {
            out = re.replace_all(&out, rep).into_owned();
        }
    }
    out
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
        .with_context(|| crate::tf!("Failed to launch {}", "无法启动 {}", exe.to_string_lossy()))?;
    if let Some(data) = input {
        let written = child
            .stdin
            .take()
            .context(t(
                "Child process has no standard input",
                "子进程没有标准输入",
            ))?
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
                .unwrap_or(OsStr::new(t("command", "命令")))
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

pub enum InteractiveConsoleOutcome {
    Exited(std::process::ExitStatus),
    Completed,
}

pub const OPENCODE_NPM_PACKAGE: &str = "@opencode/cli";
pub const OPENCODE_LEGACY_NPM_PACKAGE: &str = "opencode-ai";
pub const PI_NPM_PACKAGE: &str = "@earendil-works/pi-coding-agent";
pub const PI_LEGACY_NPM_PACKAGE: &str = "@mariozechner/pi-coding-agent";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListeningSocket {
    pub pid: u32,
    pub addr: IpAddr,
    pub port: u16,
}

#[cfg(windows)]
pub type Job = std::os::windows::io::OwnedHandle;

pub fn npm_global_prefix() -> Result<PathBuf> {
    let bytes = run(npm_command()?.args(["prefix", "--global"]), None, &[0])?;
    let prefix = PathBuf::from(text(bytes));
    ensure!(
        prefix.is_absolute(),
        "{}",
        t(
            "npm returned an invalid global installation directory",
            "npm 返回的全局安装目录无效"
        )
    );
    Ok(prefix)
}
