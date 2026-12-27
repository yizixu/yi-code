use super::*;
use serde_json::Value;
use std::collections::HashSet;
use std::ffi::OsString;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP_STATE_LISTEN, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID,
    MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_PROCESS_ID_LIST,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
    JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    IsProcessorFeaturePresent, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};

const PF_AVX2_INSTRUCTIONS_AVAILABLE: u32 = 40;

fn cpu_supports_avx2() -> bool {
    if cfg!(target_arch = "x86_64") {
        unsafe { IsProcessorFeaturePresent(PF_AVX2_INSTRUCTIONS_AVAILABLE) != 0 }
    } else {
        false
    }
}

fn normalize_path_key(path: &Path) -> String {
    path.to_string_lossy()
        .trim()
        .trim_matches('"')
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase()
}

fn expand_windows_env_vars(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let name = &after[..end];
            if !name.is_empty()
                && let Some(val) = lookup_env_case_insensitive(name)
            {
                out.push_str(&val);
                rest = &after[end + 1..];
                continue;
            }
            out.push('%');
            out.push_str(name);
            out.push('%');
            rest = &after[end + 1..];
        } else {
            out.push('%');
            out.push_str(after);
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn lookup_env_case_insensitive(name: &str) -> Option<String> {
    if let Ok(val) = std::env::var(name)
        && !val.is_empty()
    {
        return Some(val);
    }
    std::env::vars_os().find_map(|(k, v)| {
        k.to_string_lossy()
            .eq_ignore_ascii_case(name)
            .then(|| v.to_string_lossy().into_owned())
            .filter(|val| !val.is_empty())
    })
}

fn read_registry_path_entries() -> Vec<PathBuf> {
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
    };
    let mut dirs = Vec::new();
    let sources = [
        (HKEY_CURRENT_USER, "Environment"),
        (
            HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        ),
    ];
    for (hive, subkey) in sources {
        let Ok(key) = RegKey::predef(hive).open_subkey(subkey) else {
            continue;
        };
        let Ok(raw) = key.get_value::<String, _>("Path") else {
            continue;
        };
        for entry in raw.split(';') {
            let trimmed = entry.trim().trim_matches('"').trim();
            if trimmed.is_empty() {
                continue;
            }
            let expanded = expand_windows_env_vars(trimmed);
            let path = PathBuf::from(expanded.trim());
            if path.is_absolute() {
                dirs.push(path);
            }
        }
    }
    dirs
}

fn common_cli_directories() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    let local_appdata = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let program_files = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));

    if let Some(fnm_dir) = std::env::var_os("FNM_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        dirs.push(fnm_dir.join("aliases/default"));
    }
    if let Some(appdata) = &appdata {
        dirs.push(appdata.join("fnm/aliases/default"));
        dirs.push(appdata.join("npm"));
    }
    if let Some(local) = &local_appdata {
        dirs.push(local.join("pnpm"));
        dirs.push(local.join("Yarn/bin"));
        dirs.push(local.join("opencode/bin"));
        dirs.push(local.join("Programs/OpenCode"));
        dirs.push(local.join("Programs/OpenAI/Codex/bin"));
        dirs.push(local.join("Microsoft/WinGet/Links"));
        dirs.push(local.join("Volta/bin"));
    }
    if let Some(volta_home) = std::env::var_os("VOLTA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        dirs.push(volta_home.join("bin"));
    }
    if let Some(nvm_symlink) = std::env::var_os("NVM_SYMLINK")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        dirs.push(nvm_symlink);
    }
    dirs.push(PathBuf::from(r"C:\nvm4w\nodejs"));
    if let Some(home) = &home {
        dirs.push(home.join(".opencode/bin"));
        dirs.push(home.join(".bun/bin"));
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".volta/bin"));
        dirs.push(home.join(".fnm/aliases/default"));
        dirs.push(home.join("scoop/shims"));
        dirs.push(home.join(".cargo/bin"));
        dirs.push(home.join(".asdf/shims"));
        dirs.push(home.join(".local/share/mise/shims"));
    }
    dirs.push(PathBuf::from(r"C:\ProgramData\chocolatey\bin"));
    dirs.push(program_files.join("nodejs"));
    dirs
}

fn search_directories() -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    let mut push = |dir: PathBuf| {
        if !dir.is_absolute() {
            return;
        }
        let key = normalize_path_key(&dir);
        if !key.is_empty() && seen.insert(key) {
            dirs.push(dir);
        }
    };
    if let Some(raw_path) = std::env::var_os("PATH") {
        for entry in std::env::split_paths(&raw_path) {
            let cleaned = entry.to_string_lossy().trim().trim_matches('"').to_owned();
            if !cleaned.is_empty() {
                push(PathBuf::from(cleaned));
            }
        }
    }
    for dir in read_registry_path_entries() {
        push(dir);
    }
    for dir in common_cli_directories() {
        push(dir);
    }
    dirs
}

/// Validates that a `.exe` file has a genuine Windows PE32 / PE32+ header
/// (`MZ` + `PE\0\0` + supported machine) instead of a 0-byte placeholder,
/// script stub, or broken 16-bit header that triggers Windows'
/// "Unsupported 16-Bit Application" dialog.
pub fn is_valid_pe_executable(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 4096];
    let Ok(read_len) = file.read(&mut header) else {
        return false;
    };
    if read_len < 64 || &header[0..2] != b"MZ" {
        return false;
    }
    let pe_offset = u32::from_le_bytes([header[60], header[61], header[62], header[63]]) as usize;
    if pe_offset < 64 {
        return false;
    }
    let sig_end = pe_offset.saturating_add(6);
    let sig_slice = if sig_end <= read_len {
        &header[pe_offset..sig_end]
    } else {
        return false;
    };
    if &sig_slice[0..4] != b"PE\0\0" {
        return false;
    }
    let machine = u16::from_le_bytes([sig_slice[4], sig_slice[5]]);
    matches!(machine, 0x014c | 0x8664 | 0xaa64)
}

fn is_node_script(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 512];
    let Ok(read_len) = file.read(&mut buf) else {
        return false;
    };
    if read_len == 0 || buf[..read_len].contains(&0) {
        return false;
    }
    let head = String::from_utf8_lossy(&buf[..read_len]);
    let first_line = head.lines().next().unwrap_or_default().trim();
    if first_line.starts_with("#!") {
        let lower = first_line.to_ascii_lowercase();
        if lower.contains("sh") && !lower.contains("node") {
            return false;
        }
    }
    true
}

