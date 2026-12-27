use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
    fs::{self, File},
    path::{Path, PathBuf},
};
#[cfg(windows)]
use std::{
    io::{Read, Write},
    os::windows::process::CommandExt,
};

pub const GITHUB_REPO: &str = "yizixu/yi-code";
const GITHUB_RELEASES_URL: &str =
    "https://api.github.com/repos/yizixu/yi-code/releases?per_page=20";
#[cfg(windows)]
const MIN_PE_SIZE: u64 = 64 * 1024;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
#[cfg(windows)]
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
const UPDATE_READY_ENV: &str = "YI_CODE_UPDATE_READY_FILE";

const SITE_URL: Option<&str> = option_env!("YI_CODE_SITE_URL");
const SITE_KEY: Option<&str> = option_env!("YI_CODE_SITE_KEY");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    Website,
    Stable,
    Beta,
    Local,
}

impl Default for UpdateChannel {
    fn default() -> Self {
        Self::ALL[0]
    }
}

impl UpdateChannel {
    #[cfg(target_os = "macos")]
    pub const ALL: &'static [Self] = &[Self::Website];
    #[cfg(windows)]
    pub const ALL: &'static [Self] = if SITE_URL.is_some() && SITE_KEY.is_some() {
        &[Self::Website, Self::Stable, Self::Beta, Self::Local]
    } else {
        &[Self::Stable, Self::Beta, Self::Local]
    };

    pub fn label(self) -> &'static str {
        match self {
            Self::Website => "官网",
            Self::Stable => "稳定",
            Self::Beta => "测试",
            Self::Local => "本地",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Website => "局域网官网更新",
            Self::Stable => "GitHub Releases 正式版",
            Self::Beta => "含预发布的测试版",
            Self::Local => "本地或共享目录",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct UpdateConfig {
    #[serde(default)]
    pub channel: UpdateChannel,
    #[serde(default)]
    pub local_dir: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateArtifact {
    WebsitePackage {
        url: String,
        sha256: String,
    },
    LocalBinary {
        exe: PathBuf,
        cli: PathBuf,
        sha256: String,
        cli_sha256: String,
    },
    LocalZip {
        zip: PathBuf,
        sha256: String,
    },
    RemoteBinary {
        url: String,
        cli_url: String,
        sha256: Option<String>,
        cli_sha256: Option<String>,
    },
    RemoteZip {
        url: String,
        sha256: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub struct UpdateInfo {
    pub channel: UpdateChannel,
    pub current_version: String,
    pub latest_version: String,
    pub published_at: Option<String>,
    pub notes: Option<String>,
    pub source_label: String,
    pub release_url: Option<String>,
    pub has_update: bool,
    pub detail: String,
    pub artifact: Option<UpdateArtifact>,
}

#[derive(Deserialize)]
struct LocalManifest {
    version: String,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    cli_file: Option<String>,
    #[serde(default)]
    sha256: Option<String>,
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

pub fn current_version() -> &'static str {
    yi_engine::VERSION
}

pub fn acknowledge_update_startup() -> Result<()> {
    if let Some(path) = std::env::var_os(UPDATE_READY_ENV) {
        File::create_new(path).context("无法确认更新后的工作台已启动")?;
    }
    Ok(())
}

/// Cheap metadata fingerprint for a local update directory (no file hashing).
/// Returns `None` when the directory does not exist or contains no recognizable update artifact.
pub fn local_dir_fingerprint(dir: &Path) -> Option<String> {
    if dir.as_os_str().is_empty() || !dir.is_dir() {
        return None;
    }
    let stat = |path: &Path| -> Option<String> {
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        Some(format!("{name}:{}:{mtime}", meta.len()))
    };

    let mut parts = Vec::new();
    if let Some(path) = local_manifest_path(dir) {
        parts.extend(stat(&path));
        if let (Ok(manifest), Ok(dir)) = (read_local_manifest(&path), dunce::canonicalize(dir)) {
            for (name, default) in [
                (manifest.file, "yi-code.exe"),
                (manifest.cli_file, "yi.exe"),
            ] {
                if let Ok(path) = resolve_safe_child(&dir, manifest_file(name.as_deref(), default))
                {
                    parts.extend(stat(&path));
                }
            }
        }
    } else if let Some(exe) = stat(&dir.join("yi-code.exe")) {
        parts.push(exe);
        parts.extend(stat(&dir.join("yi.exe")));
    } else if let Ok(Some(zip)) = find_newest_local_zip(dir) {
        parts.extend(stat(&zip));
    }
    (!parts.is_empty()).then(|| parts.join("|"))
}

pub fn check_for_updates(config: &UpdateConfig) -> Result<UpdateInfo> {
    let current = current_version();
    ensure!(
        UpdateChannel::ALL.contains(&config.channel),
        "当前构建不支持此更新渠道"
    );
    match config.channel {
        UpdateChannel::Website => check_website(
            SITE_URL.context("此构建缺少官网地址")?,
            SITE_KEY.context("此构建缺少官网公钥")?,
            current,
        ),
        UpdateChannel::Local => {
            let current_exe = std::env::current_exe().context("无法定位当前程序路径")?;
            check_local_dir(Path::new(config.local_dir.trim()), current, &current_exe)
        }
        UpdateChannel::Stable | UpdateChannel::Beta => {
            check_github_releases(config.channel, current)
        }
    }
}

#[derive(Deserialize)]
struct SignedRelease {
    payload: String,
    signature: String,
}

#[derive(Deserialize)]
struct WebsiteRelease {
    #[cfg(target_os = "macos")]
    file: String,
    version: String,
    published_at: String,
    #[serde(default)]
    notes: String,
    sha256: String,
}

fn website_curl() -> Result<std::process::Command> {
    let mut cmd = curl_command()?;
    cmd.args(["--proto", "=http", "--noproxy", "*", "--max-redirs", "0"]);
    Ok(cmd)
}

fn check_website(site: &str, key: &str, current: &str) -> Result<UpdateInfo> {
    let manifest = if cfg!(target_os = "macos") {
        "mac.json"
    } else {
        "update.json"
    };
    let mut cmd = website_curl()?;
    cmd.args(["--max-time", "10", "--max-filesize", "65536", "--"])
        .arg(format!("{site}/{manifest}"));
    let raw = crate::command::run(&mut cmd, None, &[0]).context("无法连接局域网官网")?;
    let signed: SignedRelease = serde_json::from_slice(&raw).context("官网更新清单无效")?;
    UnparsedPublicKey::new(&ED25519, BASE64.decode(key)?)
        .verify(signed.payload.as_bytes(), &BASE64.decode(signed.signature)?)
        .map_err(|_| anyhow::anyhow!("官网更新清单签名校验失败"))?;
    let release: WebsiteRelease = serde_json::from_str(&signed.payload)?;
    let hash = release.sha256;
    ensure!(
        hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "官网更新包摘要无效"
    );
    let version = release.version;
    #[cfg(target_os = "macos")]
    let file = {
        ensure!(
            version.split('.').count() == 3
                && version
                    .split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())),
            "Mac 版本号无效"
        );
        ensure!(
            release.file == format!("yi-code-{version}-macos-intel.dmg"),
            "Mac 更新包名称无效"
        );
        release.file
    };
    #[cfg(windows)]
    let file = format!("yi-code-{hash}.zip");
    let has_update = compare_versions(&version, current) == Ordering::Greater;
    Ok(UpdateInfo {
        channel: UpdateChannel::Website,
        current_version: current.into(),
        latest_version: version.clone(),
        published_at: Some(format_timestamp_str(&release.published_at)),
        notes: Some(release.notes),
        source_label: site.into(),
        release_url: Some(format!("{site}/#release")),
        has_update,
        detail: if has_update {
            format!("官网已发布 yi-code v{version}")
        } else {
            format!("当前已是最新（官网 v{version}）")
        },
        artifact: has_update.then(|| UpdateArtifact::WebsitePackage {
            url: format!("{site}/{file}"),
            sha256: hash,
        }),
    })
}

fn check_local_dir(dir: &Path, current: &str, current_exe: &Path) -> Result<UpdateInfo> {
    ensure!(!dir.as_os_str().is_empty(), "请先填写本地更新检查目标目录");
    ensure!(dir.is_dir(), "本地更新目录不存在：{}", dir.display());
    let dir = dunce::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let mut info = UpdateInfo {
        channel: UpdateChannel::Local,
        current_version: current.to_owned(),
        latest_version: current.to_owned(),
        published_at: None,
        notes: None,
        source_label: dir.display().to_string(),
        release_url: None,
        has_update: false,
        detail: "已安装本地目录中的构建".into(),
        artifact: None,
    };

    let artifact = if let Some(path) = local_manifest_path(&dir) {
        let manifest = read_local_manifest(&path)?;
        let version = manifest.version.trim();
        ensure!(!version.is_empty(), "更新清单缺少 version 字段");
        info.latest_version = version.to_owned();
        info.published_at = manifest
            .published_at
            .as_deref()
            .map(format_timestamp_str)
            .or_else(|| format_file_mtime(&path));
        info.notes = manifest
            .notes
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        let target =
            resolve_safe_child(&dir, manifest_file(manifest.file.as_deref(), "yi-code.exe"))?;
        let sha256 = sha256_file(&target)?;
        if let Some(expected) = manifest
            .sha256
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            ensure!(
                sha256.eq_ignore_ascii_case(expected),
                "本地更新文件 SHA256 校验失败（期望 {expected}，实际 {sha256}）"
            );
        }
        if compare_versions(version, current) == Ordering::Less {
            info.detail = format!("当前已是最新（本地清单版本 v{}）", trim_v(version));
            return Ok(info);
        }
        info.detail = format!("已安装本地清单中的构建（v{}）", trim_v(version));
        if target
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
        {
            UpdateArtifact::LocalZip {
                zip: target,
                sha256,
            }
        } else {
            let cli =
                resolve_safe_child(&dir, manifest_file(manifest.cli_file.as_deref(), "yi.exe"))
                    .context("清单缺少配套的 yi.exe")?;
            local_binary_artifact(target, cli, sha256)?
        }
    } else if dir.join("yi-code.exe").is_file() {
        let exe = dir.join("yi-code.exe");
        let sha256 = sha256_file(&exe)?;
        info.latest_version = format!("本地构建 ({})", &sha256[..8]);
        info.published_at = format_file_mtime(&exe);
        local_binary_artifact(exe, dir.join("yi.exe"), sha256)?
    } else if let Some(zip) = find_newest_local_zip(&dir)? {
        let sha256 = sha256_file(&zip)?;
        info.latest_version = zip
            .file_name()
            .context("无法读取更新包文件名")?
            .to_string_lossy()
            .into_owned();
        info.published_at = format_file_mtime(&zip);
        info.notes = Some(format!(
            "压缩包：{}（SHA256：{sha256}）",
            info.latest_version
        ));
        info.detail = format!("已安装 {} 中的构建", info.latest_version);
        UpdateArtifact::LocalZip { zip, sha256 }
    } else {
        bail!(
            "目录 {} 中未找到 update.json、yi-code.exe 或 yi-code*.zip",
            dir.display()
        );
    };

    if !local_artifact_is_installed(&artifact, current_exe)? {
        info.has_update = true;
        info.detail = format!("发现本地更新 · {}", info.latest_version);
        info.artifact = Some(artifact);
    }
    Ok(info)
}

fn local_manifest_path(dir: &Path) -> Option<PathBuf> {
    ["update.json", "latest.json"]
        .into_iter()
        .map(|name| dir.join(name))
        .find(|path| path.is_file())
}

fn read_local_manifest(path: &Path) -> Result<LocalManifest> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("无法读取更新清单：{}", path.display()))?;
    serde_json::from_str(&raw)
        .with_context(|| format!("更新清单 JSON 格式无效：{}", path.display()))
}

