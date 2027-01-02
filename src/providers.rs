use crate::{agent::Agent, antigravity, codex_chat, command};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant, SystemTime},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use yi_session::{i18n::t, tf};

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
    pub quota_note: Option<String>,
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
            quota_note: None,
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
                    Some(provider) => Identity::Label(tf!(
                        "Custom provider · {provider}",
                        "自定义模型源 · {provider}"
                    )),
                    None => Identity::Label(t("Custom provider", "自定义模型源").into()),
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
            Some(t("Unlimited", "不限量").into())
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
                    Some(10080) => t("Weekly", "每周").into(),
                    Some(1440) => t("Daily", "每日").into(),
                    Some(mins) if mins % 60 == 0 => tf!("{}h", "{} 小时", mins / 60),
                    Some(mins) => tf!("{mins}m", "{mins} 分钟"),
                    None if key == "primary" => t("Primary quota", "主要额度").into(),
                    None => t("Additional quota", "附加额度").into(),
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
                t("General quota", "通用额度")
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
                        Some("5h") => t("5h", "5 小时"),
                        Some("weekly") => t("Weekly", "每周"),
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
                windows.sort_by_key(|quota| quota.label == t("Weekly", "每周"));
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

    fn read_agy_usage_markdown(&mut self, markdown: &str) -> bool {
        let mut in_quota = false;
        let mut current_group: Option<String> = None;
        let mut current_windows: Vec<Quota> = Vec::new();
        let flush_group =
            |groups: &mut Vec<QuotaGroup>, group: &mut Option<String>, windows: &mut Vec<Quota>| {
                if let Some(raw_name) = group.take()
                    && !windows.is_empty()
                {
                    windows.sort_by_key(|quota| quota.label == t("Weekly", "每周"));
                    let name = match raw_name.as_str() {
                        "Gemini Models" => "Gemini",
                        "Claude and GPT models" => "Claude / GPT",
                        other => other,
                    };
                    groups.push(QuotaGroup {
                        name: name.into(),
                        windows: std::mem::take(windows),
                    });
                } else {
                    windows.clear();
                }
            };

        for raw_line in markdown.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(heading) = trimmed.strip_prefix("### ") {
                if in_quota {
                    break;
                }
                in_quota = heading.trim().eq_ignore_ascii_case("Quota");
                continue;
            }
            if !in_quota {
                continue;
            }
            let is_indented = raw_line.starts_with("  ") || raw_line.starts_with('\t');
            let Some(bullet) = trimmed
                .strip_prefix("- ")
                .or_else(|| trimmed.strip_prefix("* "))
                .map(str::trim)
            else {
                continue;
            };
            if !is_indented
                && let Some(inner) = bullet
                    .strip_prefix("**")
                    .and_then(|s| s.strip_suffix("**"))
                    .map(str::trim)
                && !inner.is_empty()
            {
                flush_group(&mut self.groups, &mut current_group, &mut current_windows);
                current_group = Some(inner.to_owned());
                continue;
            }
            if current_group.is_none() {
                continue;
            }
            let Some((raw_label, rest)) = bullet.split_once(':') else {
                continue;
            };
            let Some((pct_part, tail)) = rest.trim().split_once('%') else {
                continue;
            };
            let Ok(pct) = pct_part.trim().parse::<f32>() else {
                continue;
            };
            let raw_label = raw_label.trim();
            let lower_label = raw_label.to_ascii_lowercase();
            let label = if lower_label.contains("five hour")
                || lower_label.contains("5-hour")
                || lower_label == "5h"
            {
                t("5h", "5 小时")
            } else if lower_label.contains("weekly") {
                t("Weekly", "每周")
            } else {
                raw_label
            };
            let resets_at = parse_agy_markdown_reset_time(tail);
            current_windows.push(Quota {
                label: label.into(),
                remaining: pct.clamp(0., 100.),
                resets_at,
            });
        }
        flush_group(&mut self.groups, &mut current_group, &mut current_windows);
        !self.groups.is_empty()
    }

    fn read_opencode_go_usage(&mut self, result: &Value) -> bool {
        let Some(usage) = result.get("usage").and_then(Value::as_object) else {
            return false;
        };
        let windows: Vec<_> = [
            ("rolling", t("5h", "5 小时")),
            ("weekly", t("Weekly", "每周")),
            ("monthly", t("Monthly", "每月")),
        ]
        .into_iter()
        .filter_map(|(key, label)| {
            let entry = usage.get(key)?;
            let used = entry.get("percent").and_then(Value::as_f64).or_else(|| {
                (entry.get("status").and_then(Value::as_str) == Some("rate-limited"))
                    .then_some(100.0)
            })?;
            Some(Quota {
                label: label.into(),
                remaining: (100.0 - used).clamp(0.0, 100.0) as f32,
                resets_at: entry
                    .get("resetsAt")
                    .and_then(Value::as_str)
                    .and_then(|time| time.parse::<DateTime<Utc>>().ok()),
            })
        })
        .collect();
        if windows.is_empty() {
            return false;
        }
        self.plan = Some("OpenCode Go".into());
        self.quota_note = None;
        self.groups.push(QuotaGroup {
            name: "OpenCode Go".into(),
            windows,
        });
        true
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
            Self::Install => t("Install", "安装"),
            Self::Update => t("Update", "更新"),
            Self::Uninstall => t("Uninstall", "卸载"),
            Self::Login => t("Sign in", "登录"),
            Self::Logout => t("Sign out", "注销"),
        }
    }
}

