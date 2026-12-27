use anyhow::{Result, bail};
use std::path::PathBuf;
use yi_session::i18n::t;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::TerminalShell;
#[cfg(unix)]
mod macos;
#[cfg(unix)]
pub use macos::TerminalShell;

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
        .filter_map(|kind| {
            kind.locate()
                .map(|path| DetectedShell::from_kind(kind, path))
        })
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
    bail!(t(
        "No supported terminal shell found on this machine",
        "未在本机找到可用的终端程序"
    ))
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
    bail!(t(
        "No supported terminal shell found on this machine",
        "未在本机找到可用的终端程序"
    ))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn sample(kind: TerminalShell, path: &str) -> DetectedShell {
        DetectedShell::from_kind(kind, PathBuf::from(path))
    }

    #[test]
    fn resolve_from_prefers_first_for_auto_and_falls_back_when_missing() -> Result<()> {
        let available = vec![
            sample(
                TerminalShell::Pwsh,
                r"C:\Program Files\PowerShell\7\pwsh.exe",
            ),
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
            assert!(
                shell.path.is_absolute(),
                "路径应为绝对路径: {:?}",
                shell.path
            );
            assert!(shell.path.is_file(), "可执行文件应存在: {:?}", shell.path);
            assert!(seen.insert(shell.kind as u8), "不应出现重复的终端类型");
        }
    }
}
