use crate::providers::{self, Identity, QuotaGroup, Status};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs,
    io::Write,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    slice,
};
use uuid::Uuid;
use windows_sys::Win32::{
    Foundation::{ERROR_NOT_FOUND, GetLastError},
    Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
        CredReadW, CredWriteW,
    },
};
use yi_session::{i18n::t, tf};

const POOL_FILE_NAME: &str = "antigravity_accounts.json";
const POOL_SCHEMA_VERSION: u32 = 1;
pub const AGY_CREDENTIAL_TARGET: &str = "gemini:antigravity-unified";
const VAULT_TARGET_PREFIX: &str = "yi-code:antigravity:account:";

fn default_schema_version() -> u32 {
    POOL_SCHEMA_VERSION
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AntigravityAccount {
    pub id: Uuid,
    pub email: String,
    pub added_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_updated_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<QuotaGroup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AccountPool {
    #[serde(default = "default_schema_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_id: Option<Uuid>,
    #[serde(default)]
    pub accounts: Vec<AntigravityAccount>,
}

impl Default for AccountPool {
    fn default() -> Self {
        Self {
            version: POOL_SCHEMA_VERSION,
            active_id: None,
            accounts: Vec::new(),
        }
    }
}

impl AccountPool {
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join(POOL_FILE_NAME)
    }

    pub fn load(data_dir: &Path) -> Result<Self> {
        let path = Self::path(data_dir);
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let mut pool: Self = crate::command::read_json(&path).context(t(
            "Failed to read Antigravity account list",
            "无法读取 Antigravity 账号列表",
        ))?;
        if let Some(active) = pool.active_id
            && !pool.accounts.iter().any(|acc| acc.id == active)
        {
            pool.active_id = None;
        }
        Ok(pool)
    }

    pub fn save(&self, data_dir: &Path) -> Result<()> {
        fs::create_dir_all(data_dir)?;
        let path = Self::path(data_dir);
        let mut file = tempfile::NamedTempFile::new_in(data_dir)?;
        serde_json::to_writer_pretty(file.as_file_mut(), self)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist(&path).context(t(
            "Failed to save Antigravity account list",
            "无法保存 Antigravity 账号列表",
        ))?;
        Ok(())
    }

    pub fn find_by_id(&self, id: Uuid) -> Option<&AntigravityAccount> {
        self.accounts.iter().find(|acc| acc.id == id)
    }

    pub fn find_by_id_mut(&mut self, id: Uuid) -> Option<&mut AntigravityAccount> {
        self.accounts.iter_mut().find(|acc| acc.id == id)
    }

    pub fn find_by_email(&self, email: &str) -> Option<&AntigravityAccount> {
        let target = email.trim();
        self.accounts
            .iter()
            .find(|acc| acc.email.eq_ignore_ascii_case(target))
    }

    pub fn find_by_email_mut(&mut self, email: &str) -> Option<&mut AntigravityAccount> {
        let target = email.trim();
        self.accounts
            .iter_mut()
            .find(|acc| acc.email.eq_ignore_ascii_case(target))
    }

    pub fn active_account(&self) -> Option<&AntigravityAccount> {
        self.active_id.and_then(|id| self.find_by_id(id))
    }
}

pub fn vault_target(account_id: Uuid) -> String {
    format!("{VAULT_TARGET_PREFIX}{account_id}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredCredential {
    pub user_name: Option<String>,
    pub comment: Option<String>,
    pub blob: Vec<u8>,
    pub persist: u32,
}

pub trait CredentialVault {
    fn read(&self, target: &str) -> Result<Option<StoredCredential>>;
    fn write(&self, target: &str, credential: &StoredCredential) -> Result<()>;
    fn delete(&self, target: &str) -> Result<()>;
}

pub struct WindowsCredentialVault;

fn to_wide_null(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().chain([0]).collect()
}

unsafe fn wide_ptr_to_string(ptr: *const u16) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    while unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    let slice = unsafe { slice::from_raw_parts(ptr, len) };
    let text = String::from_utf16_lossy(slice);
    (!text.is_empty()).then_some(text)
}

impl CredentialVault for WindowsCredentialVault {
    fn read(&self, target: &str) -> Result<Option<StoredCredential>> {
        let wide_target = to_wide_null(target);
        let mut raw: *mut CREDENTIALW = null_mut();
        let ok = unsafe { CredReadW(wide_target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut raw) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                return Ok(None);
            }
            bail!(tf!(
                "Failed to read Windows credential ({target}, error code {err})",
                "读取 Windows 凭据失败（{target}，错误码 {err}）"
            ));
        }
        if raw.is_null() {
            return Ok(None);
        }
        let result = unsafe {
            let cred = &*raw;
            let blob = if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
                Vec::new()
            } else {
                slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize)
                    .to_vec()
            };
            StoredCredential {
                user_name: wide_ptr_to_string(cred.UserName),
                comment: wide_ptr_to_string(cred.Comment),
                blob,
                persist: if cred.Persist == 0 {
                    CRED_PERSIST_LOCAL_MACHINE
                } else {
                    cred.Persist
                },
            }
        };
        unsafe { CredFree(raw.cast()) };
        Ok(Some(result))
    }

    fn write(&self, target: &str, credential: &StoredCredential) -> Result<()> {
        let mut wide_target = to_wide_null(target);
        let mut wide_user = credential.user_name.as_deref().map(to_wide_null);
        let mut wide_comment = credential.comment.as_deref().map(to_wide_null);
        let mut blob = credential.blob.clone();
        let cred = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: wide_target.as_mut_ptr(),
            Comment: wide_comment
                .as_mut()
                .map_or(null_mut(), |buf| buf.as_mut_ptr()),
            LastWritten: windows_sys::Win32::Foundation::FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            },
            CredentialBlobSize: u32::try_from(blob.len())
                .context(t("Credential payload is too large", "凭据内容过大"))?,
            CredentialBlob: if blob.is_empty() {
                null_mut()
            } else {
                blob.as_mut_ptr()
            },
            Persist: if credential.persist == 0 {
                CRED_PERSIST_LOCAL_MACHINE
            } else {
                credential.persist
            },
            AttributeCount: 0,
            Attributes: null_mut(),
            TargetAlias: null_mut(),
            UserName: wide_user
                .as_mut()
                .map_or(null_mut(), |buf| buf.as_mut_ptr()),
        };
        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            bail!(tf!(
                "Failed to write Windows credential ({target}, error code {err})",
                "写入 Windows 凭据失败（{target}，错误码 {err}）"
            ));
        }
        let _ = null::<u16>();
        Ok(())
    }

    fn delete(&self, target: &str) -> Result<()> {
        let wide_target = to_wide_null(target);
        let ok = unsafe { CredDeleteW(wide_target.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err != ERROR_NOT_FOUND {
                bail!(tf!(
                    "Failed to delete Windows credential ({target}, error code {err})",
                    "删除 Windows 凭据失败（{target}，错误码 {err}）"
                ));
            }
        }
        Ok(())
    }
}