fn manifest_file<'a>(name: Option<&'a str>, default: &'a str) -> &'a str {
    name.map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
}

fn local_binary_artifact(exe: PathBuf, cli: PathBuf, sha256: String) -> Result<UpdateArtifact> {
    let canonical_cli = dunce::canonicalize(&cli).context("缺少配套的 yi.exe")?;
    ensure!(
        dunce::canonicalize(&exe)? != canonical_cli,
        "工作台和配套 CLI 必须是两个文件"
    );
    let cli_sha256 = sha256_file(&cli).context("无法读取配套的 yi.exe")?;
    Ok(UpdateArtifact::LocalBinary {
        exe,
        cli,
        sha256,
        cli_sha256,
    })
}

fn local_artifact_is_installed(artifact: &UpdateArtifact, current_exe: &Path) -> Result<bool> {
    let current_cli = current_exe.with_file_name("yi.exe");
    let (exe_sha, cli_sha) = match artifact {
        UpdateArtifact::LocalBinary {
            sha256, cli_sha256, ..
        } => (sha256.clone(), cli_sha256.clone()),
        UpdateArtifact::LocalZip { zip, .. } => {
            let temp = tempfile::tempdir().context("无法创建检查更新包的临时目录")?;
            extract_zip_binaries(zip, temp.path())?;
            (
                sha256_file(&temp.path().join("yi-code.exe"))?,
                sha256_file(&temp.path().join("yi.exe"))?,
            )
        }
        _ => bail!("只能比较本地构建"),
    };
    Ok(current_cli.is_file()
        && sha256_file(current_exe)? == exe_sha
        && sha256_file(&current_cli)? == cli_sha)
}

fn check_github_releases(channel: UpdateChannel, current: &str) -> Result<UpdateInfo> {
    let mut cmd = curl_command()?;
    cmd.args([
        "-H",
        "Accept: application/vnd.github+json",
        "-H",
        "X-GitHub-Api-Version: 2022-11-28",
        "-H",
        &format!("User-Agent: yi-code/{current}"),
        "--",
        GITHUB_RELEASES_URL,
    ]);
    let raw = crate::command::run(&mut cmd, None, &[0])
        .context("无法连接 GitHub Releases 检查更新，请检查网络或代理设置")?;
    let releases: Vec<GitHubRelease> =
        serde_json::from_slice(&raw).context("无法解析 GitHub Releases 响应")?;
    select_github_release(releases, channel, current, true)
}

