use crate::command;
use crate::i18n::t;
use anyhow::{Context, Result, ensure};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command};

#[path = "antigravity_download.rs"]
mod download;
pub use download::latest_version;

pub struct Installed {
    pub path: PathBuf,
    pub managed: bool,
}

fn target() -> Result<PathBuf> {
    Ok(std::env::home_dir()
        .context(t(
            "Failed to locate user home directory",
            "无法定位用户主目录",
        ))?
        .join(".local/bin/agy"))
}

pub fn installed() -> Result<Installed> {
    let path = command::executable("agy")?;
    let managed = path == target()? && !path.is_symlink();
    Ok(Installed { path, managed })
}

fn deploy(replace: bool) -> Result<()> {
    let target = target()?;
    let bin = target.parent().unwrap();
    fs::create_dir_all(bin)?;
    let stage = tempfile::tempdir_in(bin)?;
    let archive = stage.path().join("agy.tar.gz");
    download::fetch_verified(&archive, &download::fetch_manifest()?)?;
    command::run(
        Command::new("/usr/bin/tar")
            .arg("-xzf")
            .arg(&archive)
            .arg("-C")
            .arg(stage.path())
            .arg("antigravity"),
        None,
        &[0],
    )?;
    let binary = stage.path().join("antigravity");
    ensure!(
        binary.symlink_metadata()?.is_file(),
        "{}",
        t(
            "Antigravity CLI installer package is missing the executable",
            "Antigravity CLI 安装包缺少可执行文件",
        )
    );
    command::run(
        Command::new("/usr/bin/codesign")
            .args([
                "--verify",
                "--strict",
                r#"-R=anchor apple generic and certificate leaf[subject.OU] = "EQHXZ8M8AV""#,
            ])
            .arg(&binary),
        None,
        &[0],
    )
    .context(t(
        "Failed to verify Google signature for Antigravity CLI",
        "Antigravity CLI 的 Google 签名验证失败",
    ))?;
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755))?;
    command::run(Command::new(&binary).arg("--version"), None, &[0])?;
    if replace {
        fs::rename(binary, target)?;
    } else {
        fs::hard_link(binary, target)?;
    }
    Ok(())
}

pub fn install() -> Result<()> {
    ensure!(
        installed().is_err(),
        "{}",
        t(
            "Antigravity CLI is already installed",
            "已安装 Antigravity CLI"
        )
    );
    deploy(false)
}

pub fn update() -> Result<()> {
    crate::acp::mux::shutdown(&crate::cli::default_data_dir());
    ensure!(
        installed()?.managed,
        "{}",
        t(
            "Please update Antigravity CLI through its original installation channel",
            "请通过原安装渠道更新 Antigravity CLI",
        )
    );
    deploy(true)
}

pub fn uninstall() -> Result<()> {
    crate::acp::mux::shutdown(&crate::cli::default_data_dir());
    let cli = installed()?;
    ensure!(
        cli.managed,
        "{}",
        t(
            "Please uninstall Antigravity CLI through its original installation channel",
            "请通过原安装渠道卸载 Antigravity CLI",
        )
    );
    fs::remove_file(cli.path).context(t(
        "Failed to uninstall Antigravity CLI",
        "无法卸载 Antigravity CLI",
    ))
}