pub fn npm_package_name(agent: Agent) -> Option<&'static str> {
    match agent {
        Agent::AntigravityChat => None,
        Agent::CodexChat => Some("@openai/codex"),
        Agent::OpenCodeChat => Some(command::OPENCODE_NPM_PACKAGE),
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
            if command::external_executable("codex.exe").is_ok() {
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
            if command::external_executable("opencode.exe").is_ok() {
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
            if command::external_executable("codebuddy.exe").is_ok() {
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
            if command::external_executable("pi.exe").is_ok() {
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
            let package = npm_package_name(agent).context(t(
                "This provider does not support automatic version checks",
                "该供应商不支持自动版本检测",
            ))?;
            npm_latest_version(package)
        }
    }
}

const PROBE_CACHE_TTL: Duration = Duration::from_secs(120);
const VERSION_CACHE_TTL: Duration = Duration::from_secs(10 * 60);

type VersionCacheEntry = (Option<String>, Instant);

static VERSION_CACHE: LazyLock<Mutex<HashMap<Agent, VersionCacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct AgyAuthCache {
    email: String,
    version: Option<String>,
    marker: Option<SystemTime>,
    cached_at: Instant,
}

static AGY_AUTH_CACHE: LazyLock<Mutex<Option<AgyAuthCache>>> = LazyLock::new(|| Mutex::new(None));

struct OpenCodeCredCache {
    creds: Vec<OpenCodeCredential>,
    stored_provider_count: usize,
    auth_file_mtime: Option<SystemTime>,
    cached_at: Instant,
}

static OPENCODE_CRED_CACHE: LazyLock<Mutex<Option<OpenCodeCredCache>>> =
    LazyLock::new(|| Mutex::new(None));

pub fn invalidate_probe_cache(agent: Agent) {
    VERSION_CACHE.lock().unwrap().remove(&agent);
    match agent {
        Agent::AntigravityChat => *AGY_AUTH_CACHE.lock().unwrap() = None,
        Agent::OpenCodeChat => *OPENCODE_CRED_CACHE.lock().unwrap() = None,
        _ => {}
    }
}

fn parse_agy_markdown_reset_time(tail: &str) -> Option<DateTime<Utc>> {
    let lower = tail.to_ascii_lowercase();
    let idx = lower.find("resets ")?;
    let after = &tail[idx + "resets ".len()..];
    let raw = after.split(')').next()?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(parsed) = raw.parse::<DateTime<Utc>>() {
        return Some(parsed);
    }
    let mut parts = raw.split_whitespace();
    let date = parts.next()?;
    let time_part = parts.next()?;
    let tz_token = parts.next().unwrap_or("");
    let dt_str = format!("{date} {time_part}");
    let naive = NaiveDateTime::parse_from_str(&dt_str, "%Y-%m-%d %H:%M:%S")
        .or_else(|_| NaiveDateTime::parse_from_str(&dt_str, "%Y-%m-%d %H:%M"))
        .ok()?;
    if tz_token.eq_ignore_ascii_case("UTC") || tz_token.eq_ignore_ascii_case("GMT") {
        return Some(naive.and_utc());
    }
    Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| Local.from_local_datetime(&naive).latest())
        .map(|dt| dt.with_timezone(&Utc))
}

fn agy_session_marker_mtime() -> Option<SystemTime> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)?;
    std::fs::metadata(home.join(".gemini").join("antigravity-unified-session"))
        .ok()
        .and_then(|m| m.modified().ok())
}

async fn probe_agy_usage_via_mux(data_dir: &Path) -> Option<(Option<String>, String)> {
    tokio::time::timeout(Duration::from_secs(12), async {
        let stream = yi_engine::acp::mux::connect_kind(
            data_dir,
            None,
            yi_engine::acp::mux::MuxKind::Antigravity {
                skip_permissions: false,
            },
        )
        .await
        .ok()?;
        let (read_half, mut write_half) = tokio::io::split(stream);
        let mut reader = BufReader::new(read_half);

        async fn send_req(
            w: &mut (impl tokio::io::AsyncWrite + Unpin),
            id: u64,
            method: &str,
            params: Value,
        ) -> Option<()> {
            let mut s = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            })
            .to_string();
            s.push('\n');
            w.write_all(s.as_bytes()).await.ok()?;
            w.flush().await.ok()
        }

        async fn recv_until_id<R: tokio::io::AsyncRead + Unpin>(
            reader: &mut BufReader<R>,
            target_id: u64,
            mut on_notif: impl FnMut(&Value),
        ) -> Option<Value> {
            let mut buf = Vec::new();
            loop {
                buf.clear();
                let n = reader.read_until(b'\n', &mut buf).await.ok()?;
                if n == 0 {
                    return None;
                }
                let Ok(msg) = serde_json::from_slice::<Value>(&buf) else {
                    continue;
                };
                if msg.get("id").and_then(Value::as_u64) == Some(target_id) {
                    return Some(msg);
                }
                if msg.get("method").is_some() && msg.get("id").is_none() {
                    on_notif(&msg);
                }
            }
        }

        send_req(
            &mut write_half,
            1,
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientInfo": { "name": "yi-code", "version": yi_engine::VERSION },
                "clientCapabilities": {},
            }),
        )
        .await?;
        let init_resp = recv_until_id(&mut reader, 1, |_| {}).await?;
        if init_resp.get("error").is_some() {
            return None;
        }
        let version = init_resp
            .pointer("/result/agentInfo/version")
            .and_then(Value::as_str)
            .and_then(extract_semver);

        let cwd_str = data_dir.to_string_lossy().into_owned();
        send_req(
            &mut write_half,
            2,
            "session/new",
            json!({ "cwd": cwd_str, "mcpServers": [] }),
        )
        .await?;
        let new_resp = recv_until_id(&mut reader, 2, |_| {}).await?;
        let sid = new_resp
            .pointer("/result/sessionId")
            .and_then(Value::as_str)?
            .to_owned();

        let mut markdown = String::new();
        send_req(
            &mut write_half,
            3,
            "session/prompt",
            json!({
                "sessionId": sid,
                "prompt": [{ "type": "text", "text": "/usage" }],
            }),
        )
        .await?;
        let prompt_resp = recv_until_id(&mut reader, 3, |notif| {
            if notif.pointer("/params/sessionId").and_then(Value::as_str) == Some(sid.as_str())
                && notif
                    .pointer("/params/update/sessionUpdate")
                    .and_then(Value::as_str)
                    == Some("agent_message_chunk")
                && let Some(text) = notif
                    .pointer("/params/update/content/text")
                    .and_then(Value::as_str)
            {
                markdown.push_str(text);
            }
        })
        .await;

        let _ = send_req(
            &mut write_half,
            4,
            "session/close",
            json!({ "sessionId": sid }),
        )
        .await;
        let _ = recv_until_id(&mut reader, 4, |_| {}).await;
        let _ = write_half.shutdown().await;

        if prompt_resp
            .as_ref()
            .is_none_or(|r| r.get("error").is_some())
            || markdown.is_empty()
        {
            return None;
        }
        Some((version, markdown))
    })
    .await
    .ok()
    .flatten()
}

fn cached_local_version(agent: Agent) -> Option<String> {
    if let Some((ver, at)) = VERSION_CACHE.lock().unwrap().get(&agent).cloned()
        && at.elapsed() < VERSION_CACHE_TTL
    {
        return ver;
    }
    let ver = local_version(agent);
    VERSION_CACHE
        .lock()
        .unwrap()
        .insert(agent, (ver.clone(), Instant::now()));
    ver
}

