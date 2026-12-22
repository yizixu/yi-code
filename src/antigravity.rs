use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha512};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    ptr::{null_mut, slice_from_raw_parts},
};
use windows_sys::Win32::{
    Foundation::INVALID_HANDLE_VALUE,
    Security::{
        Cryptography::{CERT_NAME_ATTR_TYPE, CertGetNameStringW, szOID_ORGANIZATION_NAME},
        WinTrust::*,
    },
    Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_SHARE_READ},
    System::Com::CoTaskMemFree,
    UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath},
};

pub struct Installed {
    pub path: PathBuf,
    // Keep the verified file open without write/delete sharing through process creation.
    _file: File,
}

pub fn installed() -> Result<Installed> {
    local_app_data().and_then(|root| resolve(&root)).context(
        "无法启动官方 Antigravity CLI。请按 Google 官方下载页的 Windows CLI 说明安装或重装 https://antigravity.google/download",
    )
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    url: String,
    sha512: String,
}

fn manifest_url() -> Result<String> {
    let platform = match std::env::consts::ARCH {
        "x86_64" => "windows_amd64",
        "aarch64" => "windows_arm64",
        _ => anyhow::bail!("Antigravity CLI 不支持此处理器架构"),
    };
    Ok(format!(
        "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/{platform}.json"
    ))
}

fn fetch_manifest() -> Result<Manifest> {
    let url = manifest_url()?;
    let mut cmd = download_with_timeout("20")?;
    cmd.arg(url);
    serde_json::from_slice(&crate::command::run(&mut cmd, None, &[0])?)
        .context("无法解析 Antigravity CLI 版本清单")
}

pub fn latest_version() -> Result<String> {
    let manifest = fetch_manifest()?;
    let version = manifest.version.trim().trim_start_matches(['v', 'V']);
    ensure!(!version.is_empty(), "Antigravity CLI 清单缺少版本号");
    Ok(version.to_owned())
}

fn sha512_file(path: &Path) -> Result<String> {
    let mut hash = Sha512::new();
    std::io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn download_verified(bin: &Path, manifest: &Manifest) -> Result<tempfile::NamedTempFile> {
    let staged = tempfile::Builder::new().suffix(".exe").tempfile_in(bin)?;
    crate::command::run(
        download()?
            .arg("--output")
            .arg(staged.path())
            .arg("--")
            .arg(&manifest.url),
        None,
        &[0],
    )?;
    ensure!(
        sha512_file(staged.path())?.eq_ignore_ascii_case(&manifest.sha512),
        "Antigravity CLI 校验和不匹配"
    );
    verify_signature(staged.path(), staged.as_file())?;
    Ok(staged)
}

fn replace_file_with_retry(mut staged: tempfile::NamedTempFile, target: &Path) -> Result<()> {
    for attempt in 0..5 {
        match staged.persist(target) {
            Ok(_) => return Ok(()),
            Err(err) if attempt < 4 => {
                staged = err.file;
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Err(err) => {
                return Err(err.error)
                    .context("无法更新 Antigravity CLI，可关闭正在使用它的程序后重试");
            }
        }
    }
    unreachable!()
}

pub fn install() -> Result<()> {
    let manifest = fetch_manifest()?;
    let bin = installation_dir(&local_app_data()?, true)?;
    let staged = download_verified(&bin, &manifest)?;
    staged.persist_noclobber(bin.join("agy.exe"))?;
    Ok(())
}

pub fn update() -> Result<()> {
    let manifest = fetch_manifest()?;
    let bin = installation_dir(&local_app_data()?, true)?;
    let target = bin.join("agy.exe");
    if let Ok(verified) = installed() {
        let already_latest = sha512_file(&verified.path)
            .is_ok_and(|digest| digest.eq_ignore_ascii_case(&manifest.sha512));
        drop(verified);
        if already_latest {
            return Ok(());
        }
    }
    let staged = download_verified(&bin, &manifest)?;
    replace_file_with_retry(staged, &target)
}

pub fn uninstall() -> Result<()> {
    let verified = installed()?;
    let path = verified.path.clone();
    drop(verified);
    fs::remove_file(path).context("无法移除 Antigravity CLI，可关闭正在使用它的程序后重试")
}

fn download() -> Result<std::process::Command> {
    download_with_timeout("900")
}

fn download_with_timeout(max_time_secs: &str) -> Result<std::process::Command> {
    let system = std::env::var_os("SystemRoot").context("无法定位 Windows 系统目录")?;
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
        max_time_secs,
        "--fail",
        "--silent",
        "--show-error",
        "--location",
    ]);
    Ok(command)
}