pub fn default_session_marker_path() -> Result<PathBuf> {
    let home = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .context(t(
            "Unable to locate user directory USERPROFILE",
            "无法定位用户目录 USERPROFILE",
        ))?;
    Ok(home.join(".gemini").join("antigravity-unified-session"))
}

fn ensure_session_marker(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if !path.try_exists()? {
        fs::File::create(path)?;
    }
    Ok(())
}

fn remove_session_marker(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).context(t(
            "Failed to remove Antigravity session marker file",
            "无法移除 Antigravity 会话标记文件",
        )),
    }
}

pub fn status_email(status: &Status) -> Option<&str> {
    match status.identity.as_ref()? {
        Identity::Email(email) => {
            let trimmed = email.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        }
        _ => None,
    }
}

/// Syncs the currently signed-in Antigravity CLI account into the local list and vault.
/// Returns `true` if metadata changed and should be saved.
pub fn sync_active_from_status(
    pool: &mut AccountPool,
    vault: &dyn CredentialVault,
    status: &Status,
    now: DateTime<Utc>,
) -> Result<bool> {
    if status.signed_in == Some(false) {
        if pool.active_id.take().is_some() {
            return Ok(true);
        }
        return Ok(false);
    }
    if status.signed_in != Some(true) {
        return Ok(false);
    }
    let Some(email) = status_email(status) else {
        return Ok(false);
    };
    let active_cred = vault.read(AGY_CREDENTIAL_TARGET)?;
    let mut changed = false;

    let account_id = if let Some(existing) = pool.find_by_email_mut(email) {
        if !status.groups.is_empty() {
            if existing.groups != status.groups {
                existing.groups = status.groups.clone();
            }
            existing.quota_updated_at = Some(now);
            changed = true;
        }
        if existing.last_error.take().is_some() {
            changed = true;
        }
        existing.id
    } else if active_cred.is_some() {
        let id = Uuid::new_v4();
        pool.accounts.push(AntigravityAccount {
            id,
            email: email.to_owned(),
            added_at: now,
            last_used_at: Some(now),
            quota_updated_at: (!status.groups.is_empty()).then_some(now),
            groups: status.groups.clone(),
            last_error: None,
        });
        changed = true;
        id
    } else {
        return Ok(false);
    };

    if let Some(cred) = active_cred {
        vault.write(&vault_target(account_id), &cred)?;
    }

    if pool.active_id != Some(account_id) {
        pool.active_id = Some(account_id);
        changed = true;
    }
    Ok(changed)
}