pub fn status(agent: Agent) -> Status {
    match agent {
        Agent::CodexChat => {
            let installation = if command::external_executable("codex.exe").is_ok() {
                Installation::External
            } else if command::codex_command().is_ok() {
                Installation::Managed
            } else {
                return Status::new(Installation::Missing);
            };
            let mut status = Status::new(installation);
            let (ver, probed) = std::thread::scope(|s| {
                let v = s.spawn(|| cached_local_version(Agent::CodexChat));
                let p = codex_chat::probe_account();
                (v.join().ok().flatten(), p)
            });
            status.version = ver;
            if let Ok((account, limits)) = probed {
                status.read_codex(&account, limits.as_ref());
            }
            status
        }
        Agent::AntigravityChat => {
            let Ok(installed) = antigravity::installed() else {
                return Status::new(Installation::Missing);
            };
            let mut status = Status::new(Installation::Managed);
            #[cfg(target_os = "macos")]
            if !installed.managed {
                status.installation = Installation::External;
            }
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return status;
            };
            let data_dir = yi_engine::cli::default_data_dir();
            let marker = agy_session_marker_mtime();
            let cached_auth = AGY_AUTH_CACHE.lock().unwrap().as_ref().and_then(|c| {
                (c.cached_at.elapsed() < PROBE_CACHE_TTL && c.marker == marker)
                    .then(|| (c.email.clone(), c.version.clone()))
            });

            if let Some((email, cached_ver)) = cached_auth
                && let Some((mux_ver, markdown)) =
                    runtime.block_on(probe_agy_usage_via_mux(&data_dir))
                && status.read_agy_usage_markdown(&markdown)
            {
                status.version = mux_ver.or(cached_ver);
                status.signed_in = Some(true);
                status.identity = Some(Identity::Email(email));
                return status;
            }

            let exe_path = installed.path.clone();
            let run_cli = |args: &'static [&'static str]| {
                let path = exe_path.clone();
                async move {
                    let mut cmd = tokio::process::Command::from(command::command(&path));
                    cmd.args(args).stdin(Stdio::null()).kill_on_drop(true);
                    tokio::time::timeout(Duration::from_secs(12), cmd.output())
                        .await
                        .ok()?
                        .ok()
                }
            };

            let (login_out, mux_probe) = runtime.block_on(async {
                tokio::join!(
                    run_cli(&["login", "--status"]),
                    probe_agy_usage_via_mux(&data_dir)
                )
            });

            let mut mux_ver = None;
            let mut mux_md = None;
            if let Some((ver, md)) = mux_probe {
                mux_ver = ver;
                mux_md = Some(md);
            }

            status.version = mux_ver.or_else(|| {
                runtime
                    .block_on(run_cli(&["--version"]))
                    .filter(|out| out.status.success())
                    .and_then(|out| extract_semver(&String::from_utf8_lossy(&out.stdout)))
            });
            if let Some(ref ver) = status.version {
                VERSION_CACHE
                    .lock()
                    .unwrap()
                    .insert(Agent::AntigravityChat, (Some(ver.clone()), Instant::now()));
            }

            if let Some(login) = login_out {
                status.signed_in = match login.status.code() {
                    Some(0) => Some(true),
                    Some(1) => Some(false),
                    _ => None,
                };
                if login.status.success() {
                    let email = String::from_utf8_lossy(&login.stdout)
                        .split_whitespace()
                        .find(|word| word.contains('@'))
                        .map(str::to_owned);
                    if let Some(ref addr) = email {
                        *AGY_AUTH_CACHE.lock().unwrap() = Some(AgyAuthCache {
                            email: addr.clone(),
                            version: status.version.clone(),
                            marker: agy_session_marker_mtime(),
                            cached_at: Instant::now(),
                        });
                    }
                    status.identity = email.map(Identity::Email);
                    let parsed_from_mux = mux_md
                        .as_deref()
                        .is_some_and(|md| status.read_agy_usage_markdown(md));
                    if !parsed_from_mux
                        && let Some(usage) = runtime.block_on(run_cli(&["usage", "--json"]))
                        && usage.status.success()
                        && let Ok(result) = serde_json::from_slice(&usage.stdout)
                    {
                        status.read_agy_usage(&result);
                    }
                } else {
                    *AGY_AUTH_CACHE.lock().unwrap() = None;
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
    invalidate_probe_cache(agent);
    if matches!(
        action,
        Action::Update | Action::Uninstall | Action::Login | Action::Logout
    ) {
        yi_engine::acp::mux::shutdown_agent(&yi_engine::cli::default_data_dir(), agent);
    }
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
            let prefix = command::npm_global_prefix()?;
            remove_legacy_package_if_present(&prefix, command::OPENCODE_LEGACY_NPM_PACKAGE);
            npm_package("install", &prefix, command::OPENCODE_NPM_PACKAGE)
        }
        (Agent::OpenCodeChat, Action::Update) => update_npm_provider(
            agent,
            "opencode.exe",
            command::opencode_npm_prefix().ok(),
            command::OPENCODE_NPM_PACKAGE,
            Some(command::OPENCODE_LEGACY_NPM_PACKAGE),
        ),
        (Agent::OpenCodeChat, Action::Uninstall) => uninstall_npm_provider(
            &command::opencode_npm_prefix()?,
            command::OPENCODE_NPM_PACKAGE,
            Some(command::OPENCODE_LEGACY_NPM_PACKAGE),
        ),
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
            remove_legacy_package_if_present(&prefix, command::PI_LEGACY_NPM_PACKAGE);
            npm_package("install", &prefix, command::PI_NPM_PACKAGE)
        }
        (Agent::PiChat, Action::Update) => update_npm_provider(
            agent,
            "pi.exe",
            command::pi_npm_prefix().ok(),
            command::PI_NPM_PACKAGE,
            Some(command::PI_LEGACY_NPM_PACKAGE),
        ),
        (Agent::PiChat, Action::Uninstall) => uninstall_npm_provider(
            &command::pi_npm_prefix()?,
            command::PI_NPM_PACKAGE,
            Some(command::PI_LEGACY_NPM_PACKAGE),
        ),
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

fn npm_package_installed_in_prefix(prefix: &std::path::Path, package: &str) -> bool {
    #[cfg(windows)]
    {
        prefix.join("node_modules").join(package).exists()
    }
    #[cfg(not(windows))]
    {
        prefix.join("lib/node_modules").join(package).exists()
            || prefix.join("node_modules").join(package).exists()
    }
}

fn remove_legacy_package_if_present(prefix: &std::path::Path, legacy_package: &str) {
    if npm_package_installed_in_prefix(prefix, legacy_package) {
        let _ = npm_package("uninstall", prefix, legacy_package);
    }
}

fn uninstall_npm_provider(
    prefix: &std::path::Path,
    package: &str,
    legacy_package: Option<&str>,
) -> Result<()> {
    let mut removed = false;
    for pkg in std::iter::once(package).chain(legacy_package) {
        if npm_package_installed_in_prefix(prefix, pkg) {
            npm_package("uninstall", prefix, pkg)?;
            removed = true;
        }
    }
    if !removed {
        npm_package("uninstall", prefix, package)?;
    }
    Ok(())
}

fn update_npm_provider(
    agent: Agent,
    external_exe: &str,
    existing_prefix: Option<std::path::PathBuf>,
    package: &str,
    legacy_package: Option<&str>,
) -> Result<()> {
    ensure!(
        command::external_executable(external_exe).is_err(),
        tf!(
            "Externally installed {} CLI detected. Update it via its original installation method",
            "检测到外部安装的 {} CLI，请通过原安装渠道更新",
            agent.name()
        )
    );
    let prefix = match existing_prefix {
        Some(prefix) => prefix,
        None => command::npm_global_prefix()?,
    };
    if let Some(legacy) = legacy_package {
        remove_legacy_package_if_present(&prefix, legacy);
    }
    let spec = format!("{package}@latest");
    npm_package("install", &prefix, &spec)
}

fn npm_latest_version(package: &str) -> Result<String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context(t(
            "Failed to initialize version check runtime",
            "无法初始化版本检查运行时",
        ))?;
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
        .map_err(|_| {
            anyhow::anyhow!(tf!(
                "Timed out checking latest version for {package}. Check your network or npm registry",
                "检查 {package} 最新版本超时，请检查网络或 npm 镜像源"
            ))
        })?
        .with_context(|| {
            tf!(
                "Failed to run npm to query {package} version",
                "无法运行 npm 查询 {package} 版本"
            )
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let cause = stderr
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or(t("npm query failed", "npm 查询失败"));
        anyhow::bail!(tf!(
            "Failed to query latest version for {package}: {cause}",
            "查询 {package} 最新版本失败：{cause}"
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .rev()
        .find_map(extract_semver)
        .or_else(|| extract_semver(&stdout))
        .with_context(|| {
            tf!(
                "Failed to parse version returned for {package}: {}",
                "无法解析 {package} 返回的版本号：{}",
                stdout.trim()
            )
        })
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

const OPENCODE_GO_USAGE_URL: &str = "https://opencode.ai/inference/go/v1/usage";

fn opencode_go_only_hint() -> &'static str {
    t(
        "Official quota tracking is only available with an OpenCode Go subscription",
        "仅 OpenCode Go 订阅支持官方额度查询",
    )
}

fn opencode_no_go_subscription_hint() -> &'static str {
    t(
        "No active OpenCode Go subscription on this account (official quota tracking requires Go)",
        "当前账号未开通 OpenCode Go 订阅（仅 Go 订阅支持官方额度查询）",
    )
}

fn opencode_unauthenticated_hint() -> &'static str {
    t(
        "OpenCode credentials have expired; please sign in again",
        "OpenCode 凭据已失效，请重新登录",
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OpenCodeCredential {
    token: String,
    identity: Option<Identity>,
    is_go_specific: bool,
    active: bool,
}

#[derive(Debug, PartialEq)]
enum OpenCodeGoUsageOutcome {
    Loaded(Value),
    NoSubscription,
    Unauthorized,
    TransientFailure,
}

fn non_empty_str<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_opencode_integration(id: &str) -> bool {
    id.eq_ignore_ascii_case("opencode") || id.eq_ignore_ascii_case("opencode-go")
}

fn parse_opencode_auth_export(export_json: &Value) -> (Vec<OpenCodeCredential>, usize) {
    let entries: Vec<&Value> = match export_json {
        Value::Array(items) => items.iter().collect(),
        Value::Object(map) if !map.is_empty() => vec![export_json],
        _ => return (Vec::new(), 0),
    };
    let mut stored_count = 0usize;
    let mut creds = Vec::new();
    for entry in entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        if obj.is_empty() {
            continue;
        }
        stored_count += 1;
        let Some(integration) =
            non_empty_str(entry, "/integrationID").or_else(|| non_empty_str(entry, "/provider"))
        else {
            continue;
        };
        if !is_opencode_integration(integration) {
            continue;
        }
        let Some(token) = non_empty_str(entry, "/value/key")
            .or_else(|| non_empty_str(entry, "/value/access"))
            .or_else(|| non_empty_str(entry, "/key"))
            .or_else(|| non_empty_str(entry, "/access"))
        else {
            continue;
        };
        let identity = non_empty_str(entry, "/value/metadata/email")
            .map(|email| Identity::Email(email.to_owned()))
            .or_else(|| {
                non_empty_str(entry, "/value/metadata/orgName")
                    .or_else(|| non_empty_str(entry, "/label"))
                    .map(|label| Identity::Label(label.to_owned()))
            });
        creds.push(OpenCodeCredential {
            token: token.to_owned(),
            identity,
            is_go_specific: integration.eq_ignore_ascii_case("opencode-go"),
            active: entry
                .get("active")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        });
    }
    creds.sort_by_key(|cred| (!cred.is_go_specific, !cred.active));
    (creds, stored_count)
}

fn parse_opencode_legacy_auth_json(auth_json: &Value) -> (Vec<OpenCodeCredential>, usize) {
    let total = count_opencode_auth_providers(auth_json);
    let Some(obj) = auth_json.as_object() else {
        return (Vec::new(), total);
    };
    let mut creds = Vec::new();
    for (provider, value) in obj {
        if !is_opencode_integration(provider) {
            continue;
        }
        let Some(token) = non_empty_str(value, "/key")
            .or_else(|| non_empty_str(value, "/access"))
            .or_else(|| non_empty_str(value, "/token"))
        else {
            continue;
        };
        let identity = non_empty_str(value, "/email")
            .or_else(|| non_empty_str(value, "/metadata/email"))
            .map(|email| Identity::Email(email.to_owned()))
            .or_else(|| {
                let kind = non_empty_str(value, "/type");
                if kind == Some("api") {
                    Some(Identity::ApiKey)
                } else {
                    None
                }
            });
        creds.push(OpenCodeCredential {
            token: token.to_owned(),
            identity,
            is_go_specific: provider.eq_ignore_ascii_case("opencode-go"),
            active: true,
        });
    }
    creds.sort_by_key(|cred| !cred.is_go_specific);
    (creds, total)
}

fn count_opencode_auth_list_connections(list_json: &Value) -> usize {
    list_json
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter(|item| {
                    item.get("connections")
                        .and_then(Value::as_array)
                        .is_some_and(|conns| !conns.is_empty())
                })
                .count()
        })
        .unwrap_or(0)
}

fn opencode_data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.trim().is_empty()
    {
        dirs.push(PathBuf::from(xdg).join("opencode"));
    }
    if let Some(home) = std::env::home_dir() {
        dirs.push(home.join(".local/share/opencode"));
    }
    if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
        dirs.push(appdata.join("opencode"));
    }
    dirs
}