fn prepend_dir_to_command_path(cmd: &mut Command, dir: &Path) {
    let mut entries: Vec<PathBuf> = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |p: PathBuf| {
        if !p.is_absolute() {
            return;
        }
        let key = normalize_path_key(&p);
        if !key.is_empty() && seen.insert(key) {
            entries.push(p);
        }
    };
    push(dir.to_path_buf());
    if let Some(raw) = std::env::var_os("PATH") {
        for p in std::env::split_paths(&raw) {
            push(p);
        }
    }
    for p in read_registry_path_entries() {
        push(p);
    }
    if let Ok(joined) = std::env::join_paths(entries) {
        cmd.env("PATH", joined);
    }
}

fn node_for_entry(entry: &Path) -> Result<PathBuf> {
    if let Some(dir) = entry.parent() {
        for ancestor in dir.ancestors().take(5) {
            let candidate = ancestor.join("node.exe");
            if candidate.is_file() && is_valid_pe_executable(&candidate) {
                return Ok(candidate);
            }
        }
    }
    executable("node.exe")
}

fn node_command_for_script(script: &Path) -> Result<Command> {
    let node = node_for_entry(script)?;
    let mut cmd = command(&node);
    if let Some(dir) = node.parent() {
        prepend_dir_to_command_path(&mut cmd, dir);
    }
    cmd.arg(script);
    Ok(cmd)
}

#[derive(Debug, PartialEq, Eq)]
enum VoltaShimResolution {
    NotVolta,
    Healthy,
    Redirect(PathBuf),
    Broken,
}

fn volta_package_bin_path(pkg_dir: &Path, bin_name: &str) -> Option<PathBuf> {
    let pkg_json = read_json::<Value>(&pkg_dir.join("package.json")).ok()?;
    let bin = pkg_json.get("bin")?;
    let rel = match bin {
        Value::String(s) => Some(s.as_str()),
        Value::Object(map) => map
            .get(bin_name)
            .and_then(Value::as_str)
            .or_else(|| map.values().next().and_then(Value::as_str)),
        _ => None,
    }?;
    Some(pkg_dir.join(rel))
}

fn inspect_volta_shim(exe: &Path, is_opencode: bool) -> VoltaShimResolution {
    let Some(bin_dir) = exe.parent() else {
        return VoltaShimResolution::NotVolta;
    };
    if !bin_dir
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("bin"))
    {
        return VoltaShimResolution::NotVolta;
    }
    let Some(volta_root) = bin_dir.parent() else {
        return VoltaShimResolution::NotVolta;
    };
    let Some(stem) = exe.file_stem().and_then(OsStr::to_str) else {
        return VoltaShimResolution::NotVolta;
    };
    let bin_meta = volta_root
        .join("tools/user/bins")
        .join(format!("{stem}.json"));
    if !bin_meta.is_file() {
        return VoltaShimResolution::NotVolta;
    }
    let Ok(meta) = read_json::<Value>(&bin_meta) else {
        return VoltaShimResolution::Healthy;
    };
    let Some(package) = meta.get("package").and_then(Value::as_str) else {
        return VoltaShimResolution::Healthy;
    };
    let pkg_image_root = volta_root.join("tools/image/packages").join(package);
    let pkg_dir = pkg_image_root.join("node_modules").join(package);
    if !pkg_dir.is_dir() {
        return VoltaShimResolution::Broken;
    }
    if let Some(target) = volta_package_bin_path(&pkg_dir, stem) {
        if target.is_file() {
            if target
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            {
                if is_valid_pe_executable(&target) {
                    return VoltaShimResolution::Healthy;
                }
                if is_opencode && let Some(alt) = find_valid_opencode_in_prefix(&pkg_image_root) {
                    return VoltaShimResolution::Redirect(alt);
                }
                return VoltaShimResolution::Broken;
            }
            if is_node_script(&target) {
                return VoltaShimResolution::Healthy;
            }
            return VoltaShimResolution::Broken;
        }
        if is_opencode && let Some(alt) = find_valid_opencode_in_prefix(&pkg_image_root) {
            return VoltaShimResolution::Redirect(alt);
        }
        return VoltaShimResolution::Broken;
    }
    VoltaShimResolution::Healthy
}

pub fn all_executables(name: &str) -> Vec<PathBuf> {
    let check_pe = Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    for dir in search_directories() {
        let candidate = dir.join(name);
        if !candidate.is_file() {
            continue;
        }
        if check_pe && !is_valid_pe_executable(&candidate) {
            continue;
        }
        let key = normalize_path_key(&candidate);
        if seen.insert(key) {
            results.push(candidate);
        }
    }
    results
}

pub fn executable(name: &str) -> Result<PathBuf> {
    all_executables(name)
        .into_iter()
        .next()
        .with_context(|| crate::tf!("{name} not found in PATH", "PATH 中找不到 {name}"))
}

pub fn external_executable(name: &str) -> Result<PathBuf> {
    let is_opencode = name.eq_ignore_ascii_case("opencode.exe");
    for candidate in all_executables(name) {
        match inspect_volta_shim(&candidate, is_opencode) {
            VoltaShimResolution::NotVolta | VoltaShimResolution::Healthy => {
                return Ok(candidate);
            }
            VoltaShimResolution::Redirect(real) => return Ok(real),
            VoltaShimResolution::Broken => continue,
        }
    }
    bail!(
        "{}",
        crate::tf!("No usable {name} found", "找不到可用的 {name}")
    )
}

enum ShimTarget {
    Exe(PathBuf),
    NodeScript(PathBuf),
    Broken,
    Unknown,
}

