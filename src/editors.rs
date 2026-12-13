use crate::command::{command, executable};
use anyhow::{Context, Result, ensure};
use std::{
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
};

pub struct Editor {
    pub name: &'static str,
    exe: &'static str,
    install_dir: &'static str,
    jetbrains: bool,
}

pub const EDITORS: [Editor; 6] = [
    Editor {
        name: "VS Code",
        exe: "Code.exe",
        install_dir: "Microsoft VS Code",
        jetbrains: false,
    },
    Editor {
        name: "Zed",
        exe: "Zed.exe",
        install_dir: "Zed",
        jetbrains: false,
    },
    Editor {
        name: "Cursor",
        exe: "Cursor.exe",
        install_dir: "Cursor",
        jetbrains: false,
    },
    Editor {
        name: "Windsurf",
        exe: "Windsurf.exe",
        install_dir: "Windsurf",
        jetbrains: false,
    },
    Editor {
        name: "IntelliJ IDEA",
        exe: "idea64.exe",
        install_dir: "IntelliJ IDEA",
        jetbrains: true,
    },
    Editor {
        name: "PyCharm",
        exe: "pycharm64.exe",
        install_dir: "PyCharm",
        jetbrains: true,
    },
];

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
                let shim = executable(launcher.to_str()?).ok()?;
                let path = shim.parent()?.parent()?.join(self.exe);
                path.is_file().then_some(path)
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

pub fn open(exe: &Path, directory: &Path) -> Result<()> {
    ensure!(directory.is_dir(), "工作目录已不存在");
    command(exe)
        .arg(dunce::simplified(directory))
        .spawn()
        .context("无法启动编辑器")?;
    Ok(())
}