fn run_opencode_cli_json(args: &[&str], timeout_secs: u64) -> Option<Value> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    let run_once = |cmd_args: &[&str]| -> Option<std::process::Output> {
        let mut cmd = command::opencode_command().ok()?;
        cmd.args(cmd_args);
        let mut async_cmd = tokio::process::Command::from(cmd);
        async_cmd.stdin(Stdio::null()).kill_on_drop(true);
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(timeout_secs), async_cmd.output())
                .await
                .ok()?
                .ok()
        })
    };
    let mut standalone_args = args.to_vec();
    standalone_args.push("--standalone");
    let output = match run_once(&standalone_args) {
        Some(out) if out.status.success() => out,
        _ => {
            let fallback = run_once(args)?;
            if !fallback.status.success() {
                return None;
            }
            fallback
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str(trimmed).ok()
}

fn curl_config_escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace(['\r', '\n'], "")
}

fn split_curl_http_status(raw: &str) -> (&str, u16) {
    if let Some((body, tail)) = raw.rsplit_once("\n__YI_HTTP_STATUS__:") {
        let code = tail.trim().parse::<u16>().unwrap_or(0);
        (body, code)
    } else {
        (raw, 0)
    }
}

fn classify_opencode_go_usage_response(status_code: u16, body: &str) -> OpenCodeGoUsageOutcome {
    match status_code {
        200 => match serde_json::from_str::<Value>(body) {
            Ok(json) if json.get("usage").and_then(Value::as_object).is_some() => {
                OpenCodeGoUsageOutcome::Loaded(json)
            }
            _ => OpenCodeGoUsageOutcome::TransientFailure,
        },
        401 => OpenCodeGoUsageOutcome::Unauthorized,
        403 => OpenCodeGoUsageOutcome::NoSubscription,
        _ => OpenCodeGoUsageOutcome::TransientFailure,
    }
}

