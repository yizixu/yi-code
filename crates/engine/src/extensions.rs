use crate::{i18n::t, skills};
use anyhow::{Context, Result, ensure};
use reqwest::header::{HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
};
use yi_session::storage::{read_json, save_json};

const FILE: &str = "extensions.json";

pub use yi_session::ExtensionSelection;

pub fn required_tools(skill: &str) -> &'static [&'static str] {
    match skill {
        "yi-code" => &["workspace"],
        "yi-advisor" | "yi-code-review" | "yi-committee" | "yi-handoff" => {
            &["workspace", "session"]
        }
        "yi-orchestration" => &["workspace", "session", "bot", "group"],
        _ => &[],
    }
}

pub fn link_required_tools(selection: &mut ExtensionSelection) -> Vec<String> {
    let mut added = Vec::new();
    for skill in &selection.skills {
        for tool in required_tools(skill) {
            if selection.tools.insert((*tool).to_owned()) {
                added.push((*tool).to_owned());
            }
        }
    }
    added
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Extensions {
    pub disabled_skills: BTreeSet<String>,
    pub mcp_servers: BTreeMap<String, Server>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Server {
    #[serde(default = "enabled")]
    pub enabled: bool,
    #[serde(flatten)]
    pub transport: Transport,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged, deny_unknown_fields)]
pub enum Transport {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
}

fn request_headers(headers: &BTreeMap<String, String>) -> Result<HashMap<HeaderName, HeaderValue>> {
    let mut result = HashMap::new();
    for (name, value) in headers {
        let mut value = HeaderValue::from_str(value)?;
        value.set_sensitive(true);
        ensure!(
            result
                .insert(HeaderName::from_bytes(name.as_bytes())?, value)
                .is_none(),
            t("Duplicate header name", "请求头名称重复")
        );
    }
    Ok(result)
}

impl Transport {
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Stdio { .. } => "stdio",
            Self::Http { .. } => "http",
        }
    }

    pub fn endpoint(&self) -> &str {
        match self {
            Self::Stdio { command, .. } => command,
            Self::Http { url, .. } => url.split_once('?').map_or(url, |(path, _)| path),
        }
    }

    fn validate(&self) -> Result<()> {
        match self {
            Self::Stdio { command, args, env } => {
                ensure!(
                    !command.trim().is_empty()
                        && !command.contains('\0')
                        && args.iter().all(|s| !s.contains('\0')),
                    t("Invalid command or arguments", "命令或参数无效")
                );
                ensure!(
                    env.iter().all(|(key, value)| !key.trim().is_empty()
                        && !key.contains(['=', '\0'])
                        && !value.contains('\0')),
                    t("Invalid environment", "环境变量无效")
                );
            }
            Self::Http { url, headers } => {
                ensure!(
                    url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https")
                        && u.has_host()
                        && u.username().is_empty()
                        && u.password().is_none()
                        && u.fragment().is_none()),
                    t(
                        "Enter an HTTP(S) URL without credentials or fragments",
                        "请输入不含用户名、密码和片段的 HTTP(S) 地址"
                    )
                );
                request_headers(headers).context(t("Invalid HTTP headers", "HTTP 请求头无效"))?;
            }
        }
        Ok(())
    }

    pub fn test_connection(&self) -> Result<Vec<rmcp::model::Tool>> {
        self.validate()?;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(15), self.fetch_tools())
                    .await
                    .context(t(
                        "MCP connection timed out after 15 seconds",
                        "MCP 连接超时（15 秒）",
                    ))?
            })
    }

    async fn fetch_tools(&self) -> Result<Vec<rmcp::model::Tool>> {
        use rmcp::{
            ServiceExt,
            transport::{
                StreamableHttpClientTransport, TokioChildProcess,
                streamable_http_client::StreamableHttpClientTransportConfig,
            },
        };
        let service = match self {
            Self::Stdio { command, args, env } => {
                let mut cmd = rmcp::transport::which_command(command)
                    .context(t("MCP command not found", "未找到 MCP 启动命令"))?;
                #[cfg(windows)]
                cmd.creation_flags(0x08000000);
                cmd.args(args).envs(env).kill_on_drop(true);
                let (transport, _) = TokioChildProcess::builder(cmd)
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .context(t("Could not start MCP server", "无法启动 MCP 服务"))?;
                ().serve(transport).await
            }
            Self::Http { url, headers } => {
                let config = StreamableHttpClientTransportConfig::with_uri(url.clone())
                    .custom_headers(request_headers(headers)?);
                let client = reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()?;
                ().serve(StreamableHttpClientTransport::with_client(client, config))
                    .await
            }
        }
        .map_err(|_| {
            anyhow::anyhow!(t(
                "MCP initialization failed. Check the endpoint and credentials.",
                "MCP 初始化失败，请检查启动命令、地址及认证信息。"
            ))
        })?;
        let result = if service
            .peer_info()
            .is_some_and(|info| info.capabilities.tools.is_some())
        {
            service.list_all_tools().await.map_err(|_| {
                anyhow::anyhow!(t("Could not list MCP tools", "无法获取 MCP 工具列表"))
            })
        } else {
            Ok(Vec::new())
        };
        let _ = service.cancel().await;
        result
    }
}

fn enabled() -> bool {
    true
}

