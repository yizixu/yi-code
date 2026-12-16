use crate::command::executable;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalShell {
    #[default]
    Auto,
    Pwsh,
    Powershell,
    GitBash,
    Cmd,
    Wsl,
}

impl TerminalShell {
    pub const DETECTABLE: [Self; 5] = [
        Self::Pwsh,
        Self::Powershell,
        Self::GitBash,
        Self::Cmd,
        Self::Wsl,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动（优先 PowerShell 7）",
            Self::Pwsh => "PowerShell 7",
            Self::Powershell => "Windows PowerShell",
            Self::GitBash => "Git Bash",
            Self::Cmd => "命令提示符 (CMD)",
            Self::Wsl => "WSL",
        }
    }

    pub fn tab_title(self) -> &'static str {
        match self {
            Self::Auto | Self::Powershell => "PowerShell",
            Self::Pwsh => "PowerShell 7",
            Self::GitBash => "Git Bash",
            Self::Cmd => "CMD",
            Self::Wsl => "WSL",
        }
    }

    pub fn args(self) -> &'static [&'static str] {
        match self {
            Self::Auto | Self::Pwsh | Self::Powershell => &["-NoLogo", "-NoProfile"],
            Self::GitBash => &["--login", "-i"],
            Self::Cmd | Self::Wsl => &[],
        }
    }

    pub fn env(self) -> &'static [(&'static str, &'static str)] {
        match self {
            // 保持 Git Bash 停留在工作区目录，而不是在 --login 时切换回 $HOME。
            Self::GitBash => &[("CHERE_INVOKING", "1")],
            Self::Auto | Self::Pwsh | Self::Powershell | Self::Cmd | Self::Wsl => &[],
        }
    }

    pub fn locate(self) -> Option<PathBuf> {
        match self {
            Self::Auto => None,
            Self::Pwsh => locate_pwsh(),
            Self::Powershell => locate_powershell(),
            Self::GitBash => locate_git_bash(),
            Self::Cmd => locate_cmd(),
            Self::Wsl => locate_wsl(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedShell {
    pub kind: TerminalShell,
    pub name: &'static str,
    pub tab_title: &'static str,
    pub path: PathBuf,
    pub args: &'static [&'static str],
    pub env: &'static [(&'static str, &'static str)],
}

impl DetectedShell {
    pub fn from_kind(kind: TerminalShell, path: PathBuf) -> Self {
        Self {
            kind,
            name: kind.label(),
            tab_title: kind.tab_title(),
            path,
            args: kind.args(),
            env: kind.env(),
        }
    }
}

pub fn scan() -> Vec<DetectedShell> {
    TerminalShell::DETECTABLE
        .into_iter()
        .filter_map(|kind| kind.locate().map(|path| DetectedShell::from_kind(kind, path)))
        .collect()
}

pub fn resolve_from(
    preferred: TerminalShell,
    available: &[DetectedShell],
) -> Result<DetectedShell> {
    if preferred != TerminalShell::Auto
        && let Some(found) = available.iter().find(|shell| shell.kind == preferred)
    {
        return Ok(found.clone());
    }
    if let Some(first) = available.first() {
        return Ok(first.clone());
    }
    bail!("未在本机找到可用的终端程序")
}

pub fn resolve(preferred: TerminalShell) -> Result<DetectedShell> {
    if preferred != TerminalShell::Auto
        && let Some(path) = preferred.locate()
    {
        return Ok(DetectedShell::from_kind(preferred, path));
    }
    for kind in TerminalShell::DETECTABLE {
        if let Some(path) = kind.locate() {
            return Ok(DetectedShell::from_kind(kind, path));
        }
    }
    bail!("未在本机找到可用的终端程序")
}

fn app_path(exe: &str) -> Option<PathBuf> {
    let registry_path = format!(
        r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe}"
    );
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .filter_map(|hive| {
            RegKey::predef(hive)
                .open_subkey(&registry_path)
                .ok()?
                .get_value::<OsString, _>("")
                .ok()
                .map(PathBuf::from)
        })
        .find(|path| path.is_absolute() && path.is_file())
}

fn locate_pwsh() -> Option<PathBuf> {
    executable("pwsh.exe")
        .ok()
        .or_else(|| app_path("pwsh.exe"))
        .or_else(|| {
            let mut candidates = Vec::new();
            for var in ["ProgramFiles", "ProgramFiles(x86)"] {
                if let Some(base) = env::var_os(var).map(PathBuf::from) {
                    candidates.push(base.join("PowerShell").join("7").join("pwsh.exe"));
                    candidates.push(base.join("PowerShell").join("7-preview").join("pwsh.exe"));
                }
            }
            if let Some(local) = env::var_os("LOCALAPPDATA").map(PathBuf::from) {
                candidates.push(
                    local
                        .join("Microsoft")
                        .join("WindowsApps")
                        .join("pwsh.exe"),
                );
            }
            if let Some(profile) = env::var_os("USERPROFILE").map(PathBuf::from) {
                candidates.push(profile.join(".dotnet").join("tools").join("pwsh.exe"));
            }
            candidates
                .into_iter()
                .find(|path| path.is_absolute() && path.is_file())
        })
}

fn locate_powershell() -> Option<PathBuf> {
    executable("powershell.exe").ok().or_else(|| {
        let system = env::var_os("SystemRoot").map(PathBuf::from)?;
        let path = system
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        (path.is_absolute() && path.is_file()).then_some(path)
    })
}

fn git_bash_from_root(root: &Path) -> Option<PathBuf> {
    let bash = root.join("bin").join("bash.exe");
    (bash.is_absolute() && bash.is_file()).then_some(bash)
}

fn locate_git_bash() -> Option<PathBuf> {
    [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER]
        .into_iter()
        .filter_map(|hive| {
            RegKey::predef(hive)
                .open_subkey(r"Software\GitForWindows")
                .ok()?
                .get_value::<OsString, _>("InstallPath")
                .ok()
                .map(PathBuf::from)
        })
        .find_map(|root| git_bash_from_root(&root))
        .or_else(|| {
            let git = executable("git.exe").ok()?;
            // git.exe 通常位于 <GitRoot>\cmd\git.exe、<GitRoot>\bin\git.exe 或 <GitRoot>\mingw64\bin\git.exe
            git.ancestors()
                .skip(1)
                .take(3)
                .find_map(git_bash_from_root)
        })
        .or_else(|| {
            let mut roots = Vec::new();
            for var in ["ProgramFiles", "ProgramFiles(x86)"] {
                if let Some(base) = env::var_os(var).map(PathBuf::from) {
                    roots.push(base.join("Git"));
                }
            }
            if let Some(local) = env::var_os("LOCALAPPDATA").map(PathBuf::from) {
                roots.push(local.join("Programs").join("Git"));
            }
            roots
                .into_iter()
                .find_map(|root| git_bash_from_root(&root))
        })
}

fn locate_cmd() -> Option<PathBuf> {
    env::var_os("ComSpec")
        .map(PathBuf::from)
        .filter(|path| {
            path.is_absolute()
                && path.is_file()
                && path
                    .file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case("cmd.exe"))
        })
        .or_else(|| executable("cmd.exe").ok())
        .or_else(|| {
            let system = env::var_os("SystemRoot").map(PathBuf::from)?;
            let path = system.join("System32").join("cmd.exe");
            (path.is_absolute() && path.is_file()).then_some(path)
        })
}

