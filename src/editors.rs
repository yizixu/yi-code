use crate::command::command;
#[cfg(windows)]
use crate::command::executable;
use anyhow::Result;
#[cfg(windows)]
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::{env, ffi::OsString, fs};
#[cfg(windows)]
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
};
#[cfg(windows)]
use yi_session::i18n::t;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditorKind {
    VsCode,
    Zed,
    Cursor,
    Windsurf,
    IntelliJ,
    PyCharm,
}

pub struct Editor {
    pub kind: EditorKind,
    pub name: &'static str,
    exe: &'static str,
    install_dir: &'static str,
    jetbrains: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedEditor {
    pub kind: EditorKind,
    pub name: &'static str,
    pub exe: PathBuf,
}

pub fn detect_all() -> Vec<DetectedEditor> {
    EDITORS
        .iter()
        .filter_map(|editor| {
            editor.locate().map(|exe| DetectedEditor {
                kind: editor.kind,
                name: editor.name,
                exe,
            })
        })
        .collect()
}

pub const EDITORS: [Editor; 6] = [
    Editor {
        kind: EditorKind::VsCode,
        name: "VS Code",
        exe: "Code.exe",
        install_dir: "Microsoft VS Code",
        jetbrains: false,
    },
    Editor {
        kind: EditorKind::Zed,
        name: "Zed",
        exe: "Zed.exe",
        install_dir: "Zed",
        jetbrains: false,
    },
    Editor {
        kind: EditorKind::Cursor,
        name: "Cursor",
        exe: "Cursor.exe",
        install_dir: "Cursor",
        jetbrains: false,
    },
    Editor {
        kind: EditorKind::Windsurf,
        name: "Windsurf",
        exe: "Windsurf.exe",
        install_dir: "Windsurf",
        jetbrains: false,
    },
    Editor {
        kind: EditorKind::IntelliJ,
        name: "IntelliJ IDEA",
        exe: "idea64.exe",
        install_dir: "IntelliJ IDEA",
        jetbrains: true,
    },
    Editor {
        kind: EditorKind::PyCharm,
        name: "PyCharm",
        exe: "pycharm64.exe",
        install_dir: "PyCharm",
        jetbrains: true,
    },
];

#[cfg(windows)]
impl Editor {
    pub fn locate(&self) -> Option<PathBuf> {
        let registry_path = format!(
            r"Software\Microsoft\Windows\CurrentVersion\App Paths\{}",
            self.exe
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
            .or_else(|| executable(self.exe).ok())
            .or_else(|| {
                // VS Code 和同类编辑器通常只把 bin 目录添加到 PATH。
                let launcher = Path::new(self.exe).with_extension("cmd");
                env::split_paths(&env::var_os("PATH").unwrap_or_default())
                    .filter(|bin| bin.is_absolute() && bin.join(&launcher).is_file())
                    .filter_map(|bin| bin.parent().map(|parent| parent.join(self.exe)))
                    .find(|path| path.is_file())
            })
            .or_else(|| self.default_install())
    }

    fn default_install(&self) -> Option<PathBuf> {
        let local = env::var_os("LOCALAPPDATA").map(|base| PathBuf::from(base).join("Programs"));
        let machine = ["ProgramFiles", "ProgramFiles(x86)"]
            .into_iter()
            .filter_map(env::var_os)
            .map(PathBuf::from);
        if self.jetbrains {
            return local
                .into_iter()
                .chain(machine.map(|base| base.join("JetBrains")))
                .filter_map(|base| fs::read_dir(base).ok())
                .flatten()
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(self.install_dir)
                })
                .map(|entry| entry.path().join("bin").join(self.exe))
                .filter(|path| path.is_absolute() && path.is_file())
                .max();
        }
        local
            .into_iter()
            .chain(machine)
            .map(|base| base.join(self.install_dir).join(self.exe))
            .find(|path| path.is_absolute() && path.is_file())
    }
}

#[cfg(windows)]
pub fn open(exe: &Path, directory: &Path) -> Result<()> {
    ensure!(
        directory.is_dir(),
        t("Working directory no longer exists", "工作目录已不存在")
    );
    command(exe)
        .arg(dunce::simplified(directory))
        .spawn()
        .context(t("Failed to launch editor", "无法启动编辑器"))?;
    Ok(())
}

#[cfg(windows)]
pub fn open_file(path: &Path, preferred: Option<EditorKind>) -> Result<()> {
    ensure!(path.is_file(), t("File does not exist", "文件不存在"));
    let target = dunce::simplified(path);
    if let Some(kind) = preferred
        && let Some(editor) = EDITORS.iter().find(|e| e.kind == kind)
        && let Some(exe) = editor.locate()
    {
        command(&exe)
            .arg(target)
            .spawn()
            .context(t("Failed to open file in editor", "无法使用编辑器打开文件"))?;
        return Ok(());
    }
    command(Path::new("cmd.exe"))
        .args(["/C", "start", ""])
        .arg(target)
        .spawn()
        .context(t("Failed to open file", "无法打开文件"))?;
    Ok(())
}

#[cfg(unix)]
impl Editor {
    pub fn locate(&self) -> Option<PathBuf> {
        let name = if self.kind == EditorKind::VsCode {
            "Visual Studio Code"
        } else {
            self.name
        };
        let file = format!("{name}.app");
        [
            PathBuf::from("/Applications"),
            std::env::home_dir()?.join("Applications"),
        ]
        .into_iter()
        .map(|dir| dir.join(&file))
        .find(|p| p.is_dir())
    }
}

#[cfg(unix)]
pub fn open(exe: &Path, directory: &Path) -> Result<()> {
    crate::command::run(
        command(Path::new("/usr/bin/open"))
            .arg("-a")
            .arg(exe)
            .arg(directory),
        None,
        &[0],
    )?;
    Ok(())
}

#[cfg(unix)]
pub fn open_file(path: &Path, preferred: Option<EditorKind>) -> Result<()> {
    if let Some(editor) = EDITORS
        .iter()
        .find(|e| Some(e.kind) == preferred)
        .and_then(Editor::locate)
    {
        return open(&editor, path);
    }
    crate::file_preview::open_default(path)
}