fn select_github_release(
    releases: Vec<GitHubRelease>,
    channel: UpdateChannel,
    current: &str,
    fetch_checksums: bool,
) -> Result<UpdateInfo> {
    let source_label = format!("GitHub Releases · {GITHUB_REPO}");
    let best = releases
        .into_iter()
        .filter(|rel| !rel.draft)
        .filter(|rel| match channel {
            UpdateChannel::Stable => !rel.prerelease,
            UpdateChannel::Beta => true,
            UpdateChannel::Local | UpdateChannel::Website => false,
        })
        .max_by(|a, b| compare_versions(&a.tag_name, &b.tag_name));

    let Some(release) = best else {
        return Ok(UpdateInfo {
            channel,
            current_version: current.to_owned(),
            latest_version: current.to_owned(),
            published_at: None,
            notes: None,
            source_label,
            release_url: Some(format!("https://github.com/{GITHUB_REPO}/releases")),
            has_update: false,
            detail: format!("{}渠道暂未发布可用版本", channel.label()),
            artifact: None,
        });
    };

    let latest_version = release.tag_name.trim().to_owned();
    let has_update = compare_versions(&latest_version, current) == Ordering::Greater;
    let published_at = release.published_at.as_deref().map(format_timestamp_str);
    let notes = release
        .body
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            release
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });

    let artifact = if has_update {
        pick_github_artifact(&release.assets, fetch_checksums)
    } else {
        None
    };

    let detail = if !has_update {
        format!("当前已是最新（最新版本 v{}）", trim_v(&latest_version))
    } else if artifact.is_some() {
        let tag_kind = if release.prerelease {
            "测试版"
        } else {
            "正式版"
        };
        format!("发现新{tag_kind} v{}", trim_v(&latest_version))
    } else {
        format!(
            "发现新版本 v{}，请在发布页查看包含 yi-code.exe 和 yi.exe 的 Windows 安装包",
            trim_v(&latest_version)
        )
    };

    Ok(UpdateInfo {
        channel,
        current_version: current.to_owned(),
        latest_version,
        published_at,
        notes,
        source_label,
        release_url: release.html_url,
        has_update,
        detail,
        artifact,
    })
}

fn pick_github_artifact(assets: &[GitHubAsset], fetch_checksums: bool) -> Option<UpdateArtifact> {
    let arch_tokens: &[&str] = match std::env::consts::ARCH {
        "aarch64" => &["arm64", "aarch64"],
        _ => &["x86_64", "x64", "amd64", "win64"],
    };

    // 1. Prefer a Windows zip package matching arch, then generic windows zip, then any yi-code*.zip.
    let zip_asset = assets
        .iter()
        .find(|a| {
            let n = a.name.to_ascii_lowercase();
            n.ends_with(".zip")
                && n.contains("yi-code")
                && (n.contains("win") || n.contains("windows"))
                && arch_tokens.iter().any(|t| n.contains(t))
        })
        .or_else(|| {
            assets.iter().find(|a| {
                let n = a.name.to_ascii_lowercase();
                n.ends_with(".zip") && n.contains("yi-code") && n.contains("win")
            })
        })
        .or_else(|| {
            assets.iter().find(|a| {
                let n = a.name.to_ascii_lowercase();
                n.ends_with(".zip") && n.contains("yi-code")
            })
        });

    if let Some(zip) = zip_asset {
        let sha256 = if fetch_checksums {
            lookup_remote_sha256(assets, &zip.name)
        } else {
            None
        };
        return Some(UpdateArtifact::RemoteZip {
            url: zip.browser_download_url.clone(),
            sha256,
        });
    }

    // 2. Direct yi-code.exe and yi.exe assets.
    let exe_asset = assets.iter().find(|a| {
        let n = a.name.to_ascii_lowercase();
        n == "yi-code.exe" || (n.starts_with("yi-code") && n.ends_with(".exe"))
    })?;
    let cli_asset = assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("yi.exe"))?;
    let checksum = |name| {
        fetch_checksums
            .then(|| lookup_remote_sha256(assets, name))
            .flatten()
    };
    Some(UpdateArtifact::RemoteBinary {
        url: exe_asset.browser_download_url.clone(),
        cli_url: cli_asset.browser_download_url.clone(),
        sha256: checksum(&exe_asset.name),
        cli_sha256: checksum(&cli_asset.name),
    })
}

fn lookup_remote_sha256(assets: &[GitHubAsset], target_name: &str) -> Option<String> {
    let dedicated_name = format!("{target_name}.sha256");
    let dedicated = assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(&dedicated_name));
    let checksum_asset = dedicated.or_else(|| {
        assets.iter().find(|a| {
            matches!(
                a.name.to_ascii_lowercase().as_str(),
                "sha256sums" | "sha256sums.txt" | "sha256.txt"
            )
        })
    })?;
    let mut cmd = curl_command().ok()?;
    cmd.args(["--", &checksum_asset.browser_download_url]);
    let raw = crate::command::run(&mut cmd, None, &[0]).ok()?;
    let text = String::from_utf8_lossy(&raw);
    parse_sha256_manifest(&text, target_name).or_else(|| {
        let token = text.trim();
        (dedicated.is_some() && is_sha256_hex(token)).then(|| token.to_ascii_lowercase())
    })
}

fn parse_sha256_manifest(text: &str, target_name: &str) -> Option<String> {
    let target_lower = target_name.to_ascii_lowercase();
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    for line in &lines {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        if !is_sha256_hex(hash) {
            continue;
        }
        if let Some(rest) = parts.next() {
            let name = rest.trim_start_matches('*').to_ascii_lowercase();
            if name == target_lower || name.ends_with(&format!("/{target_lower}")) {
                return Some(hash.to_ascii_lowercase());
            }
        }
    }
    None
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(target_os = "macos")]
pub fn stage_and_launch_update(info: &UpdateInfo) -> Result<()> {
    let Some(UpdateArtifact::WebsitePackage { url, sha256 }) = &info.artifact else {
        bail!("缺少 Mac 更新包");
    };
    let downloads = std::env::home_dir()
        .context("无法定位主目录")?
        .join("Downloads");
    fs::create_dir_all(&downloads)?;
    let temp = tempfile::NamedTempFile::new_in(&downloads)?;
    let mut cmd = website_curl()?;
    cmd.arg("--output").arg(temp.path()).arg("--").arg(url);
    crate::command::run(&mut cmd, None, &[0]).context("下载官网更新包失败")?;
    verify_sha256(temp.path(), sha256)?;
    let dmg = downloads.join(format!("yi-code-{}-macos-intel.dmg", info.latest_version));
    if dmg.exists() {
        verify_sha256(&dmg, sha256).context("下载目录中存在同名文件，请移走后重试")?;
    } else {
        temp.persist_noclobber(&dmg)?;
    }
    crate::file_preview::open_default(&dmg)
}

