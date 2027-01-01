use super::{UpdateArtifact, UpdateChannel, UpdateInfo, compare_versions, verify_sha256};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::Deserialize;
use std::{cmp::Ordering, path::Path, process::Command};
use url::Url;
use yi_session::{i18n::t, tf};

#[derive(Deserialize)]
struct SignedRelease {
    payload: String,
    signature: String,
}

#[derive(Deserialize)]
struct Release {
    version: String,
    published_at: String,
    notes: String,
    file: String,
    sha256: String,
    size: u64,
}

fn curl() -> Result<Command> {
    #[cfg(target_os = "macos")]
    let mut command = crate::command::command(Path::new("/usr/bin/curl"));
    #[cfg(windows)]
    let mut command = {
        let system = std::env::var_os("SystemRoot").context(t(
            "Unable to locate Windows system directory",
            "无法定位 Windows 系统目录",
        ))?;
        crate::command::command(&Path::new(&system).join("System32/curl.exe"))
    };
    command.args([
        "--disable",
        "--globoff",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--connect-timeout",
        "15",
        "--fail",
        "--silent",
        "--show-error",
        "--location",
    ]);
    Ok(command)
}

fn manifest_url(site: &str, channel: UpdateChannel) -> Result<String> {
    let url = Url::parse(site)?;
    ensure!(
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        t(
            "Update URL must be an HTTPS directory",
            "更新地址必须是 HTTPS 目录"
        )
    );
    let prefix = match channel {
        UpdateChannel::Stable => "",
        UpdateChannel::Beta => "beta-",
        UpdateChannel::Local | UpdateChannel::Unavailable => {
            anyhow::bail!(t(
                "Please select an online update channel",
                "请选择在线更新渠道"
            ))
        }
    };
    let name = if cfg!(windows) {
        "update.json"
    } else {
        "mac.json"
    };
    Ok(format!("{site}/{prefix}{name}"))
}

const DEFAULT_SITE_URL: &str = "https://download.yicode.dev";
const DEFAULT_SITE_KEY: &str = "zRMHb8+Z+iSFvMJEj4cfJuQDY0KZqLF4qwziO09855s=";

fn resolve_release_source<'a>(
    site: Option<&'a str>,
    key: Option<&'a str>,
) -> Result<(&'a str, &'a str)> {
    match (site, key) {
        (None, None) => Ok((DEFAULT_SITE_URL, DEFAULT_SITE_KEY)),
        (Some(site), Some(key)) => Ok((site.trim_end_matches('/'), key)),
        (Some(_), None) => anyhow::bail!(t(
            "This build has no release public key configured",
            "此构建未配置发布公钥",
        )),
        (None, Some(_)) => anyhow::bail!(t(
            "This build has no online update URL configured",
            "此构建未配置在线更新地址",
        )),
    }
}

pub(super) fn check(channel: UpdateChannel, current: &str) -> Result<UpdateInfo> {
    let (site, key) = resolve_release_source(
        option_env!("YI_CODE_SITE_URL"),
        option_env!("YI_CODE_SITE_KEY"),
    )?;
    let mut cmd = curl()?;
    cmd.args(["--max-time", "20", "--max-filesize", "65536", "--"])
        .arg(manifest_url(site, channel)?);
    let raw = crate::command::run(&mut cmd, None, &[0])
        .context(t("Failed to fetch update manifest", "无法获取更新清单"))?;
    parse_release(&raw, &BASE64.decode(key)?, site, channel, current)
}

fn parse_release(
    raw: &[u8],
    key: &[u8],
    site: &str,
    channel: UpdateChannel,
    current: &str,
) -> Result<UpdateInfo> {
    ensure!(
        raw.len() <= 65536,
        t("Update manifest exceeds 64 KiB", "更新清单超过 64 KiB")
    );
    let signed: SignedRelease =
        serde_json::from_slice(raw).context(t("Invalid update manifest", "更新清单无效"))?;
    UnparsedPublicKey::new(&ED25519, key)
        .verify(signed.payload.as_bytes(), &BASE64.decode(signed.signature)?)
        .map_err(|_| {
            anyhow::anyhow!(t(
                "Update manifest signature verification failed",
                "更新清单签名校验失败",
            ))
        })?;
    let release: Release = serde_json::from_str(&signed.payload)?;
    let version = release.version;
    let pattern = regex::Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+(-beta\.[0-9]+)?$")?;
    ensure!(
        pattern.is_match(&version),
        t("Invalid update version number", "更新版本号无效")
    );
    ensure!(
        channel == UpdateChannel::Beta || !version.contains('-'),
        t(
            "Stable channel rejects prerelease builds",
            "稳定渠道拒绝测试版"
        )
    );
    let package = if cfg!(windows) {
        "windows-x64.zip"
    } else {
        "macos-intel.dmg"
    };
    ensure!(
        release.file == format!("yi-code-{version}-{package}"),
        t(
            "Update package does not match platform or version",
            "更新包与平台或版本不匹配",
        )
    );
    ensure!(
        release.size > 0
            && release.sha256.len() == 64
            && release.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
        t(
            "Invalid update package size or digest",
            "更新包大小或摘要无效",
        )
    );
    let has_update = compare_versions(&version, current) == Ordering::Greater;
    Ok(UpdateInfo {
        channel,
        current_version: current.into(),
        latest_version: version.clone(),
        published_at: Some(super::format_timestamp_str(&release.published_at)),
        notes: Some(release.notes),
        source_label: site.into(),
        release_url: Some(format!("{site}/index.html#release")),
        has_update,
        detail: if has_update {
            tf!("New version v{version} available", "发现新版本 v{version}")
        } else {
            tf!(
                "Up to date ({} channel v{version})",
                "当前已是最新（{}渠道 v{version}）",
                channel.label()
            )
        },
        artifact: has_update.then(|| UpdateArtifact::SignedPackage {
            url: format!("{site}/{}", release.file),
            sha256: release.sha256,
            size: release.size,
        }),
    })
}