fn local_app_data() -> Result<PathBuf> {
    let mut path = null_mut();
    // The shell allocates a NUL-terminated UTF-16 path for the current user.
    let result = unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, null_mut(), &mut path) };
    let directory = if result == 0 && !path.is_null() {
        let len = (0..).take_while(|&i| unsafe { *path.add(i) } != 0).count();
        let wide = unsafe { &*slice_from_raw_parts(path, len) };
        Some(PathBuf::from(OsString::from_wide(wide)))
    } else {
        None
    };
    unsafe { CoTaskMemFree(path.cast()) };
    directory.with_context(|| format!("无法定位 Windows LocalAppData（0x{:08X}）", result as u32))
}

fn installation_dir(root: &Path, create: bool) -> Result<PathBuf> {
    ensure!(root.is_absolute(), "Windows LocalAppData 必须是绝对路径");
    let mut path = root.to_path_buf();
    for component in ["agy", "bin"] {
        path.push(component);
        if create && !path.try_exists()? {
            fs::create_dir(&path)?;
        }
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "官方安装目录无效 {}",
            path.display()
        );
    }
    Ok(path)
}

fn resolve(root: &Path) -> Result<Installed> {
    let path = installation_dir(root, false)?.join("agy.exe");
    let metadata = fs::symlink_metadata(&path)
        .with_context(|| format!("无法找到或读取 {}", path.display()))?;
    ensure!(
        metadata.is_file() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "官方安装路径无效 {}",
        path.display()
    );
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&path)
        .with_context(|| format!("无法打开 {}", path.display()))?;
    verify_signature(&path, &file)
        .with_context(|| format!("官方 CLI 身份校验失败 {}", path.display()))?;
    Ok(Installed { path, _file: file })
}

fn verify_signature(path: &Path, file: &File) -> Result<()> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut subject = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: wide.as_ptr(),
        hFile: file.as_raw_handle(),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 {
            pFile: &mut subject,
        },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // The signer belongs to the verified state and must be read before closing it.
    let status = unsafe {
        WinVerifyTrust(
            INVALID_HANDLE_VALUE,
            &mut action,
            (&mut data as *mut WINTRUST_DATA).cast(),
        )
    };
    let google = status == 0 && google_signer(data.hWVTStateData);
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe {
        WinVerifyTrust(
            INVALID_HANDLE_VALUE,
            &mut action,
            (&mut data as *mut WINTRUST_DATA).cast(),
        )
    };
    ensure!(
        status == 0,
        "Authenticode 验证失败（0x{:08X}）",
        status as u32
    );
    ensure!(google, "Authenticode 签名发布者必须是 Google LLC");
    Ok(())
}

fn google_signer(state: windows_sys::Win32::Foundation::HANDLE) -> bool {
    unsafe {
        let provider = WTHelperProvDataFromStateData(state);
        if provider.is_null() {
            return false;
        }
        let signer = WTHelperGetProvSignerFromChain(provider, 0, 0, 0);
        if signer.is_null() {
            return false;
        }
        let Some(cert) = WTHelperGetProvCertFromChain(signer, 0).as_ref() else {
            return false;
        };
        if cert.pCert.is_null() {
            return false;
        }
        let mut name = [0; 32];
        let len = CertGetNameStringW(
            cert.pCert,
            CERT_NAME_ATTR_TYPE,
            0,
            szOID_ORGANIZATION_NAME.cast(),
            name.as_mut_ptr(),
            name.len() as u32,
        );
        name.get(..len as usize).is_some_and(|name| {
            name.iter()
                .copied()
                .eq("Google LLC".encode_utf16().chain([0]))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_an_installed_and_signed_executable() {
        let root = tempfile::tempdir().unwrap();
        assert!(resolve(root.path()).is_err());
        let bin = root.path().join("agy").join("bin");
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("agy.exe");
        fs::write(exe, b"unsigned placeholder").unwrap();
        let error = resolve(root.path()).err().unwrap();
        assert!(format!("{error:#}").contains("Authenticode"));
    }
}