#[cfg(windows)]
pub fn stage_and_launch_update(info: &UpdateInfo) -> Result<()> {
    let artifact = info
        .artifact
        .as_ref()
        .context("当前更新结果没有可安装的程序包")?;
    let target_exe = std::env::current_exe().context("无法定位当前程序路径")?;
    let target_exe = dunce::simplified(&target_exe);
    ensure!(
        !target_exe
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("yi.exe")),
        "工作台和配套 CLI 的安装路径冲突"
    );
    let target_dir = target_exe.parent().context("无法定位当前程序目录")?;
    cleanup_stale_backup_dir(target_dir)?;
    let backup_dir = target_dir.join(".yi-code-update");
    ensure!(
        !backup_dir.exists(),
        "更新备份目录已存在且无法清理：{}",
        backup_dir.display()
    );
    let staging = tempfile::Builder::new()
        .prefix("yi-code-update-")
        .tempdir()
        .context("无法创建临时更新目录")?;

    stage_artifact(artifact, staging.path())?;
    verify_windows_pe(&staging.path().join("yi-code.exe")).context("新版 yi-code.exe 校验失败")?;
    verify_windows_pe(&staging.path().join("yi.exe")).context("配套 yi.exe 校验失败")?;

    let script_path = staging.path().join("apply-update.ps1");
    let log_path = std::env::temp_dir().join("yi-code-updater.log");
    write_apply_script(&script_path, std::process::id(), target_exe, &log_path)?;
    spawn_update_script(&script_path)?;
    let _ = staging.keep();
    Ok(())
}

fn powershell() -> Result<PathBuf> {
    let system = std::env::var_os("SystemRoot").context("无法定位 Windows 系统目录")?;
    Ok(PathBuf::from(system).join("System32/WindowsPowerShell/v1.0/powershell.exe"))
}