fn fetch_opencode_go_usage(token: &str) -> OpenCodeGoUsageOutcome {
    #[cfg(windows)]
    let Some(curl) = std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32/curl.exe"))
        .filter(|path| path.is_file())
    else {
        return OpenCodeGoUsageOutcome::TransientFailure;
    };
    #[cfg(target_os = "macos")]
    let curl = PathBuf::from("/usr/bin/curl");
    #[cfg(target_os = "macos")]
    if !curl.is_file() {
        return OpenCodeGoUsageOutcome::TransientFailure;
    }

    let stdin_cfg = format!(
        "url = \"{}\"\nheader = \"Accept: application/json\"\nheader = \"Authorization: Bearer {}\"\n",
        curl_config_escape(OPENCODE_GO_USAGE_URL),
        curl_config_escape(token)
    );
    let Ok(mut child) = command::command(&curl)
        .args([
            "--disable",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--silent",
            "--show-error",
            "--location",
            "--connect-timeout",
            "8",
            "--max-time",
            "12",
            "--write-out",
            "\n__YI_HTTP_STATUS__:%{http_code}",
            "-K",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return OpenCodeGoUsageOutcome::TransientFailure;
    };
    if let Some(mut stdin) = child.stdin.take()
        && stdin.write_all(stdin_cfg.as_bytes()).is_err()
    {
        return OpenCodeGoUsageOutcome::TransientFailure;
    }
    let Ok(output) = child.wait_with_output() else {
        return OpenCodeGoUsageOutcome::TransientFailure;
    };
    if !output.status.success() {
        return OpenCodeGoUsageOutcome::TransientFailure;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let (body, status_code) = split_curl_http_status(&stdout);
    classify_opencode_go_usage_response(status_code, body)
}

fn push_unique_opencode_cred(creds: &mut Vec<OpenCodeCredential>, cred: OpenCodeCredential) {
    if !creds.iter().any(|existing| existing.token == cred.token) {
        creds.push(cred);
    }
}

fn opencode_auth_file_mtime() -> Option<SystemTime> {
    for dir in opencode_data_dirs() {
        if let Ok(meta) = std::fs::metadata(dir.join("auth.json"))
            && let Ok(mtime) = meta.modified()
        {
            return Some(mtime);
        }
    }
    None
}

fn load_opencode_stored_credentials(allow_cache: bool) -> (Vec<OpenCodeCredential>, usize, bool) {
    let mtime = opencode_auth_file_mtime();
    if allow_cache
        && let Some(cached) = OPENCODE_CRED_CACHE.lock().unwrap().as_ref()
        && cached.cached_at.elapsed() < PROBE_CACHE_TTL
        && cached.auth_file_mtime == mtime
    {
        return (cached.creds.clone(), cached.stored_provider_count, true);
    }

    let mut opencode_creds: Vec<OpenCodeCredential> = Vec::new();
    let mut stored_provider_count = 0usize;

    for dir in opencode_data_dirs() {
        if let Ok(json) = command::read_json::<Value>(&dir.join("auth.json")) {
            let (creds, count) = parse_opencode_legacy_auth_json(&json);
            stored_provider_count = stored_provider_count.max(count);
            for cred in creds {
                push_unique_opencode_cred(&mut opencode_creds, cred);
            }
            break;
        }
    }

    if let Some(exported) = run_opencode_cli_json(&["auth", "export"], 8) {
        let (creds, count) = parse_opencode_auth_export(&exported);
        stored_provider_count = stored_provider_count.max(count);
        // Prefer 2.x CLI exported credentials ahead of legacy auth.json entries.
        let mut merged = Vec::new();
        for cred in creds {
            push_unique_opencode_cred(&mut merged, cred);
        }
        for cred in opencode_creds {
            push_unique_opencode_cred(&mut merged, cred);
        }
        opencode_creds = merged;
    }

    *OPENCODE_CRED_CACHE.lock().unwrap() = Some(OpenCodeCredCache {
        creds: opencode_creds.clone(),
        stored_provider_count,
        auth_file_mtime: mtime,
        cached_at: Instant::now(),
    });
    (opencode_creds, stored_provider_count, false)
}

fn probe_opencode() -> Status {
    let installation = if command::external_executable("opencode.exe").is_ok() {
        Installation::External
    } else if command::opencode_command().is_ok() {
        Installation::Managed
    } else {
        return Status::new(Installation::Missing);
    };
    let mut status = Status::new(installation);
    let (ver, (mut opencode_creds, mut stored_provider_count, used_cache)) =
        std::thread::scope(|s| {
            let v = s.spawn(|| cached_local_version(Agent::OpenCodeChat));
            let c = load_opencode_stored_credentials(true);
            (v.join().ok().flatten(), c)
        });
    status.version = ver;

    let append_env_creds = |creds: &mut Vec<OpenCodeCredential>| {
        for env_key in ["OPENCODE_API_KEY", "OPENCODE_ZEN_API_KEY"] {
            if let Ok(val) = std::env::var(env_key) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    push_unique_opencode_cred(
                        creds,
                        OpenCodeCredential {
                            token: trimmed.to_owned(),
                            identity: Some(Identity::ApiKey),
                            is_go_specific: false,
                            active: false,
                        },
                    );
                }
            }
        }
    };
    append_env_creds(&mut opencode_creds);

    if !opencode_creds.is_empty() {
        for attempt in 0..2 {
            status.signed_in = Some(true);
            status.identity = opencode_creds
                .iter()
                .find_map(|cred| cred.identity.clone())
                .or_else(|| Some(Identity::Label("OpenCode".into())));

            let mut saw_no_subscription = false;
            let mut saw_unauthorized = false;
            let mut saw_transient = false;

            for cred in &opencode_creds {
                match fetch_opencode_go_usage(&cred.token) {
                    OpenCodeGoUsageOutcome::Loaded(usage) => {
                        if status.read_opencode_go_usage(&usage) {
                            if let Some(identity) = &cred.identity {
                                status.identity = Some(identity.clone());
                            }
                            return status;
                        }
                        saw_transient = true;
                    }
                    OpenCodeGoUsageOutcome::NoSubscription => {
                        saw_no_subscription = true;
                    }
                    OpenCodeGoUsageOutcome::Unauthorized => {
                        saw_unauthorized = true;
                    }
                    OpenCodeGoUsageOutcome::TransientFailure => {
                        saw_transient = true;
                    }
                }
            }

            if attempt == 0 && used_cache && saw_unauthorized {
                let (fresh_creds, fresh_count, _) = load_opencode_stored_credentials(false);
                stored_provider_count = fresh_count;
                opencode_creds = fresh_creds;
                append_env_creds(&mut opencode_creds);
                if !opencode_creds.is_empty() {
                    continue;
                }
                break;
            }

            if !saw_transient {
                if saw_no_subscription {
                    status.quota_note = Some(opencode_no_go_subscription_hint().into());
                } else if saw_unauthorized {
                    status.quota_note = Some(opencode_unauthenticated_hint().into());
                }
            }
            return status;
        }
    }

    if stored_provider_count > 0 {
        status.signed_in = Some(true);
        status.identity = Some(Identity::Label(tf!(
            "{stored_provider_count} model auth configured",
            "已配置 {stored_provider_count} 个模型认证"
        )));
        status.quota_note = Some(opencode_go_only_hint().into());
        return status;
    }

    if [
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
        status.quota_note = Some(opencode_go_only_hint().into());
        return status;
    }

    if let Some(list_json) = run_opencode_cli_json(&["auth", "list", "--format", "json"], 8) {
        let count = count_opencode_auth_list_connections(&list_json);
        if count > 0 {
            status.signed_in = Some(true);
            status.identity = Some(Identity::Label(tf!(
                "{count} model auth configured",
                "已配置 {count} 个模型认证"
            )));
            status.quota_note = Some(opencode_go_only_hint().into());
            return status;
        }
    }

    status.signed_in = Some(false);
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
        (None, None) => Some(t("Signed in", "已登录").to_owned()),
    }
}