#[derive(Clone, Debug)]
struct ActiveSlotBackup {
    credential: Option<StoredCredential>,
    had_marker: bool,
}

impl ActiveSlotBackup {
    fn capture(vault: &dyn CredentialVault, marker_path: &Path) -> Result<Self> {
        Ok(Self {
            credential: vault.read(AGY_CREDENTIAL_TARGET)?,
            had_marker: marker_path.try_exists().unwrap_or(false),
        })
    }

    fn restore(&self, vault: &dyn CredentialVault, marker_path: &Path) -> Result<()> {
        match &self.credential {
            Some(cred) => vault.write(AGY_CREDENTIAL_TARGET, cred)?,
            None => vault.delete(AGY_CREDENTIAL_TARGET)?,
        }
        if self.had_marker {
            ensure_session_marker(marker_path)?;
        } else {
            remove_session_marker(marker_path)?;
        }
        Ok(())
    }
}

fn sync_current_credential_back_to_pool(
    pool: &AccountPool,
    vault: &dyn CredentialVault,
    current_email: Option<&str>,
    backup: &ActiveSlotBackup,
) -> Result<()> {
    let Some(cred) = backup.credential.as_ref() else {
        return Ok(());
    };
    let target_id = current_email
        .and_then(|email| pool.find_by_email(email).map(|acc| acc.id))
        .or(pool.active_id);
    if let Some(id) = target_id {
        vault.write(&vault_target(id), cred)?;
    }
    Ok(())
}

pub struct AddAccountOutcome {
    pub pool: AccountPool,
    pub status: Status,
    pub email: String,
    pub updated_existing: bool,
}