#[cfg(windows)]
fn spawn_update_script(script_path: &Path) -> Result<std::process::Child> {
    let powershell = powershell()?;
    let launch = |flags: u32| {
        let mut cmd = std::process::Command::new(&powershell);
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(script_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(flags);
        cmd.spawn()
    };
    // Never combine CREATE_NO_WINDOW with DETACHED_PROCESS: Windows PowerShell 5.1
    // exits immediately without executing the script under that conflicting pair.
    let base_flags = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
    launch(base_flags | CREATE_BREAKAWAY_FROM_JOB)
        .or_else(|_| launch(base_flags))
        .context("无法启动后台更新脚本")
}

#[cfg(windows)]
fn stage_artifact(artifact: &UpdateArtifact, staging_dir: &Path) -> Result<()> {
    let staged_exe = staging_dir.join("yi-code.exe");
    let staged_cli = staging_dir.join("yi.exe");
    let staged_zip = staging_dir.join("update.zip");
    match artifact {
        UpdateArtifact::WebsitePackage { url, sha256 } => {
            let mut cmd = website_curl()?;
            cmd.arg("--output").arg(&staged_zip).arg("--").arg(url);
            crate::command::run(&mut cmd, None, &[0]).context("下载官网更新包失败")?;
            verify_sha256(&staged_zip, sha256)?;
            extract_zip_binaries(&staged_zip, staging_dir)?;
        }
        UpdateArtifact::LocalBinary {
            exe,
            cli,
            sha256,
            cli_sha256,
        } => {
            fs::copy(exe, &staged_exe).context("复制新版 yi-code.exe 失败")?;
            verify_sha256(&staged_exe, sha256).context("yi-code.exe 已变化，请重新检查更新")?;
            fs::copy(cli, &staged_cli).context("复制配套 yi.exe 失败")?;
            verify_sha256(&staged_cli, cli_sha256).context("yi.exe 已变化，请重新检查更新")?;
        }
        UpdateArtifact::LocalZip { zip, sha256 } => {
            fs::copy(zip, &staged_zip).context("复制更新压缩包失败")?;
            verify_sha256(&staged_zip, sha256).context("更新压缩包已变化，请重新检查更新")?;
            extract_zip_binaries(&staged_zip, staging_dir)?;
        }
        UpdateArtifact::RemoteBinary {
            url,
            cli_url,
            sha256,
            cli_sha256,
        } => {
            download_to_file(url, &staged_exe).context("下载新版 yi-code.exe 失败")?;
            if let Some(expected) = sha256 {
                verify_sha256(&staged_exe, expected)?;
            }
            download_to_file(cli_url, &staged_cli).context("下载配套 yi.exe 失败")?;
            if let Some(expected) = cli_sha256 {
                verify_sha256(&staged_cli, expected)?;
            }
        }
        UpdateArtifact::RemoteZip { url, sha256 } => {
            download_to_file(url, &staged_zip).context("下载更新压缩包失败")?;
            if let Some(expected) = sha256 {
                verify_sha256(&staged_zip, expected)?;
            }
            extract_zip_binaries(&staged_zip, staging_dir)?;
        }
    }
    Ok(())
}

fn verify_sha256(path: &Path, expected: &str) -> Result<()> {
    let actual = sha256_file(path)?;
    ensure!(
        actual.eq_ignore_ascii_case(expected),
        "SHA256 校验失败：{}",
        path.display()
    );
    Ok(())
}

fn extract_zip_binaries(zip_path: &Path, staging_dir: &Path) -> Result<()> {
    // Read only the two designated files. Archive paths never become output paths.
    let script = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [IO.Compression.ZipFile]::OpenRead($env:YI_CODE_UPDATE_ZIP)
try {
    $exe = @($zip.Entries | Where-Object Name -eq 'yi-code.exe')
    $cli = @($zip.Entries | Where-Object Name -eq 'yi.exe')
    if ($exe.Count -ne 1 -or $cli.Count -ne 1) {
        throw 'The archive must contain exactly one yi-code.exe and one yi.exe.'
    }
    $exeDir = $exe[0].FullName.Substring(0, $exe[0].FullName.Length - $exe[0].Name.Length)
    $cliDir = $cli[0].FullName.Substring(0, $cli[0].FullName.Length - $cli[0].Name.Length)
    if ($exeDir -ne $cliDir) { throw 'yi-code.exe and yi.exe must share a directory.' }
    [IO.Compression.ZipFileExtensions]::ExtractToFile($exe[0], (Join-Path $env:YI_CODE_UPDATE_DEST 'yi-code.exe'))
    [IO.Compression.ZipFileExtensions]::ExtractToFile($cli[0], (Join-Path $env:YI_CODE_UPDATE_DEST 'yi.exe'))
} finally {
    $zip.Dispose()
}
"#;
    let mut cmd = crate::command::command(&powershell()?);
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("YI_CODE_UPDATE_ZIP", zip_path)
        .env("YI_CODE_UPDATE_DEST", staging_dir);
    crate::command::run(&mut cmd, None, &[0])
        .context("无法读取 ZIP 中配套的 yi-code.exe 和 yi.exe")?;
    Ok(())
}

#[cfg(windows)]
fn verify_windows_pe(path: &Path) -> Result<()> {
    use std::io::{Seek, SeekFrom};

    let mut file = File::open(path).with_context(|| format!("无法打开 {}", path.display()))?;
    let len = file.metadata()?.len();
    ensure!(len >= MIN_PE_SIZE, "更新程序文件体积异常");
    let mut dos = [0; 64];
    file.read_exact(&mut dos)?;
    ensure!(&dos[..2] == b"MZ", "更新文件缺少 Windows DOS 头");
    let offset = u32::from_le_bytes(dos[60..64].try_into()?) as u64;
    ensure!(
        offset >= 64 && offset + 26 <= len,
        "更新文件的 PE 头位置无效"
    );
    file.seek(SeekFrom::Start(offset))?;
    let mut pe = [0; 26];
    file.read_exact(&mut pe)?;
    ensure!(&pe[..4] == b"PE\0\0", "更新文件缺少 Windows PE 签名");
    let machine = u16::from_le_bytes(pe[4..6].try_into()?);
    let (expected_machine, expected_magic) = match std::env::consts::ARCH {
        "x86_64" => (0x8664, 0x20b),
        "aarch64" => (0xaa64, 0x20b),
        "x86" => (0x014c, 0x10b),
        arch => bail!("更新程序不支持当前架构 {arch}"),
    };
    let optional_size = u16::from_le_bytes(pe[20..22].try_into()?);
    let flags = u16::from_le_bytes(pe[22..24].try_into()?);
    let magic = u16::from_le_bytes(pe[24..26].try_into()?);
    ensure!(
        machine == expected_machine && magic == expected_magic,
        "更新程序与当前架构不匹配"
    );
    ensure!(
        optional_size >= 2
            && offset + 24 + u64::from(optional_size) <= len
            && flags & 0x2002 == 0x0002,
        "更新文件不是 Windows 可执行程序"
    );
    Ok(())
}

#[cfg(windows)]
fn ps_quote(path: &Path) -> String {
    let path = path.display().to_string();
    format!(
        "'{}'",
        path.replace('\'', "''")
            .replace('‘', "‘‘")
            .replace('’', "’’")
    )
}

#[cfg(windows)]
fn write_apply_script(
    script_path: &Path,
    pid: u32,
    target_exe: &Path,
    log_path: &Path,
) -> Result<()> {
    let script = format!(
        r#"$ErrorActionPreference = 'Stop'
$parentPid = {pid}
$targetExe = {target_exe}
$targetDir = [IO.Path]::GetDirectoryName($targetExe)
$backupDir = Join-Path $targetDir '.yi-code-update'
$readyFile = Join-Path $PSScriptRoot 'startup-ready'
$logFile = {log_file}
$targets = @($targetExe, (Join-Path $targetDir 'yi.exe'))
$staged = @((Join-Path $PSScriptRoot 'yi-code.exe'), (Join-Path $PSScriptRoot 'yi.exe'))
$prepared = @((Join-Path $backupDir 'workbench.new'), (Join-Path $backupDir 'cli.new'))
$backups = @((Join-Path $backupDir 'workbench.bak'), (Join-Path $backupDir 'cli.bak'))
$replaced = @($false, $false)
$ownsBackup = $false
$removeBackup = $false
$newProcess = $null

function Write-UpdateLog([string]$msg) {{
    try {{
        $ts = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss.fff')
        Add-Content -LiteralPath $logFile -Value "[$ts] $msg" -Encoding UTF8 -ErrorAction SilentlyContinue
    }} catch {{}}
}}

try {{
    Write-UpdateLog "Waiting for PID $parentPid before updating $targetExe"
    $parent = Get-Process -Id $parentPid -ErrorAction SilentlyContinue
    if ($parent -and -not $parent.WaitForExit(20000)) {{
        Write-UpdateLog 'Previous workbench did not exit before the timeout.'
        exit 1
    }}
    try {{
        New-Item -Path $backupDir -ItemType Directory | Out-Null
        $ownsBackup = $true
        if (-not [IO.File]::Exists($targetExe) -or [IO.Directory]::Exists($targets[1])) {{
            throw 'The installation directory does not contain the expected workbench and CLI paths.'
        }}
        for ($i = 0; $i -lt $targets.Length; $i++) {{
            [IO.File]::Copy($staged[$i], $prepared[$i])
        }}
        for ($i = 0; $i -lt $targets.Length; $i++) {{
            if ([IO.File]::Exists($targets[$i])) {{
                [IO.File]::Move($targets[$i], $backups[$i])
            }}
        }}
        for ($i = 0; $i -lt $targets.Length; $i++) {{
            [IO.File]::Move($prepared[$i], $targets[$i])
            $replaced[$i] = $true
        }}

        try {{
            $env:{ready_env} = $readyFile
            $newProcess = Start-Process -FilePath $targetExe -WorkingDirectory $targetDir -NoNewWindow -PassThru
        }} finally {{
            Remove-Item Env:{ready_env} -ErrorAction SilentlyContinue
        }}
        $startup = [Diagnostics.Stopwatch]::StartNew()
        while (-not [IO.File]::Exists($readyFile)) {{
            if ($newProcess.WaitForExit(100)) {{ throw 'The updated workbench exited during startup.' }}
            if ($startup.Elapsed.TotalSeconds -ge 30) {{ throw 'The updated workbench did not finish startup.' }}
        }}
        if ($newProcess.HasExited) {{ throw 'The updated workbench exited during startup.' }}
        $removeBackup = $true
        Write-UpdateLog 'The updated workbench confirmed startup.'
    }} catch {{
        Write-UpdateLog "Update failed: $_"
        if ($newProcess -and -not $newProcess.HasExited) {{
            $newProcess.Kill()
            if (-not $newProcess.WaitForExit(5000)) {{
                throw 'The updated workbench could not be stopped for rollback.'
            }}
        }}
        $restored = $true
        if ($ownsBackup) {{
            for ($i = 0; $i -lt $targets.Length; $i++) {{
                try {{
                    if ($replaced[$i]) {{ [IO.File]::Delete($targets[$i]) }}
                    if ([IO.File]::Exists($backups[$i])) {{
                        [IO.File]::Move($backups[$i], $targets[$i])
                    }}
                }} catch {{
                    Write-UpdateLog "Could not restore $($targets[$i]): $_"
                    $restored = $false
                }}
            }}
            $removeBackup = $restored
        }} elseif ([IO.Directory]::Exists($backupDir)) {{
            $restored = $false
        }}
        if ($restored) {{
            Start-Process -FilePath $targetExe -WorkingDirectory $targetDir
            Write-UpdateLog 'Relaunched the previous workbench.'
        }} else {{
            Write-UpdateLog "Backups retained in $backupDir"
        }}
        exit 1
    }}
}} catch {{
    Write-UpdateLog "Updater stopped: $_"
    exit 1
}} finally {{
    try {{
        if ($removeBackup) {{
            foreach ($file in ($backups + $prepared)) {{
                if (-not [IO.File]::Exists($file)) {{ continue }}
                for ($attempt = 0; $attempt -lt 10; $attempt++) {{
                    try {{
                        [IO.File]::Delete($file)
                        break
                    }} catch {{
                        if ($attempt -eq 9) {{ throw }}
                        Start-Sleep -Milliseconds 200
                    }}
                }}
            }}
            [IO.Directory]::Delete($backupDir)
        }}
    }} catch {{
        Write-UpdateLog "Backup cleanup failed: $_"
    }}
    Remove-Item -LiteralPath $PSScriptRoot -Recurse -Force -ErrorAction SilentlyContinue
}}
"#,
        target_exe = ps_quote(target_exe),
        log_file = ps_quote(log_path),
        ready_env = UPDATE_READY_ENV,
    );

    let mut file = File::create(script_path)?;
    // UTF-8 BOM ensures Windows PowerShell 5.1 parses Unicode paths accurately.
    file.write_all(&[0xEF, 0xBB, 0xBF])?;
    file.write_all(script.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

#[cfg(windows)]
fn cleanup_stale_backup_dir(target_dir: &Path) -> Result<()> {
    const KNOWN_FILES: [&str; 4] = ["workbench.bak", "cli.bak", "workbench.new", "cli.new"];

    let backup_dir = target_dir.join(".yi-code-update");
    let Ok(meta) = fs::symlink_metadata(&backup_dir) else {
        return Ok(());
    };
    if !meta.is_dir() {
        bail!("更新备份路径已被非目录占用：{}", backup_dir.display());
    }
    for entry in fs::read_dir(&backup_dir)
        .with_context(|| format!("无法读取更新备份目录：{}", backup_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let known = name
            .to_str()
            .is_some_and(|n| KNOWN_FILES.iter().any(|k| n.eq_ignore_ascii_case(k)));
        ensure!(
            known && entry.file_type()?.is_file(),
            "更新备份目录包含未知文件，请手动检查后清理：{}",
            path.display()
        );
        fs::remove_file(&path).with_context(|| {
            format!(
                "无法清理上次更新残留的备份文件（可能仍被进程占用）：{}",
                path.display()
            )
        })?;
    }
    fs::remove_dir(&backup_dir)
        .with_context(|| format!("无法清理上次更新残留的备份目录：{}", backup_dir.display()))?;
    Ok(())
}

fn resolve_safe_child(base_dir: &Path, relative: &str) -> Result<PathBuf> {
    let rel_path = Path::new(relative);
    ensure!(!rel_path.is_absolute(), "更新清单文件路径必须是相对路径");
    let joined = base_dir.join(rel_path);
    let canonical = dunce::canonicalize(&joined)
        .with_context(|| format!("找不到更新文件：{}", joined.display()))?;
    ensure!(
        canonical.starts_with(base_dir),
        "更新文件路径超出了目标目录范围"
    );
    Ok(canonical)
}

fn find_newest_local_zip(dir: &Path) -> Result<Option<PathBuf>> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("yi-code") && lower.ends_with(".zip") {
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(prev, _)| mtime > *prev) {
                best = Some((mtime, path));
            }
        }
    }
    Ok(best.map(|(_, path)| path))
}

fn curl_command() -> Result<std::process::Command> {
    #[cfg(target_os = "macos")]
    let mut command = crate::command::command(Path::new("/usr/bin/curl"));
    #[cfg(windows)]
    let system = std::env::var_os("SystemRoot").context("无法定位 Windows 系统目录")?;
    #[cfg(windows)]
    let mut command = crate::command::command(&PathBuf::from(system).join("System32/curl.exe"));
    command.args([
        "--disable",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--connect-timeout",
        "15",
        "--max-time",
        "600",
        "--fail",
        "--silent",
        "--show-error",
        "--location",
    ]);
    Ok(command)
}

#[cfg(windows)]
fn download_to_file(url: &str, dest: &Path) -> Result<()> {
    let mut cmd = curl_command()?;
    cmd.arg("--output").arg(dest).arg("--").arg(url);
    crate::command::run(&mut cmd, None, &[0])?;
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("无法打开文件：{}", path.display()))?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
}