fn resolve_cmd_shim(shim: &Path) -> ShimTarget {
    let Ok(raw) = std::fs::read_to_string(shim) else {
        return ShimTarget::Unknown;
    };
    let Some(dir) = shim.parent() else {
        return ShimTarget::Unknown;
    };
    let dir_str = dir.to_string_lossy();
    let normalized_dir = dir_str.trim_end_matches(['\\', '/']);
    let mut saw_broken_exe = false;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with(':')
            || trimmed.starts_with('@')
            || trimmed.to_ascii_lowercase().starts_with("rem ")
            || trimmed.to_ascii_lowercase().starts_with("set ")
        {
            continue;
        }
        let expanded = trimmed
            .replace("%dp0%", normalized_dir)
            .replace("%~dp0", &format!("{normalized_dir}\\"))
            .replace("%~dp0\\", &format!("{normalized_dir}\\"));
        let mut tokens = Vec::new();
        let mut chars = expanded.chars().peekable();
        while let Some(&ch) = chars.peek() {
            if ch.is_whitespace() {
                chars.next();
                continue;
            }
            if ch == '"' {
                chars.next();
                let mut tok = String::new();
                for c in chars.by_ref() {
                    if c == '"' {
                        break;
                    }
                    tok.push(c);
                }
                tokens.push(tok);
            } else {
                let mut tok = String::new();
                while let Some(&c) = chars.peek() {
                    if c.is_whitespace() {
                        break;
                    }
                    tok.push(c);
                    chars.next();
                }
                tokens.push(tok);
            }
        }
        for token in tokens {
            let clean = token.trim_matches('"');
            if clean.is_empty() || clean.starts_with('%') || clean.starts_with('-') {
                continue;
            }
            let path = PathBuf::from(clean);
            if !path.is_absolute() || !path.is_file() {
                continue;
            }
            let file_name = path
                .file_name()
                .and_then(OsStr::to_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            if matches!(file_name.as_str(), "node.exe" | "cmd.exe" | "sh.exe") {
                continue;
            }
            if file_name.ends_with(".exe") {
                if is_valid_pe_executable(&path) {
                    return ShimTarget::Exe(path);
                }
                saw_broken_exe = true;
            } else if file_name.ends_with(".js")
                || file_name.ends_with(".mjs")
                || file_name.ends_with(".cjs")
                || (clean.contains("node_modules") && is_node_script(&path))
            {
                return ShimTarget::NodeScript(path);
            }
        }
    }

    if saw_broken_exe {
        ShimTarget::Broken
    } else {
        ShimTarget::Unknown
    }
}

fn command_from_cmd_shim(shim: &Path) -> Option<Result<Command>> {
    match resolve_cmd_shim(shim) {
        ShimTarget::Exe(exe) => {
            let mut cmd = command(&exe);
            if let Some(dir) = exe.parent() {
                prepend_dir_to_command_path(&mut cmd, dir);
            }
            Some(Ok(cmd))
        }
        ShimTarget::NodeScript(script) => Some(node_command_for_script(&script)),
        ShimTarget::Broken => None,
        ShimTarget::Unknown => {
            let cmd_exe = match executable("cmd.exe") {
                Ok(exe) => exe,
                Err(err) => return Some(Err(err)),
            };
            let mut cmd = command(&cmd_exe);
            if let Some(dir) = shim.parent() {
                prepend_dir_to_command_path(&mut cmd, dir);
            }
            cmd.args(["/d", "/c"]).arg(shim);
            Some(Ok(cmd))
        }
    }
}

pub fn command(exe: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.creation_flags(0x08000000);
    cmd
}

fn known_global_node_prefixes() -> Vec<PathBuf> {
    let mut prefixes = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |p: PathBuf| {
        if !p.is_absolute() {
            return;
        }
        let key = normalize_path_key(&p);
        if !key.is_empty() && seen.insert(key) {
            prefixes.push(p);
        }
    };
    if let Ok(prefix) = npm_global_prefix() {
        push(prefix);
    }
    if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
        push(appdata.join("npm"));
        push(appdata.join("fnm/aliases/default"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        push(local.join("pnpm/global/5"));
        push(local.join("pnpm"));
    }
    if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        push(home.join(".bun/install/global"));
    }
    prefixes
}

