use crate::{agent::Agent, antigravity, command};
use anyhow::{Context, Result, ensure};
use std::process::{Command, Stdio};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Installation {
    Missing,
    Managed,
    External,
}

#[derive(Clone, Copy)]
pub struct Status {
    pub installation: Installation,
    pub signed_in: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Install,
    Uninstall,
    Login,
    Logout,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::Install => "安装",
            Self::Uninstall => "卸载",
            Self::Login => "登录",
            Self::Logout => "注销",
        }
    }
}

pub fn status(agent: Agent) -> Status {
    let check = |cmd: &mut Command| {
        let status = account_command(cmd).status().ok()?;
        match status.code()? {
            0 => Some(true),
            1 => Some(false),
            _ => None,
        }
    };
    match agent {
        Agent::CodexChat => match command::codex_command() {
            Ok(mut cmd) => Status {
                installation: if command::executable("codex.exe").is_ok() {
                    Installation::External
                } else {
                    Installation::Managed
                },
                signed_in: check(cmd.args(["login", "status"])),
            },
            Err(_) => missing(),
        },
        Agent::AntigravityChat => match antigravity::installed() {
            Ok(installed) => Status {
                installation: Installation::Managed,
                signed_in: check(command::command(&installed.path).args(["login", "--status"])),
            },
            Err(_) => missing(),
        },
    }
}

fn missing() -> Status {
    Status {
        installation: Installation::Missing,
        signed_in: None,
    }
}

pub fn perform(agent: Agent, action: Action) -> Result<()> {
    match (agent, action) {
        (Agent::CodexChat, Action::Install) => npm_codex("install", &command::npm_global_prefix()?),
        (Agent::CodexChat, Action::Uninstall) => {
            npm_codex("uninstall", &command::codex_npm_prefix()?)
        }
        (Agent::AntigravityChat, Action::Install) => antigravity::install(),
        (Agent::AntigravityChat, Action::Uninstall) => antigravity::uninstall(),
        (Agent::CodexChat, Action::Login | Action::Logout) => {
            authenticate(&mut command::codex_command()?, action)
        }
        (Agent::AntigravityChat, Action::Login | Action::Logout) => {
            let installed = antigravity::installed()?;
            authenticate(&mut command::command(&installed.path), action)
        }
    }
}

fn npm_codex(verb: &str, prefix: &std::path::Path) -> Result<()> {
    command::run(
        command::npm_command()?
            .args([verb, "--global", "--prefix"])
            .arg(prefix)
            .arg("@openai/codex"),
        None,
        &[0],
    )?;
    Ok(())
}

fn account_command(command: &mut Command) -> &mut Command {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
}

fn authenticate(command: &mut Command, action: Action) -> Result<()> {
    let verb = if action == Action::Login {
        "login"
    } else {
        "logout"
    };
    let status = account_command(command.arg(verb))
        .status()
        .context("无法启动供应商的账号命令")?;
    ensure!(
        status.success(),
        "供应商未完成{}（{}）",
        action.label(),
        status.code().unwrap_or(-1)
    );
    Ok(())
}