pub fn add_account_with(
    data_dir: &Path,
    vault: &dyn CredentialVault,
    marker_path: &Path,
    current_status: Option<&Status>,
    run_login: impl FnOnce() -> Result<()>,
    probe_status: impl Fn() -> Status,
    now: DateTime<Utc>,
) -> Result<AddAccountOutcome> {
    let mut pool = AccountPool::load(data_dir)?;
    let backup = ActiveSlotBackup::capture(vault, marker_path)?;

    // Preserve currently active account into the local list before clearing the active slot.
    if let Some(status) = current_status {
        let _ = sync_active_from_status(&mut pool, vault, status, now)?;
        pool.save(data_dir)?;
    } else if let Some(email) = pool.active_account().map(|acc| acc.email.clone()) {
        sync_current_credential_back_to_pool(&pool, vault, Some(&email), &backup)?;
    }

    // Clear ONLY local active credential & marker (never call `agy logout` which could revoke tokens).
    vault.delete(AGY_CREDENTIAL_TARGET)?;
    remove_session_marker(marker_path)?;

    let login_result = run_login();
    let new_status = match login_result {
        Ok(()) => probe_status(),
        Err(err) => {
            let _ = backup.restore(vault, marker_path);
            return Err(err);
        }
    };

    let Some(email) = (new_status.signed_in == Some(true))
        .then(|| status_email(&new_status))
        .flatten()
        .map(str::to_owned)
    else {
        let _ = backup.restore(vault, marker_path);
        bail!(t(
            "No new Antigravity account detected; previous session restored",
            "未检测到新的 Antigravity 登录账号，已恢复原账号会话",
        ));
    };

    let Some(new_cred) = vault.read(AGY_CREDENTIAL_TARGET)? else {
        let _ = backup.restore(vault, marker_path);
        bail!(t(
            "New login credential not found in Windows Credential Manager; previous session restored",
            "未在 Windows 凭据管理器中读取到新登录凭据，已恢复原账号会话",
        ));
    };

    let updated_existing = pool.find_by_email(&email).is_some();
    let account_id = if let Some(existing) = pool.find_by_email_mut(&email) {
        existing.email = email.clone();
        existing.last_used_at = Some(now);
        existing.last_error = None;
        if !new_status.groups.is_empty() {
            existing.groups = new_status.groups.clone();
            existing.quota_updated_at = Some(now);
        }
        existing.id
    } else {
        let id = Uuid::new_v4();
        pool.accounts.push(AntigravityAccount {
            id,
            email: email.clone(),
            added_at: now,
            last_used_at: Some(now),
            quota_updated_at: (!new_status.groups.is_empty()).then_some(now),
            groups: new_status.groups.clone(),
            last_error: None,
        });
        id
    };

    vault.write(&vault_target(account_id), &new_cred)?;
    ensure_session_marker(marker_path)?;
    pool.active_id = Some(account_id);
    pool.save(data_dir)?;

    Ok(AddAccountOutcome {
        pool,
        status: new_status,
        email,
        updated_existing,
    })
}

pub struct SwitchAccountOutcome {
    pub pool: AccountPool,
    pub status: Status,
    pub email: String,
}

pub fn switch_to_account_with(
    data_dir: &Path,
    vault: &dyn CredentialVault,
    marker_path: &Path,
    target_id: Uuid,
    current_email: Option<&str>,
    probe_status: impl Fn() -> Status,
    now: DateTime<Utc>,
) -> Result<SwitchAccountOutcome> {
    let mut pool = AccountPool::load(data_dir)?;
    let target_email = pool
        .find_by_id(target_id)
        .map(|acc| acc.email.clone())
        .context(t("Target account not found", "目标账号不存在"))?;

    let Some(target_cred) = vault.read(&vault_target(target_id))? else {
        if let Some(acc) = pool.find_by_id_mut(target_id) {
            acc.last_error = Some(
                t(
                    "Local credentials missing; please add and sign in again",
                    "本地凭据缺失，请重新添加登录",
                )
                .into(),
            );
        }
        let _ = pool.save(data_dir);
        bail!(tf!(
            "Local credentials for {target_email} are missing. Click \"Add Account\" to sign in again",
            "账号 {target_email} 的本地凭据已缺失，请点击「添加账号」重新登录"
        ));
    };

    let backup = ActiveSlotBackup::capture(vault, marker_path)?;
    sync_current_credential_back_to_pool(&pool, vault, current_email, &backup)?;

    vault.write(AGY_CREDENTIAL_TARGET, &target_cred)?;
    ensure_session_marker(marker_path)?;

    let next_status = probe_status();
    if next_status.signed_in == Some(false) {
        let _ = backup.restore(vault, marker_path);
        if let Some(acc) = pool.find_by_id_mut(target_id) {
            acc.last_error = Some(
                t(
                    "Login credentials expired; please sign in again",
                    "登录凭据已失效，请重新登录",
                )
                .into(),
            );
        }
        let _ = pool.save(data_dir);
        bail!(tf!(
            "Credentials for {target_email} have expired; previous account restored. Please sign in again",
            "账号 {target_email} 的凭据已失效，已恢复原账号，请重新登录该账号"
        ));
    }

    // Re-snapshot credential in case `agy usage` refreshed the access token.
    if let Ok(Some(refreshed)) = vault.read(AGY_CREDENTIAL_TARGET) {
        let _ = vault.write(&vault_target(target_id), &refreshed);
    }

    let resolved_email = status_email(&next_status)
        .map(str::to_owned)
        .unwrap_or(target_email);

    if let Some(acc) = pool.find_by_id_mut(target_id) {
        acc.email = resolved_email.clone();
        acc.last_used_at = Some(now);
        acc.last_error = None;
        if !next_status.groups.is_empty() {
            acc.groups = next_status.groups.clone();
            acc.quota_updated_at = Some(now);
        }
    }
    pool.active_id = Some(target_id);
    pool.save(data_dir)?;

    Ok(SwitchAccountOutcome {
        pool,
        status: next_status,
        email: resolved_email,
    })
}