fn find_windows_apps_codex_exe() -> Option<PathBuf> {
    let mut roots = Vec::new();
    if let Some(pf) = std::env::var_os("ProgramFiles").map(PathBuf::from) {
        roots.push(pf.join("WindowsApps"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        roots.push(local.join("Programs/OpenAI/Codex"));
    }
    for root in roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        let mut pkg_dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && p.file_name().and_then(OsStr::to_str).is_some_and(|name| {
                        let lower = name.to_ascii_lowercase();
                        lower.starts_with("openai.codex_")
                            || lower.starts_with("openai.chatgpt-desktop_")
                    })
            })
            .collect();
        pkg_dirs.sort();
        pkg_dirs.reverse();
        for dir in pkg_dirs {
            for rel in [
                "app/resources/codex-cli/bin/codex.exe",
                "app/resources/codex.exe",
                "bin/codex.exe",
            ] {
                let candidate = dir.join(rel);
                if candidate.is_file() && is_valid_pe_executable(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

pub fn codex_command() -> Result<Command> {
    // Prefer healthy standalone/native executables, then direct npm JS entry,
    // then Codex Desktop bundled binary, then .cmd shim resolution.
    if let Ok(exe) = external_executable("codex.exe") {
        let mut cmd = command(&exe);
        if let Some(dir) = exe.parent() {
            prepend_dir_to_command_path(&mut cmd, dir);
        }
        return Ok(cmd);
    }
    if let Ok(prefix) = codex_npm_prefix() {
        return node_command_for_script(&codex_npm_entry(&prefix));
    }
    if let Some(exe) = find_windows_apps_codex_exe() {
        let mut cmd = command(&exe);
        if let Some(dir) = exe.parent() {
            prepend_dir_to_command_path(&mut cmd, dir);
        }
        return Ok(cmd);
    }
    for shim in all_executables("codex.cmd") {
        if let Some(res) = command_from_cmd_shim(&shim) {
            return res;
        }
    }
    bail!("{}", t("Codex CLI not found", "未发现 Codex CLI"))
}

pub fn npm_command() -> Result<Command> {
    // Prefer direct node.exe + npm-cli.js when standard npm layout exists.
    for shim in all_executables("npm.cmd") {
        let entry = shim.with_file_name("node_modules/npm/bin/npm-cli.js");
        if entry.is_file()
            && let Ok(cmd) = node_command_for_script(&entry)
        {
            return Ok(cmd);
        }
    }
    // Support Volta / Scoop / custom managers that ship npm.exe directly.
    if let Ok(npm_exe) = executable("npm.exe") {
        let mut cmd = command(&npm_exe);
        if let Some(dir) = npm_exe.parent() {
            prepend_dir_to_command_path(&mut cmd, dir);
        }
        return Ok(cmd);
    }
    // Fallback to npm.cmd via cmd.exe.
    if let Ok(shim) = executable("npm.cmd") {
        let mut cmd = command(&executable("cmd.exe")?);
        if let Some(dir) = shim.parent() {
            prepend_dir_to_command_path(&mut cmd, dir);
        }
        cmd.args(["/d", "/c"]).arg(shim);
        return Ok(cmd);
    }
    bail!(
        "{}",
        t(
            "Please install Node.js and npm first",
            "请先安装 Node.js 和 npm"
        )
    )
}

pub fn codex_npm_package_dir(prefix: &Path) -> PathBuf {
    prefix.join("node_modules/@openai/codex")
}

pub fn codex_npm_entry(prefix: &Path) -> PathBuf {
    codex_npm_package_dir(prefix).join("bin/codex.js")
}

pub fn codex_npm_prefix() -> Result<PathBuf> {
    for shim in all_executables("codex.cmd") {
        if let Some(prefix) = shim.parent()
            && codex_npm_entry(prefix).is_file()
        {
            return Ok(prefix.to_path_buf());
        }
    }
    for prefix in known_global_node_prefixes() {
        if codex_npm_entry(&prefix).is_file() {
            return Ok(prefix);
        }
    }
    bail!(
        "{}",
        t(
            "Codex npm entry point not found",
            "找不到 Codex 的 npm 入口"
        )
    )
}

pub fn opencode_npm_package_dir(prefix: &Path) -> PathBuf {
    let primary = prefix.join("node_modules/@opencode/cli");
    if primary.join("package.json").is_file() {
        return primary;
    }
    let legacy = prefix.join("node_modules/opencode-ai");
    if legacy.join("package.json").is_file() {
        return legacy;
    }
    primary
}

pub fn opencode_npm_entries(prefix: &Path) -> Vec<PathBuf> {
    let baseline_first = cfg!(target_arch = "x86_64") && !cpu_supports_avx2();
    let mut entries = Vec::with_capacity(16);
    if baseline_first {
        entries.push(prefix.join(
            "node_modules/@opencode/cli/node_modules/@opencode/cli-windows-x64-baseline/bin/opencode.exe",
        ));
        entries
            .push(prefix.join("node_modules/@opencode/cli-windows-x64-baseline/bin/opencode.exe"));
        entries.push(prefix.join("node_modules/@opencode/cli/bin/opencode.exe"));
        entries.push(prefix.join(
            "node_modules/@opencode/cli/node_modules/@opencode/cli-windows-x64/bin/opencode.exe",
        ));
        entries.push(prefix.join("node_modules/@opencode/cli-windows-x64/bin/opencode.exe"));
    } else {
        entries.push(prefix.join("node_modules/@opencode/cli/bin/opencode.exe"));
        entries.push(prefix.join(
            "node_modules/@opencode/cli/node_modules/@opencode/cli-windows-x64/bin/opencode.exe",
        ));
        entries.push(prefix.join("node_modules/@opencode/cli-windows-x64/bin/opencode.exe"));
        entries.push(prefix.join(
            "node_modules/@opencode/cli/node_modules/@opencode/cli-windows-x64-baseline/bin/opencode.exe",
        ));
        entries
            .push(prefix.join("node_modules/@opencode/cli-windows-x64-baseline/bin/opencode.exe"));
    }
    entries.push(prefix.join(
        "node_modules/@opencode/cli/node_modules/@opencode/cli-windows-arm64/bin/opencode.exe",
    ));
    entries.push(prefix.join("node_modules/@opencode/cli-windows-arm64/bin/opencode.exe"));
    entries.push(prefix.join("node_modules/@opencode/cli/bin/opencode"));

    // Legacy 1.x package (`opencode-ai`) fallback so existing installs keep working until updated.
    if baseline_first {
        entries.push(prefix.join(
            "node_modules/opencode-ai/node_modules/opencode-windows-x64-baseline/bin/opencode.exe",
        ));
        entries.push(prefix.join("node_modules/opencode-windows-x64-baseline/bin/opencode.exe"));
        entries.push(prefix.join("node_modules/opencode-ai/bin/opencode.exe"));
        entries.push(
            prefix.join(
                "node_modules/opencode-ai/node_modules/opencode-windows-x64/bin/opencode.exe",
            ),
        );
        entries.push(prefix.join("node_modules/opencode-windows-x64/bin/opencode.exe"));
    } else {
        entries.push(prefix.join("node_modules/opencode-ai/bin/opencode.exe"));
        entries.push(
            prefix.join(
                "node_modules/opencode-ai/node_modules/opencode-windows-x64/bin/opencode.exe",
            ),
        );
        entries.push(prefix.join("node_modules/opencode-windows-x64/bin/opencode.exe"));
        entries.push(prefix.join(
            "node_modules/opencode-ai/node_modules/opencode-windows-x64-baseline/bin/opencode.exe",
        ));
        entries.push(prefix.join("node_modules/opencode-windows-x64-baseline/bin/opencode.exe"));
    }
    entries.push(
        prefix
            .join("node_modules/opencode-ai/node_modules/opencode-windows-arm64/bin/opencode.exe"),
    );
    entries.push(prefix.join("node_modules/opencode-windows-arm64/bin/opencode.exe"));
    entries.push(prefix.join("node_modules/opencode-ai/bin/opencode"));
    entries
}

fn find_valid_opencode_in_prefix(prefix: &Path) -> Option<PathBuf> {
    for entry in opencode_npm_entries(prefix) {
        if !entry.is_file() {
            continue;
        }
        if entry
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            if is_valid_pe_executable(&entry) {
                return Some(entry);
            }
        } else if is_node_script(&entry) {
            return Some(entry);
        }
    }
    None
}

pub fn opencode_npm_prefix() -> Result<PathBuf> {
    for shim in all_executables("opencode.cmd") {
        if let Some(prefix) = shim.parent()
            && find_valid_opencode_in_prefix(prefix).is_some()
        {
            return Ok(prefix.to_path_buf());
        }
    }
    for prefix in known_global_node_prefixes() {
        if find_valid_opencode_in_prefix(&prefix).is_some() {
            return Ok(prefix);
        }
    }
    bail!(
        "{}",
        t(
            "OpenCode npm entry point not found",
            "找不到 OpenCode 的 npm 入口"
        )
    )
}

pub fn opencode_command() -> Result<Command> {
    if let Ok(exe) = external_executable("opencode.exe") {
        let mut cmd = command(&exe);
        if let Some(dir) = exe.parent() {
            prepend_dir_to_command_path(&mut cmd, dir);
        }
        return Ok(cmd);
    }
    if let Ok(prefix) = opencode_npm_prefix()
        && let Some(entry) = find_valid_opencode_in_prefix(&prefix)
    {
        if entry
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            let mut cmd = command(&entry);
            if let Some(dir) = entry.parent() {
                prepend_dir_to_command_path(&mut cmd, dir);
            }
            return Ok(cmd);
        }
        return node_command_for_script(&entry);
    }
    for shim in all_executables("opencode.cmd") {
        if let Some(res) = command_from_cmd_shim(&shim) {
            return res;
        }
    }
    if let Ok(exe) = external_executable("opencode-cli.exe") {
        let mut cmd = command(&exe);
        if let Some(dir) = exe.parent() {
            prepend_dir_to_command_path(&mut cmd, dir);
        }
        return Ok(cmd);
    }
    bail!("{}", t("OpenCode CLI not found", "未发现 OpenCode CLI"))
}

pub fn codebuddy_npm_package_dir(prefix: &Path) -> PathBuf {
    prefix.join("node_modules/@tencent-ai/codebuddy-code")
}

pub fn codebuddy_npm_entry(prefix: &Path) -> PathBuf {
    codebuddy_npm_package_dir(prefix).join("bin/codebuddy")
}

pub fn codebuddy_npm_package_healthy(prefix: &Path) -> bool {
    codebuddy_npm_entry(prefix).is_file()
        && codebuddy_npm_package_dir(prefix)
            .join("package.json")
            .is_file()
}

pub fn codebuddy_npm_prefix() -> Result<PathBuf> {
    for shim_name in ["codebuddy.cmd", "cbc.cmd", "codebuddy-code.cmd"] {
        for shim in all_executables(shim_name) {
            if let Some(prefix) = shim.parent()
                && codebuddy_npm_package_healthy(prefix)
            {
                return Ok(prefix.to_path_buf());
            }
        }
    }
    for prefix in known_global_node_prefixes() {
        if codebuddy_npm_package_healthy(&prefix) {
            return Ok(prefix);
        }
    }
    bail!(
        "{}",
        t(
            "Complete CodeBuddy npm installation not found",
            "找不到完整的 CodeBuddy npm 安装"
        )
    )
}

pub fn codebuddy_command() -> Result<Command> {
    if let Ok(exe) = external_executable("codebuddy.exe") {
        let mut cmd = command(&exe);
        if let Some(dir) = exe.parent() {
            prepend_dir_to_command_path(&mut cmd, dir);
        }
        return Ok(cmd);
    }
    if let Ok(prefix) = codebuddy_npm_prefix() {
        return node_command_for_script(&codebuddy_npm_entry(&prefix));
    }
    for shim_name in ["codebuddy.cmd", "cbc.cmd"] {
        for shim in all_executables(shim_name) {
            if let Some(res) = command_from_cmd_shim(&shim) {
                return res;
            }
        }
    }
    bail!("{}", t("CodeBuddy CLI not found", "未发现 CodeBuddy CLI"))
}

pub fn pi_npm_package_dir(prefix: &Path) -> PathBuf {
    let primary = prefix.join("node_modules/@earendil-works/pi-coding-agent");
    if primary.join("package.json").is_file() {
        return primary;
    }
    let legacy = prefix.join("node_modules/@mariozechner/pi-coding-agent");
    if legacy.join("package.json").is_file() {
        return legacy;
    }
    primary
}

pub fn pi_npm_entry(prefix: &Path) -> PathBuf {
    let primary = prefix.join("node_modules/@earendil-works/pi-coding-agent");
    for candidate in [
        primary.join("dist/bundle/cli.js"),
        primary.join("dist/cli.js"),
    ] {
        if candidate.is_file() {
            return candidate;
        }
    }
    let legacy = prefix.join("node_modules/@mariozechner/pi-coding-agent/dist/cli.js");
    if legacy.is_file() {
        return legacy;
    }
    primary.join("dist/bundle/cli.js")
}

pub fn pi_npm_package_healthy(prefix: &Path) -> bool {
    let primary = prefix.join("node_modules/@earendil-works/pi-coding-agent");
    if primary.join("package.json").is_file()
        && (primary.join("dist/bundle/cli.js").is_file() || primary.join("dist/cli.js").is_file())
    {
        return true;
    }
    let legacy = prefix.join("node_modules/@mariozechner/pi-coding-agent");
    legacy.join("package.json").is_file() && legacy.join("dist/cli.js").is_file()
}

pub fn pi_npm_prefix() -> Result<PathBuf> {
    for shim in all_executables("pi.cmd") {
        if let Some(prefix) = shim.parent()
            && pi_npm_package_healthy(prefix)
        {
            return Ok(prefix.to_path_buf());
        }
    }
    for prefix in known_global_node_prefixes() {
        if pi_npm_package_healthy(&prefix) {
            return Ok(prefix);
        }
    }
    bail!(
        "{}",
        t(
            "Complete Pi npm installation not found",
            "找不到完整的 Pi npm 安装"
        )
    )
}

pub fn pi_command() -> Result<Command> {
    if let Ok(exe) = external_executable("pi.exe") {
        let mut cmd = command(&exe);
        if let Some(dir) = exe.parent() {
            prepend_dir_to_command_path(&mut cmd, dir);
        }
        return Ok(cmd);
    }
    if let Ok(prefix) = pi_npm_prefix() {
        return node_command_for_script(&pi_npm_entry(&prefix));
    }
    for shim in all_executables("pi.cmd") {
        if let Some(res) = command_from_cmd_shim(&shim) {
            return res;
        }
    }
    bail!("{}", t("Pi CLI not found", "未发现 Pi CLI"))
}

/// Runs a command inside a visible Windows console window with UTF-8 output,
/// a friendly guidance banner, and pause-on-error so users can read failures
/// when launched from the GUI subsystem.
///
/// While the console is open, `is_complete` is polled periodically; as soon as
/// it returns `true`, the console process tree is closed cleanly so the user
/// does not have to exit an interactive REPL manually.
pub fn run_interactive_console(
    cmd: Command,
    title: &str,
    banner: &str,
    mut is_complete: impl FnMut() -> bool,
) -> Result<InteractiveConsoleOutcome> {
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    let program = cmd.get_program().to_os_string();
    let args: Vec<_> = cmd.get_args().map(ToOwned::to_owned).collect();
    let envs: Vec<_> = cmd
        .get_envs()
        .map(|(k, v)| (k.to_os_string(), v.map(ToOwned::to_owned)))
        .collect();
    let current_dir = cmd.get_current_dir().map(Path::to_path_buf);

    let script_path =
        std::env::temp_dir().join(format!("yi-code-auth-{}.cmd", uuid::Uuid::new_v4()));
    let mut invoke = String::from("\"%YI_AUTH_EXE%\"");
    for i in 0..args.len() {
        invoke.push_str(&format!(" \"%YI_AUTH_ARG_{i}%\""));
    }
    let safe_title = title.replace(['\r', '\n', '&', '|', '<', '>', '^', '%'], " ");
    let safe_banner = banner.replace(['\r', '\n', '&', '|', '<', '>', '^', '%'], " ");
    let exit_notice = t(
        "Command exited (code %YI_EXIT%). Press any key to close window...",
        "命令已退出（错误码 %YI_EXIT%），按任意键关闭窗口…",
    );
    let script = format!(
        "@echo off\r\nchcp 65001 >nul\r\ntitle {safe_title}\r\necho.\r\necho   {safe_banner}\r\necho.\r\n{invoke}\r\nset \"YI_EXIT=%ERRORLEVEL%\"\r\nif not \"%YI_EXIT%\"==\"0\" (\r\n  echo.\r\n  echo   {exit_notice}\r\n  pause >nul\r\n)\r\nexit /b %YI_EXIT%\r\n"
    );
    std::fs::write(&script_path, script.as_bytes()).context(t(
        "Failed to create terminal launcher script",
        "无法创建终端启动脚本",
    ))?;

    let mut launcher = Command::new(executable("cmd.exe")?);
    launcher
        .creation_flags(CREATE_NEW_CONSOLE)
        .args(["/d", "/c"])
        .arg(&script_path)
        .env("YI_AUTH_EXE", &program);
    for (i, arg) in args.iter().enumerate() {
        launcher.env(format!("YI_AUTH_ARG_{i}"), arg);
    }
    for (key, value) in envs {
        match value {
            Some(v) => {
                launcher.env(key, v);
            }
            None => {
                launcher.env_remove(key);
            }
        }
    }
    if let Some(dir) = current_dir {
        launcher.current_dir(dir);
    }
    let job = process_job().ok();
    let mut child = match launcher.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = std::fs::remove_file(&script_path);
            return Err(error).context(t("Failed to open terminal window", "无法打开终端窗口"));
        }
    };
    if let Some(job) = &job {
        let _ = assign_job(job, child.as_handle());
    }
    let outcome = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(InteractiveConsoleOutcome::Exited(status)),
            Ok(None) => {
                if is_complete() {
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    drop(job);
                    let _ = child.kill();
                    let _ = child.wait();
                    break Ok(InteractiveConsoleOutcome::Completed);
                }
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
            Err(error) => {
                break Err(error).context(t(
                    "Failed while waiting for terminal window to exit",
                    "等待终端窗口退出失败",
                ));
            }
        }
    };
    let _ = std::fs::remove_file(&script_path);
    outcome
}