// The CLI can retain a rejected access token even with a valid refresh timestamp.
static REJECTED_CODEBUDDY_TOKEN: std::sync::Mutex<Option<[u8; 32]>> = std::sync::Mutex::new(None);

fn codebuddy_token_id(json: &Value) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let token = json.pointer("/auth/accessToken")?.as_str()?.trim();
    Some(Sha256::digest(token.as_bytes()).into())
}

pub(crate) fn reject_codebuddy_token() {
    let Some(dir) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let path = PathBuf::from(dir)
        .join("CodeBuddyExtension/Data/Public/auth")
        .join(format!("{}.info", codebuddy_auth_id()));
    if let Ok(json) = command::read_json::<Value>(&path)
        && let Some(id) = codebuddy_token_id(&json)
    {
        *REJECTED_CODEBUDDY_TOKEN.lock().unwrap() = Some(id);
    }
}

fn read_codebuddy_auth_file(path: &std::path::Path) -> Option<String> {
    if !path.is_file() || codebuddy_logout_marker(path).exists() {
        return None;
    }
    let json = command::read_json::<Value>(path).ok()?;
    if codebuddy_token_id(&json)
        .is_some_and(|id| *REJECTED_CODEBUDDY_TOKEN.lock().unwrap() == Some(id))
    {
        return None;
    }
    parse_codebuddy_auth_info(&json, Utc::now().timestamp_millis())
}

fn probe_codebuddy() -> Status {
    let installation = if command::external_executable("codebuddy.exe").is_ok() {
        Installation::External
    } else if command::codebuddy_command().is_ok() {
        Installation::Managed
    } else {
        return Status::new(Installation::Missing);
    };
    let mut status = Status::new(installation);
    status.version = cached_local_version(Agent::CodeBuddyChat);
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
    status.signed_in = Some(false);
    status
}