fn format_file_mtime(path: &Path) -> Option<String> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    let dt: chrono::DateTime<chrono::Local> = modified.into();
    Some(dt.format("%Y-%m-%d %H:%M:%S").to_string())
}

fn format_timestamp_str(raw: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(raw.trim())
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|_| raw.trim().to_owned())
}

pub fn trim_v(version: &str) -> &str {
    version.trim().trim_start_matches(['v', 'V'])
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedVersion {
    core: Vec<u64>,
    prerelease: Option<Vec<String>>,
}

fn parse_version(raw: &str) -> ParsedVersion {
    let trimmed = trim_v(raw);
    let without_build = trimmed.split('+').next().unwrap_or(trimmed);
    let (core_str, pre_str) = match without_build.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (without_build, None),
    };
    let mut core: Vec<u64> = core_str
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect();
    while core.len() < 3 {
        core.push(0);
    }
    let prerelease = pre_str
        .filter(|s| !s.is_empty())
        .map(|s| s.split('.').map(str::to_owned).collect());
    ParsedVersion { core, prerelease }
}

pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let pa = parse_version(a);
    let pb = parse_version(b);
    let len = pa.core.len().max(pb.core.len());
    for i in 0..len {
        let va = pa.core.get(i).copied().unwrap_or(0);
        let vb = pb.core.get(i).copied().unwrap_or(0);
        match va.cmp(&vb) {
            Ordering::Equal => continue,
            ord => return ord,
        }
    }
    match (&pa.prerelease, &pb.prerelease) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(la), Some(lb)) => {
            let n = la.len().min(lb.len());
            for i in 0..n {
                let ord = match (la[i].parse::<u64>(), lb[i].parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => la[i].cmp(&lb[i]),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            la.len().cmp(&lb.len())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "需要已部署的官网和发布公钥"]
    fn website_delivers_signed_pair_to_older_clients() -> Result<()> {
        let site = SITE_URL.context("缺少官网地址")?;
        let key = SITE_KEY.context("缺少发布公钥")?;
        assert_eq!(UpdateChannel::default(), UpdateChannel::Website);
        let latest = check_for_updates(&UpdateConfig::default())?;
        assert_eq!(latest.latest_version, current_version());
        assert!(!latest.has_update && latest.artifact.is_none());
        assert!(check_website(site, &BASE64.encode([0; 32]), "0.1.0").is_err());

        let update = check_website(site, key, "0.1.0")?;
        assert!(update.has_update);
        let stage = tempfile::tempdir()?;
        stage_artifact(&update.artifact.unwrap(), stage.path())?;
        for name in ["yi-code.exe", "yi.exe"] {
            let path = stage.path().join(name);
            verify_windows_pe(&path)?;
            assert_eq!(
                sha256_file(&path)?,
                sha256_file(&Path::new("target/release").join(name))?
            );
        }
        Ok(())
    }

    #[test]
    fn compares_semver_and_prereleases_correctly() {
        assert_eq!(compare_versions("v0.2.0", "0.1.0"), Ordering::Greater);
        assert_eq!(compare_versions("0.2.0-beta.1", "0.1.0"), Ordering::Greater);
        assert_eq!(compare_versions("0.2.0", "0.2.0-beta.1"), Ordering::Greater);
        assert_eq!(
            compare_versions("0.2.0-beta.10", "0.2.0-beta.2"),
            Ordering::Greater
        );
        assert_eq!(compare_versions("v0.1.0", "0.1.0+build.5"), Ordering::Equal);
    }

    #[test]
    fn local_dir_supports_manifest_and_raw_binary_modes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let current_dir = temp.path().join("current");
        let target_dir = temp.path().join("release");
        fs::create_dir_all(&current_dir)?;
        fs::create_dir_all(&target_dir)?;

        let current_exe = current_dir.join("yi-code.exe");
        let target_exe = target_dir.join("yi-code.exe");
        fs::write(&current_exe, b"MZ-old-binary")?;
        fs::write(&target_exe, b"MZ-old-binary")?;
        fs::write(current_dir.join("yi.exe"), b"old-cli")?;
        fs::write(target_dir.join("yi.exe"), b"old-cli")?;

        // Identical SHA256 -> up to date.
        let same = check_local_dir(&target_dir, "0.1.0", &current_exe)?;
        assert!(!same.has_update);
        assert!(same.artifact.is_none());

        fs::write(target_dir.join("yi.exe"), b"new-cli")?;
        assert!(check_local_dir(&target_dir, "0.1.0", &current_exe)?.has_update);
        fs::write(current_dir.join("yi.exe"), b"new-cli")?;
        assert!(!check_local_dir(&target_dir, "0.1.0", &current_exe)?.has_update);

        // Different SHA256 without manifest -> detects local build update.
        fs::write(&target_exe, b"MZ-new-binary-payload")?;
        let raw_update = check_local_dir(&target_dir, "0.1.0", &current_exe)?;
        assert!(raw_update.has_update);
        assert!(matches!(
            raw_update.artifact,
            Some(UpdateArtifact::LocalBinary { .. })
        ));

        // With update.json manifest -> reads version, notes, and validates sha256.
        let sha = sha256_file(&target_exe)?;
        fs::write(
            target_dir.join("update.json"),
            serde_json::json!({
                "version": "0.2.0",
                "notes": "修复若干问题",
                "file": "yi-code.exe",
                "sha256": sha,
            })
            .to_string(),
        )?;
        let manifest_update = check_local_dir(&target_dir, "0.1.0", &current_exe)?;
        assert!(manifest_update.has_update);
        assert_eq!(manifest_update.latest_version, "0.2.0");
        assert_eq!(manifest_update.notes.as_deref(), Some("修复若干问题"));

        let staging = tempfile::tempdir()?;
        fs::write(target_dir.join("yi.exe"), b"changed-after-check")?;
        let artifact = manifest_update.artifact.unwrap();
        assert!(
            stage_artifact(&artifact, staging.path())
                .unwrap_err()
                .to_string()
                .contains("yi.exe 已变化")
        );
        fs::remove_file(target_dir.join("yi.exe"))?;
        assert!(
            stage_artifact(&artifact, staging.path())
                .unwrap_err()
                .to_string()
                .contains("复制配套 yi.exe 失败")
        );
        assert!(check_local_dir(&target_dir, "0.1.0", &current_exe).is_err());

        // Manifest pointing outside target_dir must be rejected.
        fs::write(
            target_dir.join("update.json"),
            r#"{"version":"0.3.0","file":"../current/yi-code.exe"}"#,
        )?;
        assert!(check_local_dir(&target_dir, "0.1.0", &current_exe).is_err());
        Ok(())
    }

    #[test]
    fn github_release_selection_respects_stable_and_beta_channels() -> Result<()> {
        let make_release = |tag: &str, prerelease: bool, draft: bool| GitHubRelease {
            tag_name: tag.to_owned(),
            name: Some(tag.to_owned()),
            body: Some(format!("Notes for {tag}")),
            draft,
            prerelease,
            published_at: Some("2026-12-14T10:00:00Z".to_owned()),
            html_url: Some(format!(
                "https://github.com/{GITHUB_REPO}/releases/tag/{tag}"
            )),
            assets: vec![GitHubAsset {
                name: "yi-code-windows-x86_64.zip".to_owned(),
                browser_download_url: format!("https://example.com/{tag}.zip"),
            }],
        };

        let releases = vec![
            make_release("v0.2.0", false, false),
            make_release("v0.3.0-beta.1", true, false),
            make_release("v0.4.0", false, true),
        ];

        let stable = select_github_release(
            vec![
                make_release("v0.2.0", false, false),
                make_release("v0.3.0-beta.1", true, false),
                make_release("v0.4.0", false, true),
            ],
            UpdateChannel::Stable,
            "0.1.0",
            false,
        )?;
        assert!(stable.has_update);
        assert_eq!(stable.latest_version, "v0.2.0");
        assert!(matches!(
            stable.artifact,
            Some(UpdateArtifact::RemoteZip { .. })
        ));

        let beta = select_github_release(releases, UpdateChannel::Beta, "0.1.0", false)?;
        assert!(beta.has_update);
        assert_eq!(beta.latest_version, "v0.3.0-beta.1");
        Ok(())
    }

    #[test]
    fn parses_sha256_manifest_formats() {
        let hash = "a".repeat(64);
        let multi = format!(
            "{}  other.zip\n{} *yi-code-windows-x86_64.zip\n",
            "b".repeat(64),
            hash
        );
        assert_eq!(
            parse_sha256_manifest(&multi, "yi-code-windows-x86_64.zip").as_deref(),
            Some(hash.as_str())
        );
        assert_eq!(
            parse_sha256_manifest(&format!("{hash}  yi-code.exe"), "yi.exe"),
            None
        );
    }

    #[test]
    fn remote_binary_release_requires_a_companion_cli() {
        let mut assets = vec![GitHubAsset {
            name: "yi-code.exe".into(),
            browser_download_url: "https://example.com/yi-code.exe".into(),
        }];
        assert!(pick_github_artifact(&assets, false).is_none());
        assets.push(GitHubAsset {
            name: "yi.exe".into(),
            browser_download_url: "https://example.com/yi.exe".into(),
        });
        assert!(
            matches!(pick_github_artifact(&assets, false), Some(UpdateArtifact::RemoteBinary { cli_url, .. }) if cli_url == "https://example.com/yi.exe")
        );
    }

    #[test]
    fn local_zip_detects_installed_pair_and_replacement_at_same_path() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let current = temp.path().join("installed");
        let payload = temp.path().join("payload");
        let release = temp.path().join("release");
        for dir in [&current, &payload, &release] {
            fs::create_dir(dir)?;
        }
        let current_exe = current.join("yi-code.exe");
        let current_cli = current.join("yi.exe");
        fs::write(&current_exe, b"workbench")?;
        fs::write(&current_cli, b"cli v1")?;
        fs::copy(&current_exe, payload.join("yi-code.exe"))?;
        fs::copy(&current_cli, payload.join("yi.exe"))?;

        let zip = release.join("yi-code-win.zip");
        let pack = || -> Result<()> {
            let mut cmd = crate::command::command(&powershell()?);
            cmd.args(["-NoProfile", "-NonInteractive", "-Command", r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
[IO.File]::Delete($env:TEST_UPDATE_ZIP)
[IO.Compression.ZipFile]::CreateFromDirectory($env:TEST_UPDATE_PAYLOAD, $env:TEST_UPDATE_ZIP, 'Optimal', $true)
"#])
                .env("TEST_UPDATE_PAYLOAD", &payload)
                .env("TEST_UPDATE_ZIP", &zip);
            crate::command::run(&mut cmd, None, &[0])?;
            Ok(())
        };
        pack()?;
        assert!(!check_local_dir(&release, "0.1.0", &current_exe)?.has_update);
        let first_fingerprint = local_dir_fingerprint(&release);

        fs::write(payload.join("yi.exe"), b"replacement cli v2")?;
        pack()?;
        assert_ne!(local_dir_fingerprint(&release), first_fingerprint);
        let changed = check_local_dir(&release, "0.1.0", &current_exe)?;
        assert!(changed.has_update);
        let artifact = changed.artifact.unwrap();
        let staged = tempfile::tempdir()?;
        stage_artifact(&artifact, staged.path())?;
        fs::copy(staged.path().join("yi.exe"), &current_cli)?;
        assert!(!check_local_dir(&release, "0.1.0", &current_exe)?.has_update);

        fs::write(
            release.join("update.json"),
            r#"{"version":"0.1.0","file":"yi-code-win.zip"}"#,
        )?;
        assert!(!check_local_dir(&release, "0.1.0", &current_exe)?.has_update);
        fs::remove_file(&current_cli)?;
        assert!(check_local_dir(&release, "0.1.0", &current_exe)?.has_update);

        fs::remove_file(payload.join("yi.exe"))?;
        pack()?;
        assert!(check_local_dir(&release, "0.1.0", &current_exe).is_err());
        assert!(stage_artifact(&artifact, tempfile::tempdir()?.path()).is_err());
        Ok(())
    }

    #[test]
    fn rejects_cli_with_only_a_dos_signature() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cli = temp.path().join("yi.exe");
        let mut fake = vec![0; MIN_PE_SIZE as usize];
        fake[..2].copy_from_slice(b"MZ");
        fs::write(&cli, fake)?;
        assert!(verify_windows_pe(&cli).is_err());
        Ok(())
    }

    #[test]
    fn apply_script_keeps_the_pair_consistent_on_copy_or_startup_failure() -> Result<()> {
        for (mode, expected_log, expected_launches) in [
            (
                "copy",
                "Relaunched the previous workbench",
                "old-app old-cli",
            ),
            (
                "backup",
                "Relaunched the previous workbench",
                "old-app old-cli",
            ),
            (
                "launch",
                "Test launch failure",
                "new-app new-cli\r\nold-app old-cli",
            ),
            (
                "exit",
                "exited during startup",
                "new-app new-cli\r\nold-app old-cli",
            ),
            ("ready", "confirmed startup", "new-app new-cli"),
        ] {
            let temp = tempfile::tempdir()?;
            let installed = temp.path().join("工作台 '安装'");
            let staged = temp.path().join("staged");
            fs::create_dir(&installed)?;
            fs::create_dir(&staged)?;
            let exe = installed.join("yi-code.exe");
            let cli = installed.join("yi.exe");
            fs::write(&exe, b"old-app")?;
            fs::write(&cli, b"old-cli")?;
            fs::write(staged.join("yi-code.exe"), b"new-app")?;
            fs::write(staged.join("yi.exe"), b"new-cli")?;

            let script = staged.join("apply-update.ps1");
            let log = temp.path().join("update.log");
            let launches = temp.path().join("launches.log");
            write_apply_script(&script, 1, &exe, &log)?;
            let mut cmd = crate::command::command(&powershell()?);
            cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", r#"
$ErrorActionPreference = 'Stop'
function Start-Process($FilePath, $WorkingDirectory, [switch]$PassThru, [switch]$NoNewWindow) {
    $app = [IO.File]::ReadAllText($FilePath)
    $cli = [IO.File]::ReadAllText((Join-Path $WorkingDirectory 'yi.exe'))
    [IO.File]::AppendAllText($env:TEST_LAUNCHES, "$app $cli`r`n")
    if (-not $PassThru) { return }
    $backup = Join-Path $WorkingDirectory '.yi-code-update'
    if ([IO.File]::ReadAllText((Join-Path $backup 'workbench.bak')) -ne 'old-app' -or
        [IO.File]::ReadAllText((Join-Path $backup 'cli.bak')) -ne 'old-cli') {
        throw 'The old files must remain available until startup is confirmed.'
    }
    if ($env:TEST_UPDATE_MODE -eq 'launch') { throw 'Test launch failure' }
    if ($env:TEST_UPDATE_MODE -eq 'ready') {
        [IO.File]::WriteAllText($env:YI_CODE_UPDATE_READY_FILE, '')
    }
    $process = [pscustomobject]@{ HasExited = ($env:TEST_UPDATE_MODE -eq 'exit') }
    Add-Member -InputObject $process -Name WaitForExit -MemberType ScriptMethod -Value { $this.HasExited }
    $process
}
$lock = $null
if ($env:TEST_UPDATE_MODE -eq 'copy') {
    $cli = Join-Path (Split-Path -LiteralPath $env:TEST_UPDATE_SCRIPT) 'yi.exe'
    $lock = [IO.File]::Open($cli, 'Open', 'Read', 'None')
} elseif ($env:TEST_UPDATE_MODE -eq 'backup') {
    $lock = [IO.File]::Open($env:TEST_UPDATE_CLI, 'Open', 'Read', 'Read')
}
try {
    & $env:TEST_UPDATE_SCRIPT
    exit $LASTEXITCODE
} finally {
    if ($lock) { $lock.Dispose() }
}
"#])
                .env("TEST_UPDATE_SCRIPT", &script)
                .env("TEST_UPDATE_CLI", &cli)
                .env("TEST_UPDATE_MODE", mode)
                .env("TEST_LAUNCHES", &launches);
            crate::command::run(&mut cmd, None, &[if mode == "ready" { 0 } else { 1 }])?;
            let log = fs::read_to_string(log)?;
            assert!(log.contains(expected_log), "{mode}: {log}");
            assert_eq!(
                fs::read_to_string(launches)?.trim_end(),
                expected_launches,
                "{mode}"
            );
            let (expected_exe, expected_cli) = if mode == "ready" {
                ("new-app", "new-cli")
            } else {
                ("old-app", "old-cli")
            };
            assert_eq!(fs::read_to_string(exe)?, expected_exe, "{mode}");
            assert_eq!(fs::read_to_string(cli)?, expected_cli, "{mode}");
            assert!(!installed.join(".yi-code-update").exists(), "{mode}");
        }
        Ok(())
    }

    #[test]
    fn spawn_update_script_actually_executes_powershell_file() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let marker = temp.path().join("ran.txt");
        let script = temp.path().join("test.ps1");
        let mut f = File::create(&script)?;
        f.write_all(&[0xEF, 0xBB, 0xBF])?;
        write!(
            f,
            "Set-Content -LiteralPath {} -Value 'ok' -Encoding UTF8\r\n",
            ps_quote(&marker)
        )?;
        f.sync_all()?;
        drop(f);

        let mut child = spawn_update_script(&script)?;
        let status = child.wait()?;
        assert!(status.success());
        assert_eq!(
            fs::read_to_string(&marker)?
                .trim_start_matches('\u{feff}')
                .trim(),
            "ok"
        );
        Ok(())
    }

    #[test]
    fn local_dir_fingerprint_tracks_artifact_changes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        assert_eq!(local_dir_fingerprint(temp.path()), None);

        let exe = temp.path().join("yi-code.exe");
        fs::write(&exe, b"first-build")?;
        let fp1 = local_dir_fingerprint(temp.path());
        assert!(fp1.is_some());

        fs::write(&exe, b"second-build-longer")?;
        let fp2 = local_dir_fingerprint(temp.path());
        assert!(fp2.is_some());
        assert_ne!(fp1, fp2);
        Ok(())
    }

    #[test]
    fn cleanup_stale_backup_dir_removes_leftover_cli_bak_and_preserves_unknown_files() -> Result<()>
    {
        let temp = tempfile::tempdir()?;
        let backup = temp.path().join(".yi-code-update");
        fs::create_dir(&backup)?;
        fs::write(backup.join("cli.bak"), b"stale-cli")?;
        fs::write(backup.join("workbench.bak"), b"stale-app")?;
        cleanup_stale_backup_dir(temp.path())?;
        assert!(!backup.exists());

        // Unknown files must never be silently deleted.
        fs::create_dir(&backup)?;
        fs::write(backup.join("user-note.txt"), b"keep")?;
        assert!(cleanup_stale_backup_dir(temp.path()).is_err());
        assert!(backup.join("user-note.txt").is_file());
        Ok(())
    }
}