pub fn remove_account_with(
    data_dir: &Path,
    vault: &dyn CredentialVault,
    target_id: Uuid,
) -> Result<AccountPool> {
    let mut pool = AccountPool::load(data_dir)?;
    let before = pool.accounts.len();
    pool.accounts.retain(|acc| acc.id != target_id);
    ensure!(
        pool.accounts.len() != before,
        t("Account to remove not found", "未找到要移除的账号")
    );
    if pool.active_id == Some(target_id) {
        pool.active_id = None;
    }
    vault.delete(&vault_target(target_id))?;
    pool.save(data_dir)?;
    Ok(pool)
}

// Production convenience wrappers using WindowsCredentialVault & real `agy` CLI.

pub fn sync_active_default(data_dir: &Path, status: &Status) -> Result<AccountPool> {
    let mut pool = AccountPool::load(data_dir)?;
    let vault = WindowsCredentialVault;
    if sync_active_from_status(&mut pool, &vault, status, Utc::now())? {
        pool.save(data_dir)?;
    }
    Ok(pool)
}

pub fn add_account_default(
    data_dir: &Path,
    current_status: Option<&Status>,
) -> Result<AddAccountOutcome> {
    providers::invalidate_probe_cache(crate::agent::Agent::AntigravityChat);
    yi_engine::acp::mux::shutdown(data_dir);
    let vault = WindowsCredentialVault;
    let marker = default_session_marker_path()?;
    add_account_with(
        data_dir,
        &vault,
        &marker,
        current_status,
        || {
            providers::perform(
                crate::agent::Agent::AntigravityChat,
                providers::Action::Login,
            )
        },
        || providers::status(crate::agent::Agent::AntigravityChat),
        Utc::now(),
    )
}

pub fn switch_to_account_default(
    data_dir: &Path,
    target_id: Uuid,
    current_email: Option<&str>,
) -> Result<SwitchAccountOutcome> {
    providers::invalidate_probe_cache(crate::agent::Agent::AntigravityChat);
    yi_engine::acp::mux::shutdown(data_dir);
    let vault = WindowsCredentialVault;
    let marker = default_session_marker_path()?;
    switch_to_account_with(
        data_dir,
        &vault,
        &marker,
        target_id,
        current_email,
        || providers::status(crate::agent::Agent::AntigravityChat),
        Utc::now(),
    )
}

