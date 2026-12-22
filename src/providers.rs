use crate::{agent::Agent, antigravity, codex_chat, command};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    process::{Command, Stdio},
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Installation {
    Missing,
    Managed,
    External,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub installation: Installation,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub signed_in: Option<bool>,
    #[serde(default)]
    pub identity: Option<Identity>,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub groups: Vec<QuotaGroup>,
    #[serde(default)]
    pub credits: Option<String>,
    #[serde(default)]
    pub reset_credits: u64,
    #[serde(default)]
    pub resets: Vec<ResetCredit>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetCredit {
    pub id: String,
    pub granted: DateTime<Utc>,
    #[serde(default)]
    pub expires: Option<DateTime<Utc>>,
}

impl ResetCredit {
    fn parse(entry: &Value) -> Option<Self> {
        if entry["status"] != "available" || entry["resetType"] != "codexRateLimits" {
            return None;
        }
        Some(Self {
            id: entry["id"].as_str().filter(|id| !id.is_empty())?.to_owned(),
            granted: DateTime::from_timestamp(entry["grantedAt"].as_i64()?, 0)?,
            expires: match entry.get("expiresAt")? {
                Value::Null => None,
                value => Some(DateTime::from_timestamp(value.as_i64()?, 0)?),
            },
        })
    }

    pub fn valid(&self) -> bool {
        self.expires.is_none_or(|time| time > Utc::now())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Identity {
    Email(String),
    ApiKey,
    Label(String),
}

impl Identity {
    pub fn label(&self) -> &str {
        match self {
            Self::Email(email) => email,
            Self::ApiKey => "API Key",
            Self::Label(text) => text,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaGroup {
    pub name: String,
    #[serde(default)]
    pub windows: Vec<Quota>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Quota {
    pub label: String,
    pub remaining: f32,
    #[serde(default)]
    pub resets_at: Option<DateTime<Utc>>,
}

impl Status {
    fn new(installation: Installation) -> Self {
        Self {
            installation,
            version: None,
            signed_in: None,
            identity: None,
            plan: None,
            groups: Vec::new(),
            credits: None,
            reset_credits: 0,
            resets: Vec::new(),
        }
    }

    fn read_codex(&mut self, account: &Value, limits: Option<&Value>) {
        self.signed_in = Some(!account.is_null());
        if account["type"] == "apiKey" {
            self.identity = Some(Identity::ApiKey);
            return;
        }
        if account["type"] == "customProvider" {
            self.identity = Some(
                match account["provider"]
                    .as_str()
                    .filter(|provider| !provider.is_empty())
                {
                    Some(provider) => Identity::Label(format!("自定义模型源 · {provider}")),
                    None => Identity::Label("自定义模型源".into()),
                },
            );
        } else {
            self.identity = account["email"]
                .as_str()
                .map(|email| Identity::Email(email.to_owned()));
        }
        self.plan = account["planType"]
            .as_str()
            .or_else(|| limits.and_then(|l| l["rateLimits"]["planType"].as_str()))
            .filter(|plan| !plan.is_empty() && *plan != "unknown")
            .map(|plan| {
                let mut name = plan.to_owned();
                if let Some(initial) = name.get_mut(..1) {
                    initial.make_ascii_uppercase();
                }
                format!("ChatGPT {name}")
            });
        let Some(limits) = limits else { return };
        let credits = &limits["rateLimits"]["credits"];
        self.credits = if credits["unlimited"] == true {
            Some("不限量".into())
        } else if credits["hasCredits"] == true {
            credits["balance"].as_str().map(str::to_owned)
        } else {
            None
        };
        self.reset_credits = limits["rateLimitResetCredits"]["availableCount"]
            .as_u64()
            .unwrap_or(0);
        if self.reset_credits > 0
            && let Some(entries) = limits["rateLimitResetCredits"]["credits"].as_array()
        {
            self.resets = entries
                .iter()
                .filter_map(ResetCredit::parse)
                .filter(ResetCredit::valid)
                .collect();
            self.resets
                .sort_by_key(|credit| (credit.expires.is_none(), credit.expires));
        }
        if let Some(entries) = limits["rateLimitsByLimitId"]
            .as_object()
            .filter(|map| !map.is_empty())
        {
            for (id, entry) in entries {
                self.add_codex_group(id, entry);
            }
        } else {
            self.add_codex_group("codex", &limits["rateLimits"]);
        }
    }

    fn add_codex_group(&mut self, id: &str, entry: &Value) {
        let windows: Vec<_> = ["primary", "secondary"]
            .into_iter()
            .filter_map(|key| {
                let window = &entry[key];
                let used = window["usedPercent"].as_f64()?;
                let label = match window["windowDurationMins"].as_u64() {
                    Some(10080) => "每周".into(),
                    Some(1440) => "每日".into(),
                    Some(mins) if mins % 60 == 0 => format!("{} 小时", mins / 60),
                    Some(mins) => format!("{mins} 分钟"),
                    None if key == "primary" => "主要额度".into(),
                    None => "附加额度".into(),
                };
                Some(Quota {
                    label,
                    remaining: (100. - used).clamp(0., 100.) as f32,
                    resets_at: window["resetsAt"]
                        .as_i64()
                        .and_then(|time| DateTime::from_timestamp(time, 0)),
                })
            })
            .collect();
        if !windows.is_empty() {
            let name = entry["limitName"].as_str().unwrap_or(if id == "codex" {
                "通用额度"
            } else {
                id
            });
            self.groups.push(QuotaGroup {
                name: name.into(),
                windows,
            });
        }
    }

    fn read_agy_usage(&mut self, result: &Value) {
        let Some(groups) = result["command"]["data"]["groups"].as_array() else {
            return;
        };
        for group in groups {
            let Some(buckets) = group["buckets"].as_array() else {
                continue;
            };
            let mut windows: Vec<_> = buckets
                .iter()
                .filter_map(|bucket| {
                    let remaining = bucket["remaining_fraction"].as_f64()?;
                    let label = match bucket["window"].as_str() {
                        Some("5h") => "5 小时",
                        Some("weekly") => "每周",
                        _ => bucket["name"].as_str()?,
                    };
                    Some(Quota {
                        label: label.into(),
                        remaining: (remaining.clamp(0., 1.) * 100.) as f32,
                        resets_at: bucket["reset_time"]
                            .as_str()
                            .and_then(|time| time.parse().ok()),
                    })
                })
                .collect();
            if !windows.is_empty() {
                windows.sort_by_key(|quota| quota.label == "每周");
                let name = match group["name"].as_str() {
                    Some("Gemini Models") => "Gemini",
                    Some("Claude and GPT models") => "Claude / GPT",
                    Some(name) => name,
                    None => "Antigravity",
                };
                self.groups.push(QuotaGroup {
                    name: name.into(),
                    windows,
                });
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Install,
    Update,
    Uninstall,
    Login,
    Logout,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::Install => "安装",
            Self::Update => "更新",
            Self::Uninstall => "卸载",
            Self::Login => "登录",
            Self::Logout => "注销",
        }
    }
}

pub fn npm_package_name(agent: Agent) -> Option<&'static str> {
    match agent {
        Agent::AntigravityChat => None,
        Agent::CodexChat => Some("@openai/codex"),
        Agent::OpenCodeChat => Some("opencode-ai"),
        Agent::CodeBuddyChat => Some("@tencent-ai/codebuddy-code"),
        Agent::PiChat => Some(command::PI_NPM_PACKAGE),
    }
}

pub fn format_version_tag(version: &str) -> String {
    format!("v{}", crate::updater::trim_v(version))
}

pub fn is_newer_version(latest: &str, current: &str) -> bool {
    crate::updater::compare_versions(latest, current) == std::cmp::Ordering::Greater
}

pub fn local_version(agent: Agent) -> Option<String> {
    match agent {
        Agent::AntigravityChat => {
            let installed = antigravity::installed().ok()?;
            probe_cli_version(command::command(&installed.path))
        }
        Agent::CodexChat => {
            if command::executable("codex.exe").is_ok() {
                command::codex_command().ok().and_then(probe_cli_version)
            } else {
                command::codex_npm_prefix()
                    .ok()
                    .and_then(|prefix| {
                        read_npm_package_version(&command::codex_npm_package_dir(&prefix))
                    })
                    .or_else(|| command::codex_command().ok().and_then(probe_cli_version))
            }
        }
        Agent::OpenCodeChat => {
            if command::executable("opencode.exe").is_ok() {
                command::opencode_command().ok().and_then(probe_cli_version)
            } else {
                command::opencode_npm_prefix()
                    .ok()
                    .and_then(|prefix| {
                        read_npm_package_version(&command::opencode_npm_package_dir(&prefix))
                    })
                    .or_else(|| command::opencode_command().ok().and_then(probe_cli_version))
            }
        }
        Agent::CodeBuddyChat => {
            if command::executable("codebuddy.exe").is_ok() {
                command::codebuddy_command()
                    .ok()
                    .and_then(probe_cli_version)
            } else {
                command::codebuddy_npm_prefix()
                    .ok()
                    .and_then(|prefix| {
                        read_npm_package_version(&command::codebuddy_npm_package_dir(&prefix))
                    })
                    .or_else(|| {
                        command::codebuddy_command()
                            .ok()
                            .and_then(probe_cli_version)
                    })
            }
        }
        Agent::PiChat => {
            if command::executable("pi.exe").is_ok() {
                command::pi_command().ok().and_then(probe_cli_version)
            } else {
                command::pi_npm_prefix()
                    .ok()
                    .and_then(|prefix| {
                        read_npm_package_version(&command::pi_npm_package_dir(&prefix))
                    })
                    .or_else(|| command::pi_command().ok().and_then(probe_cli_version))
            }
        }
    }
}

pub fn check_latest_version(agent: Agent) -> Result<String> {
    match agent {
        Agent::AntigravityChat => antigravity::latest_version(),
        _ => {
            let package = npm_package_name(agent).context("该供应商不支持自动版本检测")?;
            npm_latest_version(package)
        }
    }
}

pub fn status(agent: Agent) -> Status {
    match agent {
        Agent::CodexChat => {
            let installation = if command::executable("codex.exe").is_ok() {
                Installation::External
            } else if command::codex_command().is_ok() {
                Installation::Managed
            } else {
                return Status::new(Installation::Missing);
            };
            let mut status = Status::new(installation);
            status.version = local_version(Agent::CodexChat);
            if let Ok((account, limits)) = codex_chat::probe_account() {
                status.read_codex(&account, limits.as_ref());
            }
            status
        }
        Agent::AntigravityChat => {
            let Ok(installed) = antigravity::installed() else {
                return Status::new(Installation::Missing);
            };
            let mut status = Status::new(Installation::Managed);
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return status;
            };
            let output = |args: &[&str]| {
                let mut cmd = tokio::process::Command::from(command::command(&installed.path));
                cmd.args(args).stdin(Stdio::null()).kill_on_drop(true);
                runtime.block_on(async {
                    tokio::time::timeout(Duration::from_secs(12), cmd.output())
                        .await
                        .ok()?
                        .ok()
                })
            };
            if let Some(version_out) = output(&["--version"])
                && version_out.status.success()
            {
                status.version = extract_semver(&String::from_utf8_lossy(&version_out.stdout));
            }
            if let Some(login) = output(&["login", "--status"]) {
                status.signed_in = match login.status.code() {
                    Some(0) => Some(true),
                    Some(1) => Some(false),
                    _ => None,
                };
                if login.status.success() {
                    status.identity = String::from_utf8_lossy(&login.stdout)
                        .split_whitespace()
                        .find(|word| word.contains('@'))
                        .map(|email| Identity::Email(email.to_owned()));
                    if let Some(usage) = output(&["usage", "--json"])
                        && usage.status.success()
                        && let Ok(result) = serde_json::from_slice(&usage.stdout)
                    {
                        status.read_agy_usage(&result);
                    }
                }
            }
            status
        }
        Agent::OpenCodeChat => probe_opencode(),
        Agent::CodeBuddyChat => probe_codebuddy(),
        Agent::PiChat => probe_pi(),
    }
}

pub fn perform(agent: Agent, action: Action) -> Result<()> {
    match (agent, action) {
        (Agent::CodexChat, Action::Install) => {
            npm_package("install", &command::npm_global_prefix()?, "@openai/codex")
        }
        (Agent::CodexChat, Action::Update) => update_npm_provider(
            agent,
            "codex.exe",
            command::codex_npm_prefix().ok(),
            "@openai/codex",
            None,
        ),
        (Agent::CodexChat, Action::Uninstall) => {
            npm_package("uninstall", &command::codex_npm_prefix()?, "@openai/codex")
        }
        (Agent::AntigravityChat, Action::Install) => antigravity::install(),
        (Agent::AntigravityChat, Action::Update) => antigravity::update(),
        (Agent::AntigravityChat, Action::Uninstall) => antigravity::uninstall(),
        (Agent::OpenCodeChat, Action::Install) => {
            npm_package("install", &command::npm_global_prefix()?, "opencode-ai")
        }
        (Agent::OpenCodeChat, Action::Update) => update_npm_provider(
            agent,
            "opencode.exe",
            command::opencode_npm_prefix().ok(),
            "opencode-ai",
            None,
        ),
        (Agent::OpenCodeChat, Action::Uninstall) => {
            npm_package("uninstall", &command::opencode_npm_prefix()?, "opencode-ai")
        }
        (Agent::CodeBuddyChat, Action::Install) => npm_package(
            "install",
            &command::npm_global_prefix()?,
            "@tencent-ai/codebuddy-code",
        ),
        (Agent::CodeBuddyChat, Action::Update) => update_npm_provider(
            agent,
            "codebuddy.exe",
            command::codebuddy_npm_prefix().ok(),
            "@tencent-ai/codebuddy-code",
            None,
        ),
        (Agent::CodeBuddyChat, Action::Uninstall) => npm_package(
            "uninstall",
            &command::codebuddy_npm_prefix()?,
            "@tencent-ai/codebuddy-code",
        ),
        (Agent::PiChat, Action::Install) => {
            let prefix = command::npm_global_prefix()?;
            remove_legacy_pi_if_present(&prefix);
            npm_package("install", &prefix, command::PI_NPM_PACKAGE)
        }
        (Agent::PiChat, Action::Update) => update_npm_provider(
            agent,
            "pi.exe",
            command::pi_npm_prefix().ok(),
            command::PI_NPM_PACKAGE,
            Some(command::PI_LEGACY_NPM_PACKAGE),
        ),
        (Agent::PiChat, Action::Uninstall) => {
            let prefix = command::pi_npm_prefix()?;
            let mut removed = false;
            for pkg in [command::PI_NPM_PACKAGE, command::PI_LEGACY_NPM_PACKAGE] {
                let dir = prefix.join("node_modules").join(pkg);
                if dir.exists() {
                    npm_package("uninstall", &prefix, pkg)?;
                    removed = true;
                }
            }
            if !removed {
                npm_package("uninstall", &prefix, command::PI_NPM_PACKAGE)?;
            }
            Ok(())
        }
        (Agent::CodexChat, Action::Login | Action::Logout) => {
            authenticate(&mut command::codex_command()?, action)
        }
        (Agent::AntigravityChat, Action::Login | Action::Logout) => {
            let installed = antigravity::installed()?;
            authenticate(&mut command::command(&installed.path), action)
        }
        (Agent::OpenCodeChat, Action::Login) => {
            let mut cmd = command::opencode_command()?;
            cmd.args(["auth", "login"]);
            authenticate_in_console(agent, cmd, action)
        }
        (Agent::OpenCodeChat, Action::Logout) => {
            let mut cmd = command::opencode_command()?;
            cmd.args(["auth", "logout"]);
            authenticate_in_console(agent, cmd, action)
        }
        (Agent::CodeBuddyChat, Action::Login | Action::Logout) => {
            let cmd = command::codebuddy_command()?;
            authenticate_in_console(agent, cmd, action)
        }
        (Agent::PiChat, Action::Login | Action::Logout) => {
            let cmd = command::pi_command()?;
            authenticate_in_console(agent, cmd, action)
        }
    }
}

fn remove_legacy_pi_if_present(prefix: &std::path::Path) {
    let legacy_dir = prefix
        .join("node_modules")
        .join(command::PI_LEGACY_NPM_PACKAGE);
    if legacy_dir.exists() {
        let _ = npm_package("uninstall", prefix, command::PI_LEGACY_NPM_PACKAGE);
    }
}

fn update_npm_provider(
    agent: Agent,
    external_exe: &str,
    existing_prefix: Option<std::path::PathBuf>,
    package: &str,
    legacy_package: Option<&str>,
) -> Result<()> {
    ensure!(
        command::executable(external_exe).is_err(),
        "检测到外部安装的 {} CLI，请通过原安装渠道更新",
        agent.name()
    );
    let prefix = match existing_prefix {
        Some(prefix) => prefix,
        None => command::npm_global_prefix()?,
    };
    if let Some(legacy) = legacy_package {
        let legacy_dir = prefix.join("node_modules").join(legacy);
        if legacy_dir.exists() {
            let _ = npm_package("uninstall", &prefix, legacy);
        }
    }
    let spec = format!("{package}@latest");
    npm_package("install", &prefix, &spec)
}

fn npm_latest_version(package: &str) -> Result<String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("无法初始化版本检查运行时")?;
    let mut cmd = command::npm_command()?;
    cmd.args([
        "view",
        package,
        "version",
        "--loglevel=error",
        "--no-update-notifier",
    ]);
    let mut async_cmd = tokio::process::Command::from(cmd);
    async_cmd.stdin(Stdio::null()).kill_on_drop(true);
    let output = runtime
        .block_on(async { tokio::time::timeout(Duration::from_secs(20), async_cmd.output()).await })
        .map_err(|_| anyhow::anyhow!("检查 {package} 最新版本超时，请检查网络或 npm 镜像源"))?
        .with_context(|| format!("无法运行 npm 查询 {package} 版本"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let cause = stderr
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("npm 查询失败");
        anyhow::bail!("查询 {package} 最新版本失败：{cause}");
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .rev()
        .find_map(extract_semver)
        .or_else(|| extract_semver(&stdout))
        .with_context(|| format!("无法解析 {package} 返回的版本号：{}", stdout.trim()))
}

fn read_npm_package_version(package_dir: &std::path::Path) -> Option<String> {
    let json = command::read_json::<Value>(&package_dir.join("package.json")).ok()?;
    let raw = json.get("version").and_then(Value::as_str)?;
    extract_semver(raw)
}

fn npm_package(verb: &str, prefix: &std::path::Path, package: &str) -> Result<()> {
    command::run(
        command::npm_command()?
            .args([verb, "--global", "--prefix"])
            .arg(prefix)
            .arg(package),
        None,
        &[0],
    )?;
    Ok(())
}

fn probe_cli_version(mut cmd: Command) -> Option<String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    cmd.arg("--version");
    let mut async_cmd = tokio::process::Command::from(cmd);
    async_cmd.stdin(Stdio::null()).kill_on_drop(true);
    let output = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(8), async_cmd.output())
            .await
            .ok()?
            .ok()
    })?;
    if !output.status.success() {
        return None;
    }
    extract_semver(&String::from_utf8_lossy(&output.stdout))
}

fn extract_semver(raw: &str) -> Option<String> {
    for token in raw.split_whitespace() {
        let cleaned = token
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-' && c != '+');
        let bare = cleaned
            .strip_prefix('v')
            .or_else(|| cleaned.strip_prefix('V'))
            .unwrap_or(cleaned);
        if bare.chars().next().is_some_and(|c| c.is_ascii_digit()) && bare.contains('.') {
            return Some(bare.to_owned());
        }
    }
    None
}

#[cfg(test)]
fn extract_version_label(raw: &str) -> Option<String> {
    extract_semver(raw).map(|v| format_version_tag(&v))
}

fn count_opencode_auth_providers(auth_json: &Value) -> usize {
    auth_json
        .as_object()
        .map(|obj| {
            obj.values()
                .filter(|v| !v.is_null() && v.as_object().is_none_or(|m| !m.is_empty()))
                .count()
        })
        .unwrap_or(0)
}

fn probe_opencode() -> Status {
    let installation = if command::executable("opencode.exe").is_ok() {
        Installation::External
    } else if command::opencode_command().is_ok() {
        Installation::Managed
    } else {
        return Status::new(Installation::Missing);
    };
    let mut status = Status::new(installation);
    status.version = local_version(Agent::OpenCodeChat);
    let home = std::env::var_os("USERPROFILE").map(std::path::PathBuf::from);
    let appdata = std::env::var_os("APPDATA").map(std::path::PathBuf::from);
    let auth_candidates = [
        home.as_ref()
            .map(|h| h.join(".local/share/opencode/auth.json")),
        appdata.as_ref().map(|a| a.join("opencode/auth.json")),
    ];
    let configured_count = auth_candidates
        .into_iter()
        .flatten()
        .find_map(|path| command::read_json::<Value>(&path).ok())
        .map(|json| count_opencode_auth_providers(&json))
        .unwrap_or(0);
    if configured_count > 0 {
        status.signed_in = Some(true);
        status.identity = Some(Identity::Label(format!(
            "已配置 {configured_count} 个模型认证"
        )));
    } else if [
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "GEMINI_API_KEY",
        "DEEPSEEK_API_KEY",
        "OPENROUTER_API_KEY",
    ]
    .iter()
    .any(|key| std::env::var(key).is_ok_and(|val| !val.trim().is_empty()))
    {
        status.signed_in = Some(true);
        status.identity = Some(Identity::ApiKey);
    } else {
        status.signed_in = Some(false);
    }
    status
}

fn codebuddy_auth_id() -> String {
    if let Ok(prefix) = command::codebuddy_npm_prefix() {
        let product = command::codebuddy_npm_package_dir(&prefix).join("product.json");
        if let Ok(json) = command::read_json::<Value>(&product)
            && let Some(id) = json
                .pointer("/authentication/id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            return id.to_owned();
        }
    }
    "Tencent-Cloud.coding-copilot".to_owned()
}

fn codebuddy_logout_marker(auth_path: &std::path::Path) -> std::path::PathBuf {
    let mut name = auth_path.as_os_str().to_os_string();
    name.push(".logged-out");
    std::path::PathBuf::from(name)
}

fn is_codebuddy_token_expired(auth: &Value, now_ms: i64) -> bool {
    if let Some(exp) = auth.get("refreshExpiresAt").and_then(Value::as_i64)
        && exp > 0
        && now_ms >= exp
    {
        return true;
    }
    let has_refresh_token = auth
        .get("refreshToken")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if !has_refresh_token
        && let Some(exp) = auth.get("expiresAt").and_then(Value::as_i64)
        && exp > 0
        && now_ms >= exp
    {
        return true;
    }
    false
}

fn parse_codebuddy_auth_info(json: &Value, now_ms: i64) -> Option<String> {
    let auth = json.get("auth")?;
    let token = auth
        .get("accessToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let _ = token;
    if is_codebuddy_token_expired(auth, now_ms) {
        return None;
    }
    let non_empty = |ptr: &str| {
        json.pointer(ptr)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let name = non_empty("/account/displayName")
        .or_else(|| non_empty("/account/nickname"))
        .or_else(|| non_empty("/account/enterpriseUserName"))
        .or_else(|| non_empty("/account/uid"));
    let enterprise = non_empty("/account/enterpriseName");
    match (name, enterprise) {
        (Some(name), Some(ent)) if !name.eq_ignore_ascii_case(ent) => {
            Some(format!("{name} · {ent}"))
        }
        (Some(name), _) => Some(name.to_owned()),
        (None, Some(ent)) => Some(ent.to_owned()),
        (None, None) => Some("已登录".to_owned()),
    }
}

fn read_codebuddy_auth_file(path: &std::path::Path) -> Option<String> {
    if !path.is_file() || codebuddy_logout_marker(path).exists() {
        return None;
    }
    let json = command::read_json::<Value>(path).ok()?;
    parse_codebuddy_auth_info(&json, Utc::now().timestamp_millis())
}

fn probe_codebuddy() -> Status {
    let installation = if command::executable("codebuddy.exe").is_ok() {
        Installation::External
    } else if command::codebuddy_command().is_ok() {
        Installation::Managed
    } else {
        return Status::new(Installation::Missing);
    };
    let mut status = Status::new(installation);
    status.version = local_version(Agent::CodeBuddyChat);
    if ["CODEBUDDY_API_KEY", "CODEBUDDY_AUTH_TOKEN"]
        .iter()
        .any(|key| std::env::var(key).is_ok_and(|val| !val.trim().is_empty()))
    {
        status.signed_in = Some(true);
        status.identity = Some(Identity::ApiKey);
        return status;
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from) {
        let auth_file = local_app_data
            .join("CodeBuddyExtension/Data/Public/auth")
            .join(format!("{}.info", codebuddy_auth_id()));
        if let Some(label) = read_codebuddy_auth_file(&auth_file) {
            status.signed_in = Some(true);
            status.identity = Some(Identity::Label(label));
            return status;
        }
    }
    let home = std::env::var_os("USERPROFILE").map(std::path::PathBuf::from);
    let has_legacy_auth = home.as_ref().is_some_and(|h| {
        let dir = h.join(".codebuddy");
        [
            "auth.json",
            "credentials.json",
            "session.json",
            "token.json",
        ]
        .iter()
        .any(|name| {
            std::fs::metadata(dir.join(name))
                .map(|m| m.len() > 2)
                .unwrap_or(false)
        })
    });
    if has_legacy_auth {
        status.signed_in = Some(true);
        status.identity = Some(Identity::Label("已配置本地凭据".into()));
    } else {
        status.signed_in = Some(false);
    }
    status
}

pub(crate) fn pi_agent_dir() -> Option<std::path::PathBuf> {
    if let Ok(dir) = std::env::var("PI_CODING_AGENT_DIR")
        && !dir.trim().is_empty()
    {
        return Some(std::path::PathBuf::from(dir));
    }
    std::env::var_os("USERPROFILE").map(|h| std::path::PathBuf::from(h).join(".pi/agent"))
}

fn count_pi_custom_providers(models_json: &Value) -> usize {
    models_json
        .get("providers")
        .and_then(Value::as_object)
        .map(|obj| {
            obj.values()
                .filter(|v| !v.is_null() && v.as_object().is_none_or(|m| !m.is_empty()))
                .count()
        })
        .unwrap_or(0)
}

fn has_pi_env_api_key() -> bool {
    [
        "DEEPSEEK_API_KEY",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "GEMINI_API_KEY",
        "OPENROUTER_API_KEY",
        "MISTRAL_API_KEY",
        "GROQ_API_KEY",
        "XAI_API_KEY",
        "KIMI_API_KEY",
        "MINIMAX_API_KEY",
        "MINIMAX_CN_API_KEY",
        "ZAI_API_KEY",
        "XIAOMI_API_KEY",
    ]
    .iter()
    .any(|key| std::env::var(key).is_ok_and(|val| !val.trim().is_empty()))
}

fn probe_pi() -> Status {
    let installation = if command::executable("pi.exe").is_ok() {
        Installation::External
    } else if command::pi_command().is_ok() {
        Installation::Managed
    } else {
        return Status::new(Installation::Missing);
    };
    let mut status = Status::new(installation);
    status.version = local_version(Agent::PiChat);
    let dir = pi_agent_dir();
    let auth_count = dir
        .as_ref()
        .and_then(|d| command::read_json::<Value>(&d.join("auth.json")).ok())
        .map(|json| count_opencode_auth_providers(&json))
        .unwrap_or(0);
    let custom_count = dir
        .as_ref()
        .and_then(|d| command::read_json::<Value>(&d.join("models.json")).ok())
        .map(|json| count_pi_custom_providers(&json))
        .unwrap_or(0);
    let total_configured = auth_count + custom_count;
    if total_configured > 0 {
        status.signed_in = Some(true);
        status.identity = Some(Identity::Label(format!(
            "已配置 {total_configured} 个模型源"
        )));
    } else if has_pi_env_api_key() {
        status.signed_in = Some(true);
        status.identity = Some(Identity::ApiKey);
    } else {
        status.signed_in = Some(false);
    }
    status
}

fn fast_auth_snapshot(
    agent: Agent,
    codebuddy_id: Option<&str>,
) -> (Option<bool>, Option<std::time::SystemTime>) {
    match agent {
        Agent::CodeBuddyChat => {
            if ["CODEBUDDY_API_KEY", "CODEBUDDY_AUTH_TOKEN"]
                .iter()
                .any(|key| std::env::var(key).is_ok_and(|val| !val.trim().is_empty()))
            {
                return (Some(true), None);
            }
            if let Some(local_app_data) =
                std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from)
            {
                let id = codebuddy_id.unwrap_or("Tencent-Cloud.coding-copilot");
                let auth_file = local_app_data
                    .join("CodeBuddyExtension/Data/Public/auth")
                    .join(format!("{id}.info"));
                let mtime = std::fs::metadata(&auth_file)
                    .and_then(|m| m.modified())
                    .ok();
                let logout_mtime = std::fs::metadata(codebuddy_logout_marker(&auth_file))
                    .and_then(|m| m.modified())
                    .ok();
                if read_codebuddy_auth_file(&auth_file).is_some() {
                    return (Some(true), mtime);
                }
                return (Some(false), logout_mtime.or(mtime));
            }
            (Some(false), None)
        }
        Agent::OpenCodeChat => {
            let home = std::env::var_os("USERPROFILE").map(std::path::PathBuf::from);
            let appdata = std::env::var_os("APPDATA").map(std::path::PathBuf::from);
            let candidates = [
                home.as_ref()
                    .map(|h| h.join(".local/share/opencode/auth.json")),
                appdata.as_ref().map(|a| a.join("opencode/auth.json")),
            ];
            for path in candidates.into_iter().flatten() {
                if let Ok(json) = command::read_json::<Value>(&path) {
                    let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
                    let signed = count_opencode_auth_providers(&json) > 0;
                    return (Some(signed), mtime);
                }
            }
            (Some(false), None)
        }
        Agent::PiChat => {
            if let Some(dir) = pi_agent_dir() {
                let auth_path = dir.join("auth.json");
                let auth_mtime = std::fs::metadata(&auth_path)
                    .and_then(|m| m.modified())
                    .ok();
                let auth_count = command::read_json::<Value>(&auth_path)
                    .ok()
                    .map(|json| count_opencode_auth_providers(&json))
                    .unwrap_or(0);
                let custom_count = command::read_json::<Value>(&dir.join("models.json"))
                    .ok()
                    .map(|json| count_pi_custom_providers(&json))
                    .unwrap_or(0);
                if auth_count + custom_count > 0 || has_pi_env_api_key() {
                    return (Some(true), auth_mtime);
                }
                return (Some(false), auth_mtime);
            }
            (Some(has_pi_env_api_key()), None)
        }
        _ => (None, None),
    }
}

fn authenticate_in_console(agent: Agent, cmd: Command, action: Action) -> Result<()> {
    let (title, banner) = match (agent, action) {
        (Agent::CodeBuddyChat, Action::Login) => (
            "CodeBuddy 登录",
            "提示：请在 CodeBuddy 终端中输入 /login 完成登录，认证成功后将自动关闭此窗口。",
        ),
        (Agent::CodeBuddyChat, Action::Logout) => (
            "CodeBuddy 退出登录",
            "提示：请在 CodeBuddy 终端中输入 /logout 退出登录，完成后将自动关闭此窗口。",
        ),
        (Agent::OpenCodeChat, Action::Login) => (
            "OpenCode 登录配置",
            "提示：请在终端中完成模型认证配置，完成后将自动刷新状态。",
        ),
        (Agent::OpenCodeChat, Action::Logout) => (
            "OpenCode 退出登录",
            "提示：请在终端中移除认证配置，完成后将自动刷新状态。",
        ),
        (Agent::PiChat, Action::Login) => (
            "Pi 登录配置",
            "提示：请在 Pi 终端中输入 /login 选择模型源（如 DeepSeek）完成配置，成功后将自动关闭此窗口。",
        ),
        (Agent::PiChat, Action::Logout) => (
            "Pi 退出登录",
            "提示：请在 Pi 终端中输入 /logout 移除认证配置，完成后将自动关闭此窗口。",
        ),
        _ => ("供应商认证", "请在终端中完成操作后关闭此窗口。"),
    };
    let cb_id = (agent == Agent::CodeBuddyChat).then(codebuddy_auth_id);
    let (initial_signed_in, initial_mtime) = fast_auth_snapshot(agent, cb_id.as_deref());
    let outcome = command::run_interactive_console(cmd, title, banner, || {
        let (signed_in, mtime) = fast_auth_snapshot(agent, cb_id.as_deref());
        match action {
            Action::Login => {
                signed_in == Some(true)
                    && (initial_signed_in != Some(true) || mtime != initial_mtime)
            }
            Action::Logout => {
                signed_in == Some(false)
                    && (initial_signed_in != Some(false) || mtime != initial_mtime)
            }
            Action::Install | Action::Update | Action::Uninstall => false,
        }
    })
    .context("无法打开终端窗口完成供应商认证")?;
    if matches!(outcome, command::InteractiveConsoleOutcome::Completed) {
        return Ok(());
    }
    let command::InteractiveConsoleOutcome::Exited(exit_status) = outcome else {
        unreachable!();
    };
    let signed_in = status(agent).signed_in;
    match action {
        Action::Login => {
            if signed_in == Some(true) {
                return Ok(());
            }
            if exit_status.success() {
                anyhow::bail!("尚未检测到登录凭据，请确认已在终端完成认证");
            }
        }
        Action::Logout => {
            if signed_in == Some(false) || exit_status.success() {
                return Ok(());
            }
        }
        Action::Install | Action::Update | Action::Uninstall => {}
    }
    anyhow::bail!(
        "供应商未完成{}（{}）",
        action.label(),
        exit_status.code().unwrap_or(-1)
    );
}

fn account_command(command: &mut Command) -> &mut Command {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
}

fn authenticate(command: &mut Command, action: Action) -> Result<()> {
    let verb = if action == Action::Login {
        "login"
    } else {
        "logout"
    };
    let status = account_command(command.arg(verb))
        .status()
        .context("无法启动供应商的账号命令")?;
    ensure!(
        status.success(),
        "供应商未完成{}（{}）",
        action.label(),
        status.code().unwrap_or(-1)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_shows_remaining_and_counts_shared_limits_once() {
        let mut status = Status::new(Installation::Managed);
        let account = json!({"type":"chatgpt","email":"user@example.org","planType":"plus"});
        let rate = json!({
            "primary":{"usedPercent":83,"windowDurationMins":300,"resetsAt":1800000000},
            "secondary":{"usedPercent":100,"windowDurationMins":10080},
            "credits":{"hasCredits":true,"balance":"12.50"}
        });
        let limits = json!({
            "rateLimits":rate,
            "rateLimitsByLimitId":{"codex":rate},
            "rateLimitResetCredits":{"availableCount":1}
        });
        status.read_codex(&account, Some(&limits));
        assert_eq!(status.identity.unwrap().label(), "user@example.org");
        assert_eq!(status.plan.as_deref(), Some("ChatGPT Plus"));
        assert_eq!(status.groups.len(), 1);
        let windows = &status.groups[0].windows;
        assert_eq!(windows[0].remaining, 17.);
        assert_eq!(windows[0].resets_at.unwrap().timestamp(), 1800000000);
        assert_eq!(windows[1].remaining, 0.);
        assert_eq!(status.credits.as_deref(), Some("12.50"));
        assert_eq!(status.reset_credits, 1);
    }

    #[test]
    fn reset_details_only_include_available_unexpired_credits_in_expiry_order() {
        let mut status = Status::new(Installation::Managed);
        let credit = |id: &str, state: &str, expiry: Option<i64>| {
            json!({
                "id":id, "resetType":"codexRateLimits", "status":state,
                "grantedAt":1700000000, "expiresAt":expiry
            })
        };
        let limits = json!({"rateLimitResetCredits":{"availableCount":2, "credits":[
            credit("permanent","available",None),
            credit("used","redeemed",None),
            credit("expired","available",Some(1700000001)),
            credit("next","available",Some(4102444800))
        ]}});
        status.read_codex(&json!({"type":"chatgpt"}), Some(&limits));
        assert_eq!(status.resets.len(), 2);
        assert_eq!(status.resets[0].id, "next");
        assert_eq!(status.resets[0].granted.timestamp(), 1700000000);
        assert!(status.resets[1].expires.is_none());
    }

    #[test]
    fn missing_quota_does_not_mean_signed_out_or_exhausted() {
        let mut status = Status::new(Installation::Managed);
        status.read_codex(&json!({"type":"chatgpt","email":"user@example.org"}), None);
        assert_eq!(status.signed_in, Some(true));
        assert!(status.groups.is_empty());
        let mut logged_out = Status::new(Installation::Managed);
        logged_out.read_codex(&Value::Null, None);
        assert_eq!(logged_out.signed_in, Some(false));
        assert!(logged_out.identity.is_none());

        let mut custom = Status::new(Installation::Managed);
        custom.read_codex(
            &json!({"type": "customProvider", "provider": "magpie"}),
            Some(&json!({
                "rateLimits": {
                    "planType": "plus",
                    "primary": {"usedPercent": 25, "windowDurationMins": 300}
                }
            })),
        );
        assert_eq!(custom.signed_in, Some(true));
        assert_eq!(custom.identity.unwrap().label(), "自定义模型源 · magpie");
        assert_eq!(custom.plan.as_deref(), Some("ChatGPT Plus"));
        assert_eq!(custom.groups.len(), 1);
        assert_eq!(custom.groups[0].windows[0].remaining, 75.);
    }

    #[test]
    fn agy_keeps_groups_and_orders_windows_without_inventing_resets() {
        let mut status = Status::new(Installation::Managed);
        status.read_agy_usage(&json!({"command":{"data":{"groups":[
            {"name":"Gemini Models","buckets":[
                {"window":"weekly","remaining_fraction":0.75},
                {"window":"5h","remaining_fraction":0.125,"reset_time":"2027-01-01T12:00:00Z"}
            ]},
            {"name":"Claude and GPT models","buckets":[
                {"window":"weekly","remaining_fraction":1},
                {"window":"5h"}
            ]}
        ]}}}));
        assert_eq!(status.groups.len(), 2);
        let windows = &status.groups[0].windows;
        assert_eq!(windows[0].remaining, 12.5);
        assert!(windows[0].resets_at.is_some());
        assert_eq!(windows[1].remaining, 75.);
        assert!(windows[1].resets_at.is_none());
        assert_eq!(status.groups[1].windows.len(), 1);
    }

    #[test]
    fn extracts_cli_version_and_counts_opencode_auth_providers() {
        assert_eq!(
            extract_version_label("opencode 1.19.6\n").as_deref(),
            Some("v1.19.6")
        );
        assert_eq!(
            extract_version_label("codebuddy v2.191.1 (Tencent)").as_deref(),
            Some("v2.191.1")
        );
        assert_eq!(extract_version_label("unknown output"), None);

        let auth = json!({
            "anthropic": {"type": "api", "key": "sk-ant-xxx"},
            "openai": {"type": "oauth", "token": "tok"},
            "empty": {},
            "removed": null
        });
        assert_eq!(count_opencode_auth_providers(&auth), 2);
        assert!(Agent::AntigravityChat.supports_quota());
        assert!(Agent::CodexChat.supports_quota());
        assert!(!Agent::OpenCodeChat.supports_quota());
        assert!(!Agent::CodeBuddyChat.supports_quota());
        assert!(!Agent::PiChat.supports_quota());

        let pi_models = json!({
            "providers": {
                "deepseek": {"baseUrl": "https://api.deepseek.com/v1"},
                "ollama": {"baseUrl": "http://localhost:11434/v1"},
                "empty": {}
            }
        });
        assert_eq!(count_pi_custom_providers(&pi_models), 2);

        assert_eq!(
            extract_semver("codex-cli 0.179.0\n").as_deref(),
            Some("0.179.0")
        );
        assert_eq!(extract_semver("1.6.1\n").as_deref(), Some("1.6.1"));
        assert_eq!(format_version_tag("v1.6.1"), "v1.6.1");
        assert_eq!(format_version_tag("1.6.1"), "v1.6.1");
        assert!(is_newer_version("2.191.3", "2.191.1"));
        assert!(is_newer_version("v1.11.0", "0.73.1"));
        assert!(!is_newer_version("1.6.1", "v1.6.1"));
        assert!(!is_newer_version("1.6.0", "1.6.1"));

        let pkg_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            pkg_dir.path().join("package.json"),
            br#"{"name":"demo","version":"2.191.1"}"#,
        )
        .unwrap();
        assert_eq!(
            read_npm_package_version(pkg_dir.path()).as_deref(),
            Some("2.191.1")
        );
    }

    #[test]
    fn parses_codebuddy_auth_info_and_respects_logout_marker() {
        let now_ms = 1_800_000_000_000_i64;
        let with_ent = json!({
            "auth": {
                "accessToken": "tok-123",
                "refreshToken": "ref-123",
                "expiresAt": now_ms - 10_000,
                "refreshExpiresAt": now_ms + 86_400_000
            },
            "account": {"displayName": "Alice", "enterpriseName": "Acme"}
        });
        assert_eq!(
            parse_codebuddy_auth_info(&with_ent, now_ms).as_deref(),
            Some("Alice · Acme")
        );

        let expired_refresh = json!({
            "auth": {
                "accessToken": "tok-123",
                "refreshToken": "ref-123",
                "expiresAt": now_ms - 100_000,
                "refreshExpiresAt": now_ms - 1_000
            },
            "account": {"displayName": "Alice"}
        });
        assert_eq!(parse_codebuddy_auth_info(&expired_refresh, now_ms), None);

        let expired_no_refresh = json!({
            "auth": {
                "accessToken": "tok-123",
                "expiresAt": now_ms - 1_000
            },
            "account": {"displayName": "Alice"}
        });
        assert_eq!(parse_codebuddy_auth_info(&expired_no_refresh, now_ms), None);

        let nick_only = json!({
            "auth": {"accessToken": "tok-123"},
            "account": {"nickname": "Bob"}
        });
        assert_eq!(
            parse_codebuddy_auth_info(&nick_only, now_ms).as_deref(),
            Some("Bob")
        );

        let empty_token = json!({
            "auth": {"accessToken": "   "},
            "account": {"nickname": "Bob"}
        });
        assert_eq!(parse_codebuddy_auth_info(&empty_token, now_ms), None);

        let temp_dir = std::env::temp_dir().join(format!("yi-cb-auth-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let auth_file = temp_dir.join("Tencent-Cloud.coding-copilot.info");
        std::fs::write(&auth_file, serde_json::to_vec(&nick_only).unwrap()).unwrap();
        assert_eq!(read_codebuddy_auth_file(&auth_file).as_deref(), Some("Bob"));

        std::fs::write(codebuddy_logout_marker(&auth_file), b"logout").unwrap();
        assert_eq!(read_codebuddy_auth_file(&auth_file), None);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