fn has_wsl_distribution() -> bool {
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Lxss")
        .ok()
        .is_some_and(|key| key.enum_keys().any(|entry| entry.is_ok()))
}

fn locate_wsl() -> Option<PathBuf> {
    if !has_wsl_distribution() {
        return None;
    }
    executable("wsl.exe").ok().or_else(|| {
        let system = env::var_os("SystemRoot").map(PathBuf::from)?;
        let path = system.join("System32").join("wsl.exe");
        (path.is_absolute() && path.is_file()).then_some(path)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn sample(kind: TerminalShell, path: &str) -> DetectedShell {
        DetectedShell::from_kind(kind, PathBuf::from(path))
    }

    #[test]
    fn resolve_from_prefers_first_for_auto_and_falls_back_when_missing() -> Result<()> {
        let available = vec![
            sample(TerminalShell::Pwsh, r"C:\Program Files\PowerShell\7\pwsh.exe"),
            sample(
                TerminalShell::Powershell,
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
            ),
            sample(TerminalShell::Cmd, r"C:\Windows\System32\cmd.exe"),
        ];

        assert_eq!(
            resolve_from(TerminalShell::Auto, &available)?.kind,
            TerminalShell::Pwsh
        );
        assert_eq!(
            resolve_from(TerminalShell::Cmd, &available)?.kind,
            TerminalShell::Cmd
        );
        // 所选终端未安装时自动回退至最佳可用项
        assert_eq!(
            resolve_from(TerminalShell::GitBash, &available)?.kind,
            TerminalShell::Pwsh
        );
        assert!(resolve_from(TerminalShell::Auto, &[]).is_err());
        Ok(())
    }

    #[test]
    fn git_bash_sets_chere_invoking_to_preserve_cwd() {
        let bash = sample(TerminalShell::GitBash, r"C:\Program Files\Git\bin\bash.exe");
        assert_eq!(bash.args, &["--login", "-i"]);
        assert!(bash.env.contains(&("CHERE_INVOKING", "1")));
    }

    #[test]
    fn terminal_shell_serde_roundtrip_and_default() -> Result<()> {
        assert_eq!(TerminalShell::default(), TerminalShell::Auto);
        let parsed: TerminalShell = serde_json::from_str("\"git_bash\"")?;
        assert_eq!(parsed, TerminalShell::GitBash);
        assert_eq!(serde_json::to_string(&TerminalShell::Pwsh)?, "\"pwsh\"");
        Ok(())
    }

    #[test]
    fn scan_finds_valid_unique_shells_on_windows() {
        let detected = scan();
        assert!(!detected.is_empty(), "本机至少应扫描出一个可用终端");
        let mut seen = HashSet::new();
        for shell in &detected {
            assert!(shell.path.is_absolute(), "路径应为绝对路径: {:?}", shell.path);
            assert!(shell.path.is_file(), "可执行文件应存在: {:?}", shell.path);
            assert!(seen.insert(shell.kind as u8), "不应出现重复的终端类型");
        }
    }
}