pub(super) fn download(url: &str, sha256: &str, size: u64, dest: &Path) -> Result<()> {
    let mut cmd = curl()?;
    cmd.args(["--max-time", "600", "--max-filesize"])
        .arg(size.to_string())
        .arg("--output")
        .arg(dest)
        .arg("--")
        .arg(url);
    crate::command::run(&mut cmd, None, &[0])
        .context(t("Failed to download update package", "下载更新包失败"))?;
    ensure!(
        dest.metadata()?.len() == size,
        t(
            "Downloaded update package size does not match manifest",
            "更新包大小与清单不符",
        )
    );
    verify_sha256(dest, sha256)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use serde_json::json;

    const SITE: &str = "https://storage.googleapis.com/example/releases";

    #[test]
    fn requires_https_and_preserves_the_release_directory() -> Result<()> {
        let name = if cfg!(windows) {
            "update.json"
        } else {
            "mac.json"
        };
        assert_eq!(
            manifest_url(SITE, UpdateChannel::Stable)?,
            format!("{SITE}/{name}")
        );
        assert_eq!(
            manifest_url(SITE, UpdateChannel::Beta)?,
            format!("{SITE}/beta-{name}")
        );
        for site in [
            "http://example.org",
            "https://user@example.org",
            "https://example.org/?q",
        ] {
            assert!(manifest_url(site, UpdateChannel::Stable).is_err());
        }
        Ok(())
    }

    #[test]
    fn verifies_signature_channel_platform_and_version() -> Result<()> {
        let key = Ed25519KeyPair::from_seed_unchecked(&[5; 32]).unwrap();
        let sign = |version: &str, file: &str| {
            let payload = json!({
                "version": version, "file": file, "size": 42, "sha256": "f".repeat(64),
                "notes": "测试", "published_at": "2026-12-27T01:00:00Z"
            })
            .to_string();
            let signature = BASE64.encode(key.sign(payload.as_bytes()));
            json!({"payload": payload, "signature": signature})
                .to_string()
                .into_bytes()
        };
        let suffix = if cfg!(windows) {
            "windows-x64.zip"
        } else {
            "macos-intel.dmg"
        };
        let file = format!("yi-code-1.2.3-beta.2-{suffix}");
        let raw = sign("1.2.3-beta.2", &file);
        let check = |raw: &[u8], channel| {
            parse_release(raw, key.public_key().as_ref(), SITE, channel, "1.2.2")
        };
        let update = check(&raw, UpdateChannel::Beta)?;
        let Some(UpdateArtifact::SignedPackage { url, .. }) = update.artifact else {
            panic!("缺少更新包")
        };
        assert_eq!(url, format!("{SITE}/{file}"));
        assert!(check(&raw, UpdateChannel::Stable).is_err());
        assert!(check(&sign("1.2.3", "../other.zip"), UpdateChannel::Stable).is_err());
        assert!(parse_release(&raw, &[0; 32], SITE, UpdateChannel::Beta, "1.2.2").is_err());
        let stable = sign("1.2.3", &format!("yi-code-1.2.3-{suffix}"));
        assert!(check(&stable, UpdateChannel::Beta)?.has_update);
        let same = parse_release(
            &stable,
            key.public_key().as_ref(),
            SITE,
            UpdateChannel::Stable,
            "1.2.3",
        )?;
        assert!(!same.has_update && same.artifact.is_none());
        Ok(())
    }

    #[test]
    fn defaults_to_official_release_source_and_requires_paired_overrides() -> Result<()> {
        let (site, key) = resolve_release_source(None, None)?;
        assert_eq!(site, DEFAULT_SITE_URL);
        assert_eq!(key, DEFAULT_SITE_KEY);
        assert_eq!(BASE64.decode(key)?.len(), 32);
        assert!(manifest_url(site, UpdateChannel::Stable).is_ok());
        assert!(manifest_url(site, UpdateChannel::Beta).is_ok());

        let (custom_site, custom_key) =
            resolve_release_source(Some("https://example.org/releases/"), Some("abc"))?;
        assert_eq!(custom_site, "https://example.org/releases");
        assert_eq!(custom_key, "abc");

        assert!(resolve_release_source(Some("https://example.org"), None).is_err());
        assert!(resolve_release_source(None, Some("abc")).is_err());
        Ok(())
    }
}