pub(crate) fn pi_agent_dir() -> Option<std::path::PathBuf> {
    if let Ok(dir) = std::env::var("PI_CODING_AGENT_DIR")
        && !dir.trim().is_empty()
    {
        return Some(std::path::PathBuf::from(dir));
    }
    std::env::home_dir().map(|home| home.join(".pi/agent"))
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
    let installation = if command::external_executable("pi.exe").is_ok() {
        Installation::External
    } else if command::pi_command().is_ok() {
        Installation::Managed
    } else {
        return Status::new(Installation::Missing);
    };
    let mut status = Status::new(installation);
    status.version = cached_local_version(Agent::PiChat);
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
        status.identity = Some(Identity::Label(tf!(
            "{total_configured} model sources configured",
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AuthSnapshot {
    pub signed_in: Option<bool>,
    pub modified: Option<std::time::SystemTime>,
}

pub(crate) fn supports_auth_watch(agent: Agent) -> bool {
    matches!(
        agent,
        Agent::CodeBuddyChat | Agent::OpenCodeChat | Agent::PiChat
    )
}

pub(crate) fn auth_watch_key(agent: Agent) -> Option<String> {
    (agent == Agent::CodeBuddyChat).then(codebuddy_auth_id)
}

pub(crate) fn auth_snapshot(agent: Agent, watch_key: Option<&str>) -> AuthSnapshot {
    let (signed_in, modified) = fast_auth_snapshot(agent, watch_key);
    AuthSnapshot {
        signed_in,
        modified,
    }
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
            for dir in opencode_data_dirs() {
                let auth_path = dir.join("auth.json");
                if let Ok(json) = command::read_json::<Value>(&auth_path) {
                    let mtime = std::fs::metadata(&auth_path)
                        .and_then(|m| m.modified())
                        .ok();
                    let signed = count_opencode_auth_providers(&json) > 0;
                    return (Some(signed), mtime);
                }
                let db_path = dir.join("opencode.db");
                let wal_path = dir.join("opencode.db-wal");
                let db_mtime = std::fs::metadata(&db_path).and_then(|m| m.modified()).ok();
                let wal_mtime = std::fs::metadata(&wal_path).and_then(|m| m.modified()).ok();
                if let Some(mtime) = match (db_mtime, wal_mtime) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                } {
                    return (Some(true), Some(mtime));
                }
            }
            let has_env = [
                "OPENCODE_API_KEY",
                "OPENCODE_ZEN_API_KEY",
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "GEMINI_API_KEY",
                "DEEPSEEK_API_KEY",
                "OPENROUTER_API_KEY",
            ]
            .iter()
            .any(|key| std::env::var(key).is_ok_and(|val| !val.trim().is_empty()));
            (Some(has_env), None)
        }
        Agent::PiChat => {
            if let Some(dir) = pi_agent_dir() {
                let auth_path = dir.join("auth.json");
                let models_path = dir.join("models.json");
                let auth_mtime = std::fs::metadata(&auth_path)
                    .and_then(|m| m.modified())
                    .ok();
                let models_mtime = std::fs::metadata(&models_path)
                    .and_then(|m| m.modified())
                    .ok();
                let mtime = match (auth_mtime, models_mtime) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
                let auth_count = command::read_json::<Value>(&auth_path)
                    .ok()
                    .map(|json| count_opencode_auth_providers(&json))
                    .unwrap_or(0);
                let custom_count = command::read_json::<Value>(&models_path)
                    .ok()
                    .map(|json| count_pi_custom_providers(&json))
                    .unwrap_or(0);
                if auth_count + custom_count > 0 || has_pi_env_api_key() {
                    return (Some(true), mtime);
                }
                return (Some(false), mtime);
            }
            (Some(has_pi_env_api_key()), None)
        }
        _ => (None, None),
    }
}

fn authenticate_in_console(agent: Agent, cmd: Command, action: Action) -> Result<()> {
    let (title, banner) = match (agent, action) {
        (Agent::CodeBuddyChat, Action::Login) => (
            t("CodeBuddy Sign In", "CodeBuddy 登录"),
            t(
                "Tip: Enter /login in the CodeBuddy terminal to sign in. This window will close automatically once authenticated.",
                "提示：请在 CodeBuddy 终端中输入 /login 完成登录，认证成功后将自动关闭此窗口。",
            ),
        ),
        (Agent::CodeBuddyChat, Action::Logout) => (
            t("CodeBuddy Sign Out", "CodeBuddy 退出登录"),
            t(
                "Tip: Enter /logout in the CodeBuddy terminal to sign out. This window will close automatically once complete.",
                "提示：请在 CodeBuddy 终端中输入 /logout 退出登录，完成后将自动关闭此窗口。",
            ),
        ),
        (Agent::OpenCodeChat, Action::Login) => (
            t("OpenCode Sign In", "OpenCode 登录配置"),
            t(
                "Tip: Complete model authentication in the terminal. Status will refresh automatically when done.",
                "提示：请在终端中完成模型认证配置，完成后将自动刷新状态。",
            ),
        ),
        (Agent::OpenCodeChat, Action::Logout) => (
            t("OpenCode Sign Out", "OpenCode 退出登录"),
            t(
                "Tip: Remove authentication settings in the terminal. Status will refresh automatically when done.",
                "提示：请在终端中移除认证配置，完成后将自动刷新状态。",
            ),
        ),
        (Agent::PiChat, Action::Login) => (
            t("Pi Sign In", "Pi 登录配置"),
            t(
                "Tip: Enter /login in the Pi terminal to select a model provider (e.g., DeepSeek). This window will close automatically once configured.",
                "提示：请在 Pi 终端中输入 /login 选择模型源（如 DeepSeek）完成配置，成功后将自动关闭此窗口。",
            ),
        ),
        (Agent::PiChat, Action::Logout) => (
            t("Pi Sign Out", "Pi 退出登录"),
            t(
                "Tip: Enter /logout in the Pi terminal to remove authentication settings. This window will close automatically when done.",
                "提示：请在 Pi 终端中输入 /logout 移除认证配置，完成后将自动关闭此窗口。",
            ),
        ),
        _ => (
            t("Provider Authentication", "供应商认证"),
            t(
                "Complete the action in the terminal, then close this window.",
                "请在终端中完成操作后关闭此窗口。",
            ),
        ),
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
    .context(t(
        "Failed to open terminal window for provider authentication",
        "无法打开终端窗口完成供应商认证",
    ))?;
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
                anyhow::bail!(t(
                    "No login credentials detected yet. Confirm that authentication completed in the terminal",
                    "尚未检测到登录凭据，请确认已在终端完成认证",
                ));
            }
        }
        Action::Logout => {
            if signed_in == Some(false) || exit_status.success() {
                return Ok(());
            }
        }
        Action::Install | Action::Update | Action::Uninstall => {}
    }
    anyhow::bail!(tf!(
        "Provider did not complete {} ({})",
        "供应商未完成{}（{}）",
        action.label(),
        exit_status.code().unwrap_or(-1)
    ));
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
    let status = account_command(command.arg(verb)).status().context(t(
        "Failed to launch provider account command",
        "无法启动供应商的账号命令",
    ))?;
    ensure!(
        status.success(),
        tf!(
            "Provider did not complete {} ({})",
            "供应商未完成{}（{}）",
            action.label(),
            status.code().unwrap_or(-1)
        )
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
        assert_eq!(custom.identity.unwrap().label(), "Custom provider · magpie");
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
        assert_eq!(npm_package_name(Agent::OpenCodeChat), Some("@opencode/cli"));
        assert_eq!(
            extract_version_label("opencode v2.6.7\n").as_deref(),
            Some("v2.6.7")
        );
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
        assert!(Agent::OpenCodeChat.supports_quota());
        assert!(!Agent::CodeBuddyChat.supports_quota());
        assert!(!Agent::PiChat.supports_quota());
        assert!(Agent::AntigravityChat.uses_browser_login());
        assert!(Agent::CodexChat.uses_browser_login());
        assert!(!Agent::OpenCodeChat.uses_browser_login());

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

        *REJECTED_CODEBUDDY_TOKEN.lock().unwrap() = codebuddy_token_id(&nick_only);
        assert_eq!(read_codebuddy_auth_file(&auth_file), None);
        let mut renewed = nick_only.clone();
        renewed["auth"]["accessToken"] = json!("renewed");
        std::fs::write(&auth_file, renewed.to_string()).unwrap();
        assert_eq!(read_codebuddy_auth_file(&auth_file).as_deref(), Some("Bob"));
        std::fs::write(codebuddy_logout_marker(&auth_file), b"logout").unwrap();
        assert_eq!(read_codebuddy_auth_file(&auth_file), None);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn opencode_go_usage_parses_rolling_weekly_and_monthly_windows() {
        let mut status = Status::new(Installation::External);
        let payload = json!({
            "usage": {
                "rolling": {
                    "status": "ok",
                    "percent": 30,
                    "resetsAt": "2026-11-21T15:00:00.000Z"
                },
                "weekly": {
                    "status": "rate-limited",
                    "percent": 100,
                    "resetsAt": "2026-11-23T00:00:00.000Z"
                },
                "monthly": {
                    "status": "ok",
                    "percent": 50,
                    "resetsAt": "2026-12-01T00:00:00.000Z"
                }
            }
        });
        assert!(status.read_opencode_go_usage(&payload));
        assert_eq!(status.plan.as_deref(), Some("OpenCode Go"));
        assert!(status.quota_note.is_none());
        assert_eq!(status.groups.len(), 1);
        assert_eq!(status.groups[0].name, "OpenCode Go");
        let windows = &status.groups[0].windows;
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].label, "5h");
        assert_eq!(windows[0].remaining, 70.);
        assert!(windows[0].resets_at.is_some());
        assert_eq!(windows[1].label, "Weekly");
        assert_eq!(windows[1].remaining, 0.);
        assert_eq!(windows[2].label, "Monthly");
        assert_eq!(windows[2].remaining, 50.);

        // Rate-limited without explicit percent still maps to 0% remaining.
        let mut limited = Status::new(Installation::Managed);
        assert!(limited.read_opencode_go_usage(&json!({
            "usage": { "rolling": { "status": "rate-limited" } }
        })));
        assert_eq!(limited.groups[0].windows[0].remaining, 0.);
    }

    #[test]
    fn opencode_credentials_and_http_responses_parse_cleanly() {
        let single_export = json!({
            "id": "cred_1",
            "integrationID": "opencode",
            "label": "Personal",
            "active": true,
            "value": {
                "type": "oauth",
                "access": "st_token_123",
                "metadata": {
                    "email": "dev@example.com",
                    "orgName": "Personal"
                }
            }
        });
        let (creds, count) = parse_opencode_auth_export(&single_export);
        assert_eq!(count, 1);
        assert_eq!(creds.len(), 1);
        assert_eq!(creds[0].token, "st_token_123");
        assert_eq!(
            creds[0].identity,
            Some(Identity::Email("dev@example.com".into()))
        );

        let multi_export = json!([
            {
                "integrationID": "anthropic",
                "active": true,
                "value": { "type": "api", "key": "sk-ant-1" }
            },
            {
                "integrationID": "opencode",
                "label": "Personal",
                "active": true,
                "value": { "type": "oauth", "access": "st_personal" }
            },
            {
                "integrationID": "opencode-go",
                "label": "Go Team",
                "active": true,
                "value": { "type": "api", "key": "oc_sk_go" }
            }
        ]);
        let (creds, count) = parse_opencode_auth_export(&multi_export);
        assert_eq!(count, 3);
        assert_eq!(creds.len(), 2);
        // opencode-go takes precedence over general opencode credential.
        assert_eq!(creds[0].token, "oc_sk_go");
        assert_eq!(creds[1].token, "st_personal");

        let legacy = json!({
            "anthropic": {"type": "api", "key": "sk-ant"},
            "opencode": {"type": "api", "key": "oc_sk_legacy"},
            "opencode-go": {"type": "api", "key": "oc_sk_legacy_go"}
        });
        let (legacy_creds, legacy_count) = parse_opencode_legacy_auth_json(&legacy);
        assert_eq!(legacy_count, 3);
        assert_eq!(legacy_creds[0].token, "oc_sk_legacy_go");
        assert_eq!(legacy_creds[1].token, "oc_sk_legacy");

        let list = json!([
            {"id": "deepseek", "connections": [{"type": "env", "name": "DEEPSEEK_API_KEY"}]},
            {"id": "empty", "connections": []}
        ]);
        assert_eq!(count_opencode_auth_list_connections(&list), 1);

        assert!(matches!(
            classify_opencode_go_usage_response(
                200,
                r#"{"usage":{"rolling":{"status":"ok","percent":12}}}"#
            ),
            OpenCodeGoUsageOutcome::Loaded(_)
        ));
        assert_eq!(
            classify_opencode_go_usage_response(
                403,
                r#"{"type":"error","error":{"type":"EntitlementError","message":"No Go"}}"#
            ),
            OpenCodeGoUsageOutcome::NoSubscription
        );
        assert_eq!(
            classify_opencode_go_usage_response(401, r#"{"type":"error"}"#),
            OpenCodeGoUsageOutcome::Unauthorized
        );
        assert_eq!(
            classify_opencode_go_usage_response(503, ""),
            OpenCodeGoUsageOutcome::TransientFailure
        );
    }

    #[test]
    fn agy_markdown_usage_parses_groups_orders_windows_and_handles_resets() {
        let md = "\
### Session
- Context: 0 / 1048576 tokens (0%)
- Total tokens: 0

### Quota
- **Gemini Models**
  - Weekly Limit Remaining: 26% (resets 2027-01-03 01:06 UTC)
  - Five Hour Limit Remaining: 43% (resets 2027-01-01T08:41:24Z)
- **Claude and GPT models**
  - Weekly Limit Remaining: 100%
  - Five Hour Limit Remaining: 100%
";
        let mut status = Status::new(Installation::Managed);
        assert!(status.read_agy_usage_markdown(md));
        assert_eq!(status.groups.len(), 2);
        assert_eq!(status.groups[0].name, "Gemini");
        let gemini = &status.groups[0].windows;
        assert_eq!(gemini.len(), 2);
        assert_eq!(gemini[0].label, "5h");
        assert_eq!(gemini[0].remaining, 43.);
        assert_eq!(
            gemini[0].resets_at.unwrap().to_rfc3339(),
            "2027-01-01T08:41:24+00:00"
        );
        assert_eq!(gemini[1].label, "Weekly");
        assert_eq!(gemini[1].remaining, 26.);
        assert_eq!(
            gemini[1].resets_at.unwrap().to_rfc3339(),
            "2027-01-03T01:06:00+00:00"
        );

        assert_eq!(status.groups[1].name, "Claude / GPT");
        assert_eq!(status.groups[1].windows.len(), 2);
        assert_eq!(status.groups[1].windows[0].remaining, 100.);
        assert!(status.groups[1].windows[0].resets_at.is_none());

        let mut empty = Status::new(Installation::Managed);
        assert!(!empty.read_agy_usage_markdown("### Session\n- Total tokens: 0\n"));
    }
}
