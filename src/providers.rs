use crate::{agent::Agent, antigravity, codex_chat, command};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{
    process::{Command, Stdio},
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Installation {
    Missing,
    Managed,
    External,
}

pub struct Status {
    pub installation: Installation,
    pub signed_in: Option<bool>,
    pub identity: Option<Identity>,
    pub plan: Option<String>,
    pub groups: Vec<QuotaGroup>,
    pub credits: Option<String>,
    pub reset_credits: u64,
    pub resets: Vec<ResetCredit>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResetCredit {
    pub id: String,
    pub granted: DateTime<Utc>,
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

pub enum Identity {
    Email(String),
    ApiKey,
}

impl Identity {
    pub fn label(&self) -> &str {
        match self {
            Self::Email(email) => email,
            Self::ApiKey => "API Key",
        }
    }
}

pub struct QuotaGroup {
    pub name: String,
    pub windows: Vec<Quota>,
}

pub struct Quota {
    pub label: String,
    pub remaining: f32,
    pub resets_at: Option<DateTime<Utc>>,
}

impl Status {
    fn new(installation: Installation) -> Self {
        Self {
            installation,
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
        self.identity = account["email"]
            .as_str()
            .map(|email| Identity::Email(email.to_owned()));
        self.plan = account["planType"]
            .as_str()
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
    Uninstall,
    Login,
    Logout,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::Install => "安装",
            Self::Uninstall => "卸载",
            Self::Login => "登录",
            Self::Logout => "注销",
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
            let output = |args: [&str; 2]| {
                let mut cmd = tokio::process::Command::from(command::command(&installed.path));
                cmd.args(args).stdin(Stdio::null()).kill_on_drop(true);
                runtime.block_on(async {
                    tokio::time::timeout(Duration::from_secs(12), cmd.output())
                        .await
                        .ok()?
                        .ok()
                })
            };
            if let Some(login) = output(["login", "--status"]) {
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
                    if let Some(usage) = output(["usage", "--json"])
                        && usage.status.success()
                        && let Ok(result) = serde_json::from_slice(&usage.stdout)
                    {
                        status.read_agy_usage(&result);
                    }
                }
            }
            status
        }
    }
}

pub fn perform(agent: Agent, action: Action) -> Result<()> {
    match (agent, action) {
        (Agent::CodexChat, Action::Install) => npm_codex("install", &command::npm_global_prefix()?),
        (Agent::CodexChat, Action::Uninstall) => {
            npm_codex("uninstall", &command::codex_npm_prefix()?)
        }
        (Agent::AntigravityChat, Action::Install) => antigravity::install(),
        (Agent::AntigravityChat, Action::Uninstall) => antigravity::uninstall(),
        (Agent::CodexChat, Action::Login | Action::Logout) => {
            authenticate(&mut command::codex_command()?, action)
        }
        (Agent::AntigravityChat, Action::Login | Action::Logout) => {
            let installed = antigravity::installed()?;
            authenticate(&mut command::command(&installed.path), action)
        }
    }
}

fn npm_codex(verb: &str, prefix: &std::path::Path) -> Result<()> {
    command::run(
        command::npm_command()?
            .args([verb, "--global", "--prefix"])
            .arg(prefix)
            .arg("@openai/codex"),
        None,
        &[0],
    )?;
    Ok(())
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
}