impl Extensions {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join(FILE);
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let config: Self = read_json(&path)?;
        Self::validate_servers(&config.mcp_servers)?;
        Ok(config)
    }

    pub fn update(dir: &Path, edit: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        // CLI 和设置页共享读改写锁，配置文件本身会被原子替换。
        let lock = std::fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("extensions.lock"))?;
        lock.lock()?;
        let mut config = Self::load(dir)?;
        edit(&mut config)?;
        Self::validate_servers(&config.mcp_servers)?;
        save_json(dir, FILE, &config)
    }

    pub fn create_server(&mut self, name: String, transport: Transport) -> Result<()> {
        ensure!(
            !self.mcp_servers.contains_key(&name),
            crate::tf!(
                "MCP server already exists: {name}",
                "MCP 服务已存在：{name}"
            )
        );
        self.mcp_servers.insert(
            name,
            Server {
                enabled: true,
                transport,
            },
        );
        Ok(())
    }

    pub fn enabled_skills(
        &self,
        dir: &Path,
        selected: Option<&[String]>,
    ) -> Result<Vec<skills::Skill>> {
        let mut available = match selected {
            None => skills::list(dir)?,
            Some(names) => names
                .iter()
                .filter_map(|name| skills::summary(dir, name).ok())
                .collect(),
        };
        available.retain(|skill| !self.disabled_skills.contains(&skill.name));
        Ok(available)
    }

    fn validate_servers(servers: &BTreeMap<String, Server>) -> Result<()> {
        for (name, server) in servers {
            ensure!(
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    && !name.eq_ignore_ascii_case("yi-code")
                    && !matches!(name.as_str(), "all" | "none"),
                crate::tf!(
                    "Invalid or reserved MCP name: {name}. Use letters, digits, - or _.",
                    "MCP 名称无效或已保留：{name}。请使用英文字母、数字、短横线或下划线。"
                )
            );
            server.transport.validate().with_context(|| {
                crate::tf!("Invalid MCP server: {name}", "MCP 服务配置无效：{name}")
            })?;
        }
        Ok(())
    }

    pub fn import_servers(&mut self, text: &str) -> Result<()> {
        #[derive(Deserialize)]
        struct Import {
            #[serde(rename = "mcpServers")]
            servers: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
        }
        let import: Import = serde_json::from_str(text)?;
        ensure!(
            !import.servers.is_empty(),
            t("No MCP servers found", "未找到 MCP 服务")
        );
        let mut servers = BTreeMap::new();
        for (name, mut fields) in import.servers {
            ensure!(
                !self.mcp_servers.contains_key(&name),
                crate::tf!(
                    "MCP server already exists: {name}",
                    "MCP 服务已存在：{name}"
                )
            );
            let kind = fields.remove("type");
            let server: Server = serde_json::from_value(fields.into()).with_context(|| {
                crate::tf!("Invalid MCP server: {name}", "MCP 服务配置无效：{name}")
            })?;
            let expected = server.transport.kind();
            ensure!(
                kind.is_none_or(|kind| kind == expected),
                crate::tf!(
                    "Expected {expected} for {name}",
                    "{name} 的类型应为 {expected}"
                )
            );
            servers.insert(name, server);
        }
        Self::validate_servers(&servers)?;
        self.mcp_servers.extend(servers);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_or_conflicting_imports_leave_servers_intact() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut config = Extensions::default();
        config.import_servers(r#"{"mcpServers":{"files":{"type":"stdio","command":"node","args":["path with spaces"],"env":{"LANG":"zh"}}}}"#)?;
        for json in [
            r#"{"mcpServers":{"new":{"command":"new"},"files":{"command":"duplicate"}}}"#,
            r#"{"mcpServers":{"yi-code":{"command":"reserved"}}}"#,
            r#"{"mcpServers":{"bad.name":{"command":"bad"}}}"#,
            r#"{"mcpServers":{"empty":{"command":" "}}}"#,
            r#"{"mcpServers":{"invalid":{"command":"run","env":{"x=y":"z"}}}}"#,
            r#"{"mcpServers":{"remote":{"url":"file:///example"}}}"#,
            r#"{"mcpServers":{"remote":{"url":"https://example.org","command":"cmd"}}}"#,
            r#"{"mcpServers":{"remote":{"url":"https://example.org","headers":{"x":"a\nb"}}}}"#,
            r#"{"mcpServers":{"remote":{"type":"http","command":"bad"}}}"#,
        ] {
            assert!(config.import_servers(json).is_err());
        }
        config.import_servers(r#"{"mcpServers":{"remote":{"type":"http","url":"https://example.org/mcp?token=test","headers":{"X-Test":"yes"}}}}"#)?;
        Extensions::update(dir.path(), |stored| {
            *stored = config;
            Ok(())
        })?;
        let loaded = Extensions::load(dir.path())?;
        assert_eq!(loaded.mcp_servers.len(), 2);
        assert_eq!(
            loaded.mcp_servers["remote"].transport.endpoint(),
            "https://example.org/mcp"
        );
        let files = &loaded.mcp_servers["files"];
        assert!(files.enabled);
        let Transport::Stdio { command, args, env } = &files.transport else {
            panic!()
        };
        assert_eq!(command, "node");
        assert_eq!(args.as_slice(), ["path with spaces"]);
        assert_eq!(env["LANG"], "zh");
        Ok(())
    }
}