pub fn process_job() -> io::Result<OwnedHandle> {
    // The job is only held by yi-code. Closing its handle ends all assigned processes.
    let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if unsafe {
        SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

pub(crate) fn assign_child_job(job: &OwnedHandle, child: &tokio::process::Child) -> io::Result<()> {
    let handle = child
        .raw_handle()
        .ok_or_else(|| io::Error::other(t("Process has already exited", "进程已退出")))?;
    // 在调用期间由 child 持有句柄。
    assign_job(job, unsafe { BorrowedHandle::borrow_raw(handle) })
}

pub fn assign_job(job: &OwnedHandle, process: BorrowedHandle<'_>) -> io::Result<()> {
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn job_active_processes(job: &OwnedHandle) -> io::Result<u32> {
    let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    if unsafe {
        QueryInformationJobObject(
            job.as_raw_handle(),
            JobObjectBasicAccountingInformation,
            (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
            size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(info.ActiveProcesses)
}

pub fn job_process_ids(job: &OwnedHandle) -> io::Result<Vec<u32>> {
    let list_offset = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList);
    let header_words = list_offset.div_ceil(size_of::<usize>());
    let mut capacity: usize = 32;
    for _ in 0..6 {
        let mut buf = vec![0usize; header_words + capacity];
        let bytes = u32::try_from(buf.len() * size_of::<usize>())
            .map_err(|_| io::Error::other("job pid buffer too large"))?;
        let ok = unsafe {
            QueryInformationJobObject(
                job.as_raw_handle(),
                JobObjectBasicProcessIdList,
                buf.as_mut_ptr().cast(),
                bytes,
                std::ptr::null_mut(),
            )
        };
        let header = unsafe { &*buf.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
        if ok != 0 {
            let count = (header.NumberOfProcessIdsInList as usize).min(capacity);
            let list_ptr = unsafe { buf.as_ptr().cast::<u8>().add(list_offset).cast::<usize>() };
            let slice = unsafe { std::slice::from_raw_parts(list_ptr, count) };
            return Ok(slice
                .iter()
                .filter_map(|&pid| u32::try_from(pid).ok())
                .collect());
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_MORE_DATA as i32) {
            capacity = (header.NumberOfAssignedProcesses as usize)
                .max(capacity.saturating_mul(2))
                .saturating_add(8);
            continue;
        }
        return Err(err);
    }
    Err(io::Error::other("job pid list grew repeatedly"))
}

pub fn listening_tcp_sockets_for_pids(pids: &HashSet<u32>) -> Vec<ListeningSocket> {
    if pids.is_empty() {
        return Vec::new();
    }
    let mut sockets = Vec::new();
    collect_listening_tcp_v4(pids, &mut sockets);
    collect_listening_tcp_v6(pids, &mut sockets);
    sockets
}

fn collect_listening_tcp_v4(pids: &HashSet<u32>, out: &mut Vec<ListeningSocket>) {
    let mut size: u32 = 0;
    let first = unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            u32::from(AF_INET),
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if first != ERROR_INSUFFICIENT_BUFFER || size == 0 {
        return;
    }
    for _ in 0..4 {
        let mut buf = vec![0u32; (size as usize).div_ceil(size_of::<u32>())];
        let mut buf_size = (buf.len() * size_of::<u32>()) as u32;
        let status = unsafe {
            GetExtendedTcpTable(
                buf.as_mut_ptr().cast(),
                &mut buf_size,
                0,
                u32::from(AF_INET),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if status == ERROR_INSUFFICIENT_BUFFER {
            size = buf_size.max(size.saturating_mul(2));
            continue;
        }
        if status != NO_ERROR {
            return;
        }
        let table_offset = std::mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table);
        let total_bytes = buf.len() * size_of::<u32>();
        if total_bytes < table_offset {
            return;
        }
        let table = unsafe { &*buf.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>() };
        let max_rows = (total_bytes - table_offset) / size_of::<MIB_TCPROW_OWNER_PID>();
        let count = (table.dwNumEntries as usize).min(max_rows);
        let rows_ptr = unsafe {
            buf.as_ptr()
                .cast::<u8>()
                .add(table_offset)
                .cast::<MIB_TCPROW_OWNER_PID>()
        };
        let rows = unsafe { std::slice::from_raw_parts(rows_ptr, count) };
        for row in rows {
            if row.dwState != MIB_TCP_STATE_LISTEN as u32 || !pids.contains(&row.dwOwningPid) {
                continue;
            }
            let port = u16::from_be((row.dwLocalPort & 0xFFFF) as u16);
            if port == 0 {
                continue;
            }
            let addr = IpAddr::V4(Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes()));
            out.push(ListeningSocket {
                pid: row.dwOwningPid,
                addr,
                port,
            });
        }
        return;
    }
}

fn collect_listening_tcp_v6(pids: &HashSet<u32>, out: &mut Vec<ListeningSocket>) {
    let mut size: u32 = 0;
    let first = unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            u32::from(AF_INET6),
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if first != ERROR_INSUFFICIENT_BUFFER || size == 0 {
        return;
    }
    for _ in 0..4 {
        let mut buf = vec![0u32; (size as usize).div_ceil(size_of::<u32>())];
        let mut buf_size = (buf.len() * size_of::<u32>()) as u32;
        let status = unsafe {
            GetExtendedTcpTable(
                buf.as_mut_ptr().cast(),
                &mut buf_size,
                0,
                u32::from(AF_INET6),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if status == ERROR_INSUFFICIENT_BUFFER {
            size = buf_size.max(size.saturating_mul(2));
            continue;
        }
        if status != NO_ERROR {
            return;
        }
        let table_offset = std::mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, table);
        let total_bytes = buf.len() * size_of::<u32>();
        if total_bytes < table_offset {
            return;
        }
        let table = unsafe { &*buf.as_ptr().cast::<MIB_TCP6TABLE_OWNER_PID>() };
        let max_rows = (total_bytes - table_offset) / size_of::<MIB_TCP6ROW_OWNER_PID>();
        let count = (table.dwNumEntries as usize).min(max_rows);
        let rows_ptr = unsafe {
            buf.as_ptr()
                .cast::<u8>()
                .add(table_offset)
                .cast::<MIB_TCP6ROW_OWNER_PID>()
        };
        let rows = unsafe { std::slice::from_raw_parts(rows_ptr, count) };
        for row in rows {
            if row.dwState != MIB_TCP_STATE_LISTEN as u32 || !pids.contains(&row.dwOwningPid) {
                continue;
            }
            let port = u16::from_be((row.dwLocalPort & 0xFFFF) as u16);
            if port == 0 {
                continue;
            }
            let addr = IpAddr::V6(Ipv6Addr::from(row.ucLocalAddr));
            out.push(ListeningSocket {
                pid: row.dwOwningPid,
                addr,
                port,
            });
        }
        return;
    }
}

pub fn process_name_for_pid(pid: u32) -> Option<String> {
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return None;
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(handle.as_raw_handle(), 0, buf.as_mut_ptr(), &mut len)
    };
    if ok == 0 || len == 0 {
        return None;
    }
    let path = PathBuf::from(OsString::from_wide(&buf[..len as usize]));
    path.file_stem()
        .and_then(OsStr::to_str)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn detects_listening_tcp_sockets_for_current_process() {
        let listener_v4 = TcpListener::bind("127.0.0.1:0").expect("bind ipv4 loopback");
        let port_v4 = listener_v4.local_addr().unwrap().port();
        let pids = HashSet::from([std::process::id()]);
        let sockets = listening_tcp_sockets_for_pids(&pids);
        assert!(
            sockets.iter().any(|sock| {
                sock.pid == std::process::id()
                    && sock.port == port_v4
                    && sock.addr == IpAddr::V4(Ipv4Addr::LOCALHOST)
            }),
            "expected IPv4 listener on port {port_v4}, got {sockets:?}"
        );
        assert!(process_name_for_pid(std::process::id()).is_some());
    }

    fn minimal_pe64_bytes() -> Vec<u8> {
        let mut bytes = vec![0u8; 128];
        bytes[0..2].copy_from_slice(b"MZ");
        bytes[60..64].copy_from_slice(&0x40u32.to_le_bytes());
        bytes[0x40..0x44].copy_from_slice(b"PE\0\0");
        bytes[0x44..0x46].copy_from_slice(&0x8664u16.to_le_bytes());
        bytes
    }

    #[test]
    fn validates_pe_headers_and_rejects_broken_stubs() {
        let dir = tempfile::tempdir().unwrap();
        let valid = dir.path().join("valid.exe");
        std::fs::write(&valid, minimal_pe64_bytes()).unwrap();
        assert!(is_valid_pe_executable(&valid));

        let empty = dir.path().join("empty.exe");
        std::fs::write(&empty, b"").unwrap();
        assert!(!is_valid_pe_executable(&empty));

        let script = dir.path().join("script.exe");
        std::fs::write(&script, b"#!/usr/bin/env node\nconsole.log('hi');\n").unwrap();
        assert!(!is_valid_pe_executable(&script));

        let mut ne16 = vec![0u8; 128];
        ne16[0..2].copy_from_slice(b"MZ");
        ne16[60..64].copy_from_slice(&0x40u32.to_le_bytes());
        ne16[0x40..0x42].copy_from_slice(b"NE");
        let ne_path = dir.path().join("legacy16.exe");
        std::fs::write(&ne_path, ne16).unwrap();
        assert!(!is_valid_pe_executable(&ne_path));
    }

    #[test]
    fn detects_broken_volta_opencode_shim_and_redirects_when_platform_binary_exists() {
        let dir = tempfile::tempdir().unwrap();
        let volta = dir.path().join("Volta");
        let bin = volta.join("bin");
        let user_bins = volta.join("tools/user/bins");
        let pkg_root = volta.join("tools/image/packages/@opencode/cli");
        let pkg_dir = pkg_root.join("node_modules/@opencode/cli");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&user_bins).unwrap();
        std::fs::create_dir_all(pkg_dir.join("bin")).unwrap();

        let shim_exe = bin.join("opencode.exe");
        std::fs::write(&shim_exe, minimal_pe64_bytes()).unwrap();
        std::fs::write(
            user_bins.join("opencode.json"),
            r#"{"name":"opencode","package":"@opencode/cli"}"#,
        )
        .unwrap();
        std::fs::write(
            pkg_dir.join("package.json"),
            r#"{"name":"@opencode/cli","bin":{"opencode":"bin/opencode.exe"}}"#,
        )
        .unwrap();
        // Broken non-PE placeholder file, matching Windows "Unsupported 16-Bit Application" error.
        std::fs::write(pkg_dir.join("bin/opencode.exe"), b"not a pe binary").unwrap();

        assert_eq!(
            inspect_volta_shim(&shim_exe, true),
            VoltaShimResolution::Broken
        );

        // If a healthy v2 platform binary exists alongside in the package image, redirect to it.
        let platform_bin = pkg_root.join("node_modules/@opencode/cli-windows-x64/bin/opencode.exe");
        std::fs::create_dir_all(platform_bin.parent().unwrap()).unwrap();
        std::fs::write(&platform_bin, minimal_pe64_bytes()).unwrap();
        assert_eq!(
            inspect_volta_shim(&shim_exe, true),
            VoltaShimResolution::Redirect(platform_bin)
        );
    }

    #[test]
    fn opencode_npm_prefers_v2_package_and_falls_back_to_legacy() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path();

        let legacy_dir = prefix.join("node_modules/opencode-ai");
        std::fs::create_dir_all(legacy_dir.join("bin")).unwrap();
        std::fs::write(legacy_dir.join("package.json"), r#"{"version":"1.19.6"}"#).unwrap();
        let legacy_exe = legacy_dir.join("bin/opencode.exe");
        std::fs::write(&legacy_exe, minimal_pe64_bytes()).unwrap();

        assert_eq!(opencode_npm_package_dir(prefix), legacy_dir);
        assert_eq!(find_valid_opencode_in_prefix(prefix), Some(legacy_exe));

        let v2_dir = prefix.join("node_modules/@opencode/cli");
        std::fs::create_dir_all(v2_dir.join("bin")).unwrap();
        std::fs::write(v2_dir.join("package.json"), r#"{"version":"2.6.7"}"#).unwrap();
        let v2_exe = v2_dir.join("bin/opencode.exe");
        std::fs::write(&v2_exe, minimal_pe64_bytes()).unwrap();

        assert_eq!(opencode_npm_package_dir(prefix), v2_dir);
        assert_eq!(find_valid_opencode_in_prefix(prefix), Some(v2_exe));
    }

    #[test]
    fn resolves_cmd_shims_to_exe_or_js_and_rejects_broken_exe_targets() {
        let dir = tempfile::tempdir().unwrap();
        let good_exe = dir
            .path()
            .join("node_modules/@opencode/cli/bin/opencode.exe");
        std::fs::create_dir_all(good_exe.parent().unwrap()).unwrap();
        std::fs::write(&good_exe, minimal_pe64_bytes()).unwrap();

        let shim = dir.path().join("opencode.cmd");
        std::fs::write(
            &shim,
            "@ECHO off\r\n\"%dp0%\\node_modules\\@opencode\\cli\\bin\\opencode.exe\" %*\r\n",
        )
        .unwrap();
        match resolve_cmd_shim(&shim) {
            ShimTarget::Exe(path) => assert_eq!(path, good_exe),
            _ => panic!("expected valid exe target"),
        }

        // Corrupt the exe target -> must report Broken rather than invoking cmd.exe.
        std::fs::write(&good_exe, b"corrupt stub").unwrap();
        assert!(matches!(resolve_cmd_shim(&shim), ShimTarget::Broken));

        let js_entry = dir.path().join("node_modules/@openai/codex/bin/codex.js");
        std::fs::create_dir_all(js_entry.parent().unwrap()).unwrap();
        std::fs::write(&js_entry, b"#!/usr/bin/env node\nconsole.log('ok');\n").unwrap();
        let codex_shim = dir.path().join("codex.cmd");
        std::fs::write(
            &codex_shim,
            "@ECHO off\r\n\"%_prog%\" \"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n",
        )
        .unwrap();
        match resolve_cmd_shim(&codex_shim) {
            ShimTarget::NodeScript(path) => assert_eq!(path, js_entry),
            _ => panic!("expected node script target"),
        }
    }

    #[test]
    fn redacts_sensitive_tokens_and_expands_env_vars() {
        let redacted = redact_sensitive_text(
            "Authorization: Bearer eyJhbGciOi.secret.token api_key=sk-proj-1234567890abcdef",
        );
        assert!(!redacted.contains("eyJhbGciOi"));
        assert!(!redacted.contains("sk-proj-1234567890abcdef"));
        assert!(redacted.contains("[REDACTED]"));

        let expanded = expand_windows_env_vars(r"%USERPROFILE%\.opencode\bin");
        assert!(!expanded.contains("%USERPROFILE%"));
        assert!(expanded.ends_with(r"\.opencode\bin"));
    }
}