pub fn remove_account_default(data_dir: &Path, target_id: Uuid) -> Result<AccountPool> {
    providers::invalidate_probe_cache(crate::agent::Agent::AntigravityChat);
    let vault = WindowsCredentialVault;
    remove_account_with(data_dir, &vault, target_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{Installation, Quota};
    use chrono::Duration as ChronoDuration;
    use std::{collections::BTreeMap, sync::Mutex};

    #[derive(Default)]
    struct MemoryVault {
        entries: Mutex<BTreeMap<String, StoredCredential>>,
    }

    impl MemoryVault {
        fn insert(&self, target: &str, token: &[u8]) {
            self.entries.lock().unwrap().insert(
                target.to_owned(),
                StoredCredential {
                    user_name: Some("antigravity".into()),
                    comment: None,
                    blob: token.to_vec(),
                    persist: CRED_PERSIST_LOCAL_MACHINE,
                },
            );
        }

        fn blob(&self, target: &str) -> Option<Vec<u8>> {
            self.entries
                .lock()
                .unwrap()
                .get(target)
                .map(|cred| cred.blob.clone())
        }
    }

    impl CredentialVault for MemoryVault {
        fn read(&self, target: &str) -> Result<Option<StoredCredential>> {
            Ok(self.entries.lock().unwrap().get(target).cloned())
        }

        fn write(&self, target: &str, credential: &StoredCredential) -> Result<()> {
            self.entries
                .lock()
                .unwrap()
                .insert(target.to_owned(), credential.clone());
            Ok(())
        }

        fn delete(&self, target: &str) -> Result<()> {
            self.entries.lock().unwrap().remove(target);
            Ok(())
        }
    }

    fn make_status(email: &str, gemini_5h: f32, gemini_wk: f32, claude_5h: f32) -> Status {
        Status {
            installation: Installation::Managed,
            version: Some("1.6.2".into()),
            signed_in: Some(true),
            identity: Some(Identity::Email(email.into())),
            plan: None,
            groups: vec![
                QuotaGroup {
                    name: "Gemini".into(),
                    windows: vec![
                        Quota {
                            label: "5 小时".into(),
                            remaining: gemini_5h,
                            resets_at: None,
                        },
                        Quota {
                            label: "每周".into(),
                            remaining: gemini_wk,
                            resets_at: None,
                        },
                    ],
                },
                QuotaGroup {
                    name: "Claude / GPT".into(),
                    windows: vec![Quota {
                        label: "5 小时".into(),
                        remaining: claude_5h,
                        resets_at: None,
                    }],
                },
            ],
            quota_note: None,
            credits: None,
            reset_credits: 0,
            resets: Vec::new(),
        }
    }

    #[test]
    fn add_account_preserves_existing_and_rolls_back_on_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(".gemini/antigravity-unified-session");
        ensure_session_marker(&marker).unwrap();
        let vault = MemoryVault::default();
        vault.insert(AGY_CREDENTIAL_TARGET, b"token-a");

        let now = DateTime::from_timestamp(1_765_000_000, 0).unwrap();
        let status_a = make_status("a@gmail.com", 80., 60., 90.);

        // Failed / cancelled login must restore Account A completely.
        let err = add_account_with(
            dir.path(),
            &vault,
            &marker,
            Some(&status_a),
            || bail!("user cancelled"),
            || unreachable!(),
            now,
        )
        .err()
        .unwrap();
        assert!(format!("{err:#}").contains("user cancelled"));
        assert_eq!(
            vault.blob(AGY_CREDENTIAL_TARGET).as_deref(),
            Some(&b"token-a"[..])
        );
        assert!(marker.exists());

        // Account A was safely captured into the list.
        let pool = AccountPool::load(dir.path()).unwrap();
        assert_eq!(pool.accounts.len(), 1);
        assert_eq!(pool.accounts[0].email, "a@gmail.com");
        assert_eq!(
            vault.blob(&vault_target(pool.accounts[0].id)).as_deref(),
            Some(&b"token-a"[..])
        );

        // Successful login adds Account B and sets it active.
        let outcome = add_account_with(
            dir.path(),
            &vault,
            &marker,
            Some(&status_a),
            || {
                vault.insert(AGY_CREDENTIAL_TARGET, b"token-b");
                Ok(())
            },
            || make_status("b@company.com", 100., 95., 100.),
            now + ChronoDuration::minutes(1),
        )
        .unwrap();
        assert_eq!(outcome.email, "b@company.com");
        assert!(!outcome.updated_existing);
        assert_eq!(outcome.pool.accounts.len(), 2);
        assert_eq!(
            outcome.pool.active_account().unwrap().email,
            "b@company.com"
        );
        assert_eq!(
            vault.blob(AGY_CREDENTIAL_TARGET).as_deref(),
            Some(&b"token-b"[..])
        );
    }

    #[test]
    fn switch_syncs_refreshed_token_and_rolls_back_on_expired_target() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(".gemini/antigravity-unified-session");
        ensure_session_marker(&marker).unwrap();
        let vault = MemoryVault::default();
        let now = DateTime::from_timestamp(1_765_000_000, 0).unwrap();

        let id_a = Uuid::new_v4();
        let id_b = Uuid::new_v4();
        let pool = AccountPool {
            active_id: Some(id_a),
            accounts: vec![
                AntigravityAccount {
                    id: id_a,
                    email: "a@gmail.com".into(),
                    added_at: now,
                    last_used_at: Some(now),
                    quota_updated_at: None,
                    groups: Vec::new(),
                    last_error: None,
                },
                AntigravityAccount {
                    id: id_b,
                    email: "b@company.com".into(),
                    added_at: now,
                    last_used_at: None,
                    quota_updated_at: None,
                    groups: Vec::new(),
                    last_error: None,
                },
            ],
            ..AccountPool::default()
        };
        pool.save(dir.path()).unwrap();
        vault.insert(&vault_target(id_a), b"token-a-old");
        vault.insert(&vault_target(id_b), b"token-b-expired");
        // Simulate AGY refreshing Account A's token in active slot.
        vault.insert(AGY_CREDENTIAL_TARGET, b"token-a-refreshed");

        // Switching to expired B rolls back to A and preserves A's refreshed token in vault.
        let err = switch_to_account_with(
            dir.path(),
            &vault,
            &marker,
            id_b,
            Some("a@gmail.com"),
            || Status {
                installation: Installation::Managed,
                version: Some("1.6.2".into()),
                signed_in: Some(false),
                identity: None,
                plan: None,
                groups: Vec::new(),
                quota_note: None,
                credits: None,
                reset_credits: 0,
                resets: Vec::new(),
            },
            now + ChronoDuration::minutes(2),
        )
        .err()
        .unwrap();
        assert!(format!("{err:#}").contains("have expired"));
        assert_eq!(
            vault.blob(AGY_CREDENTIAL_TARGET).as_deref(),
            Some(&b"token-a-refreshed"[..])
        );
        assert_eq!(
            vault.blob(&vault_target(id_a)).as_deref(),
            Some(&b"token-a-refreshed"[..])
        );
        let reloaded = AccountPool::load(dir.path()).unwrap();
        assert!(reloaded.find_by_id(id_b).unwrap().last_error.is_some());

        // Switching to valid B activates B and updates its cached quota.
        vault.insert(&vault_target(id_b), b"token-b-valid");
        let switched = switch_to_account_with(
            dir.path(),
            &vault,
            &marker,
            id_b,
            Some("a@gmail.com"),
            || make_status("b@company.com", 95., 88., 100.),
            now + ChronoDuration::minutes(3),
        )
        .unwrap();
        assert_eq!(switched.pool.active_id, Some(id_b));
        assert!(switched.pool.find_by_id(id_b).unwrap().last_error.is_none());
        assert_eq!(
            vault.blob(AGY_CREDENTIAL_TARGET).as_deref(),
            Some(&b"token-b-valid"[..])
        );
    }

    #[test]
    fn remove_account_and_sync_signed_out_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let vault = MemoryVault::default();
        let now = DateTime::from_timestamp(1_765_000_000, 0).unwrap();
        let id = Uuid::new_v4();
        let mut pool = AccountPool {
            active_id: Some(id),
            accounts: vec![AntigravityAccount {
                id,
                email: "a@gmail.com".into(),
                added_at: now,
                last_used_at: Some(now),
                quota_updated_at: None,
                groups: Vec::new(),
                last_error: None,
            }],
            ..AccountPool::default()
        };
        pool.save(dir.path()).unwrap();
        vault.insert(&vault_target(id), b"token-a");

        let signed_out = Status {
            installation: Installation::Managed,
            version: Some("1.6.2".into()),
            signed_in: Some(false),
            identity: None,
            plan: None,
            groups: Vec::new(),
            quota_note: None,
            credits: None,
            reset_credits: 0,
            resets: Vec::new(),
        };
        assert!(sync_active_from_status(&mut pool, &vault, &signed_out, now).unwrap());
        assert_eq!(pool.active_id, None);
        assert!(!sync_active_from_status(&mut pool, &vault, &signed_out, now).unwrap());

        let after = remove_account_with(dir.path(), &vault, id).unwrap();
        assert!(after.accounts.is_empty());
        assert_eq!(after.active_id, None);
        assert!(vault.blob(&vault_target(id)).is_none());
    }
}
