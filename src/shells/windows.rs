use crate::command::executable;
use serde::{Deserialize, Serialize};
use yi_session::i18n::t;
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
            Self::Auto => t("Auto (prefer PowerShell 7)", "自动（优先 PowerShell 7）"),
            Self::Pwsh => "PowerShell 7",
            Self::Powershell => "Windows PowerShell",
            Self::GitBash => "Git Bash",
            Self::Cmd => t("Command Prompt (CMD)", "命令提示符 (CMD)"),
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

fn app_path(exe: &str) -> Option<PathBuf> {
    let registry_path = format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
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
                candidates.push(local.join("Microsoft").join("WindowsApps").join("pwsh.exe"));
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
            git.ancestors().skip(1).take(3).find_map(git_bash_from_root)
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
            roots.into_iter().find_map(|root| git_bash_from_root(&root))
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
