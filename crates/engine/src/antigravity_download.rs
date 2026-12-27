use crate::i18n::t;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha512};
use std::{fs::File, path::Path};

#[derive(Deserialize)]
pub(super) struct Manifest {
    version: String,
    url: String,
    pub(super) sha512: String,
}

fn manifest_url() -> Result<String> {
    let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "windows_amd64",
        ("windows", "aarch64") => "windows_arm64",
        ("macos", "x86_64") => "darwin_amd64",
        ("macos", "aarch64") => "darwin_arm64",
        _ => anyhow::bail!(
            "{}",
            t(
                "Antigravity CLI does not support this processor architecture",
                "Antigravity CLI 不支持此处理器架构",
            )
        ),
    };
    Ok(format!(
        "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/{platform}.json"
    ))
}

pub(super) fn fetch_manifest() -> Result<Manifest> {
    let url = manifest_url()?;
    let mut cmd = download_with_timeout("20")?;
    cmd.arg(url);
    serde_json::from_slice(&crate::command::run(&mut cmd, None, &[0])?).context(t(
        "Failed to parse Antigravity CLI version manifest",
        "无法解析 Antigravity CLI 版本清单",
    ))
}

pub fn latest_version() -> Result<String> {
    let manifest = fetch_manifest()?;
    let version = manifest.version.trim().trim_start_matches(['v', 'V']);
    ensure!(
        !version.is_empty(),
        "{}",
        t(
            "Antigravity CLI manifest is missing version",
            "Antigravity CLI 清单缺少版本号",
        )
    );
    Ok(version.to_owned())
}

pub(super) fn sha512_file(path: &Path) -> Result<String> {
    let mut hash = Sha512::new();
    std::io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

pub(super) fn fetch_verified(path: &Path, manifest: &Manifest) -> Result<()> {
    #[cfg(windows)]
    crate::command::run(
        download_with_timeout("900")?
            .arg("--output")
            .arg(path)
            .arg("--")
            .arg(&manifest.url),
        None,
        &[0],
    )?;
    #[cfg(target_os = "macos")]
    fetch_archive(path, &manifest.url)?;
    ensure!(
        sha512_file(path)?.eq_ignore_ascii_case(&manifest.sha512),
        "{}",
        t("Antigravity CLI checksum mismatch", "Antigravity CLI 校验和不匹配")
    );
    Ok(())
}

#[cfg(target_os = "macos")]
fn fetch_archive(path: &Path, url: &str) -> Result<()> {
    // 官方 macOS 归档超过 100 MB，按段重试可以保留已完成的下载。
    let length = crate::command::run(
        download_with_timeout("20")?.args([
            "--head",
            "--output",
            "/dev/null",
            "--write-out",
            "%header{content-length}",
            "--",
            url,
        ]),
        None,
        &[0],
    )?;
    let size: u64 = std::str::from_utf8(&length)?
        .trim()
        .parse()
        .context(t(
            "Failed to read Antigravity installer package size",
            "无法读取 Antigravity 安装包大小",
        ))?;
    ensure!(
        (1..=1024 * 1024 * 1024).contains(&size),
        "{}",
        t(
            "Invalid Antigravity installer package size",
            "Antigravity 安装包大小异常",
        )
    );
    const CHUNK: u64 = 4 * 1024 * 1024;
    let mut curl = crate::command::command(Path::new("/usr/bin/curl"));
    curl.args([
        "--disable",
        "--parallel",
        "--parallel-immediate",
        "--parallel-max",
        "6",
        "--fail-early",
    ]);
    let mut parts = Vec::new();
    for index in 0..size.div_ceil(CHUNK) {
        if index > 0 {
            curl.arg("--next");
        }
        let start = index * CHUNK;
        let end = (start + CHUNK).min(size) - 1;
        let part = path.with_extension(index.to_string());
        curl.args(download_options("75"))
            .args(["--retry", "3", "--retry-all-errors", "--http1.1"])
            .args([
                "--max-filesize",
                &CHUNK.to_string(),
                "--range",
                &format!("{start}-{end}"),
                "--output",
            ])
            .arg(&part)
            .args(["--url", url]);
        parts.push(part);
    }
    crate::command::run(&mut curl, None, &[0]).context(t(
        "Failed to download Antigravity CLI installer package",
        "下载 Antigravity CLI 安装包失败",
    ))?;
    let mut archive = File::create(path)?;
    for part in parts {
        std::io::copy(&mut File::open(&part)?, &mut archive)?;
        std::fs::remove_file(part)?;
    }
    Ok(())
}

fn download_with_timeout(max_time_secs: &str) -> Result<std::process::Command> {
    #[cfg(windows)]
    let mut command = {
        let system = std::env::var_os("SystemRoot").context(t(
            "Failed to locate Windows system directory",
            "无法定位 Windows 系统目录",
        ))?;
        crate::command::command(&std::path::PathBuf::from(system).join("System32/curl.exe"))
    };
    #[cfg(target_os = "macos")]
    let mut command = crate::command::command(Path::new("/usr/bin/curl"));
    command.arg("--disable");
    #[cfg(target_os = "macos")]
    command.args(["--retry", "2", "--retry-all-errors"]);
    command.args(download_options(max_time_secs));
    Ok(command)
}

fn download_options(max_time_secs: &str) -> [&str; 12] {
    [
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--connect-timeout",
        "15",
        "--max-time",
        max_time_secs,
        "--fail",
        "--silent",
        "--show-error",
        "--location",
    ]
}
