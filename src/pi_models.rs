use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
};
use yi_session::{i18n::t, tf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PiApiKind {
    OpenAiCompletions,
    OpenAiResponses,
    AnthropicMessages,
    GoogleGenerativeAi,
}

impl PiApiKind {
    pub(crate) const ALL: [Self; 4] = [
        Self::OpenAiCompletions,
        Self::OpenAiResponses,
        Self::AnthropicMessages,
        Self::GoogleGenerativeAi,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompletions => "openai-completions",
            Self::OpenAiResponses => "openai-responses",
            Self::AnthropicMessages => "anthropic-messages",
            Self::GoogleGenerativeAi => "google-generative-ai",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::OpenAiCompletions => "OpenAI Chat",
            Self::OpenAiResponses => "OpenAI Responses",
            Self::AnthropicMessages => "Anthropic",
            Self::GoogleGenerativeAi => "Google Gemini",
        }
    }

    pub(crate) fn badge(api: &str) -> String {
        match api.trim() {
            "openai-completions" => "OpenAI Chat".into(),
            "openai-responses" => "OpenAI Responses".into(),
            "anthropic-messages" => "Anthropic".into(),
            "google-generative-ai" => "Google Gemini".into(),
            "" => t("Default protocol", "默认协议").into(),
            other => other.to_owned(),
        }
    }

    pub(crate) fn from_str(api: &str) -> Option<Self> {
        match api.trim() {
            "openai-completions" => Some(Self::OpenAiCompletions),
            "openai-responses" => Some(Self::OpenAiResponses),
            "anthropic-messages" => Some(Self::AnthropicMessages),
            "google-generative-ai" => Some(Self::GoogleGenerativeAi),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PiModelEntry {
    pub id: String,
    pub name: Option<String>,
    pub reasoning: bool,
    pub extra: BTreeMap<String, Value>,
}

impl PiModelEntry {
    pub(crate) fn new(id: impl Into<String>, reasoning: bool) -> Self {
        Self {
            id: id.into(),
            name: None,
            reasoning,
            extra: BTreeMap::new(),
        }
    }

    fn from_json(value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        let id = obj.get("id").and_then(Value::as_str)?.trim();
        if id.is_empty() {
            return None;
        }
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let reasoning = obj
            .get("reasoning")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| infer_reasoning_model(id));
        let mut extra = BTreeMap::new();
        for (k, v) in obj {
            if !matches!(k.as_str(), "id" | "name" | "reasoning") {
                extra.insert(k.clone(), v.clone());
            }
        }
        Some(Self {
            id: id.to_owned(),
            name,
            reasoning,
            extra,
        })
    }

    fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("id".into(), Value::String(self.id.clone()));
        if let Some(name) = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != self.id)
        {
            obj.insert("name".into(), Value::String(name.to_owned()));
        }
        if self.reasoning {
            obj.insert("reasoning".into(), Value::Bool(true));
        }
        for (k, v) in &self.extra {
            obj.insert(k.clone(), v.clone());
        }
        Value::Object(obj)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PiCustomProvider {
    pub name: String,
    pub base_url: String,
    pub api: String,
    pub api_key: String,
    pub models: Vec<PiModelEntry>,
    pub extra: BTreeMap<String, Value>,
}

impl PiCustomProvider {
    fn from_json(name: String, value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        let base_url = obj
            .get("baseUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        let api = obj
            .get("api")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        let api_key = obj
            .get("apiKey")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        let models = obj
            .get("models")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(PiModelEntry::from_json).collect())
            .unwrap_or_default();
        let mut extra = BTreeMap::new();
        for (k, v) in obj {
            if !matches!(k.as_str(), "baseUrl" | "api" | "apiKey" | "models") {
                extra.insert(k.clone(), v.clone());
            }
        }
        Some(Self {
            name,
            base_url,
            api,
            api_key,
            models,
            extra,
        })
    }

    fn to_json(&self) -> Value {
        let mut obj = Map::new();
        if !self.base_url.trim().is_empty() {
            obj.insert(
                "baseUrl".into(),
                Value::String(self.base_url.trim().to_owned()),
            );
        }
        if !self.api.trim().is_empty() {
            obj.insert("api".into(), Value::String(self.api.trim().to_owned()));
        }
        if !self.api_key.trim().is_empty() {
            obj.insert(
                "apiKey".into(),
                Value::String(self.api_key.trim().to_owned()),
            );
        }
        for (k, v) in &self.extra {
            obj.insert(k.clone(), v.clone());
        }
        if !self.models.is_empty() || !self.extra.contains_key("modelOverrides") {
            obj.insert(
                "models".into(),
                Value::Array(self.models.iter().map(PiModelEntry::to_json).collect()),
            );
        }
        Value::Object(obj)
    }

    pub(crate) fn api_key_summary(&self) -> &'static str {
        let trimmed = self.api_key.trim();
        if trimmed.is_empty() {
            t("No key", "未填 Key")
        } else if trimmed.starts_with('$') {
            t("Env var key", "环境变量 Key")
        } else if trimmed.starts_with('!') {
            t("Command key", "命令获取 Key")
        } else {
            t("Key configured", "已配置 Key")
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FetchedModel {
    pub id: String,
    pub name: Option<String>,
    pub reasoning: bool,
}

pub(crate) fn models_json_path() -> Result<PathBuf> {
    let dir = crate::providers::pi_agent_dir().context(t(
        "Unable to determine Pi config directory (~/.pi/agent)",
        "无法确定 Pi 配置目录（~/.pi/agent）",
    ))?;
    Ok(dir.join("models.json"))
}

pub(crate) fn load_providers_default() -> Result<Vec<PiCustomProvider>> {
    let path = models_json_path()?;
    load_providers_from(&path)
}

pub(crate) fn load_providers_from(path: &Path) -> Result<Vec<PiCustomProvider>> {
    if !path.try_exists().unwrap_or(false) {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(path)
        .with_context(|| tf!("Failed to read {}", "读取 {} 失败", path.display()))?;
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let root: Value = serde_json::from_str(&text)
        .with_context(|| tf!("Failed to parse {}", "解析 {} 失败", path.display()))?;
    let Some(providers) = root.get("providers").and_then(Value::as_object) else {
        return Ok(Vec::new());
    };
    Ok(providers
        .iter()
        .filter_map(|(name, value)| PiCustomProvider::from_json(name.clone(), value))
        .collect())
}

pub(crate) fn save_provider_default(
    original_name: Option<&str>,
    provider: PiCustomProvider,
) -> Result<Vec<PiCustomProvider>> {
    let path = models_json_path()?;
    save_provider_to(&path, original_name, provider)
}

pub(crate) fn save_provider_to(
    path: &Path,
    original_name: Option<&str>,
    mut provider: PiCustomProvider,
) -> Result<Vec<PiCustomProvider>> {
    provider.name = provider.name.trim().to_owned();
    provider.base_url = normalize_base_url(&provider.base_url);
    provider.api = provider.api.trim().to_owned();
    provider.api_key = provider.api_key.trim().to_owned();

    ensure!(
        !provider.name.is_empty(),
        t("Please enter a proxy name", "请填写中转站名称")
    );
    ensure!(
        provider.name.chars().count() <= 64,
        t(
            "Proxy name cannot exceed 64 characters",
            "中转站名称不能超过 64 个字符"
        )
    );
    ensure!(
        !provider.base_url.is_empty(),
        t(
            "Please enter an endpoint URL (Base URL)",
            "请填写接口地址（Base URL）"
        )
    );
    ensure!(
        provider.base_url.starts_with("http://") || provider.base_url.starts_with("https://"),
        t(
            "Endpoint URL must start with http:// or https://",
            "接口地址必须以 http:// 或 https:// 开头",
        )
    );
    if provider.api.is_empty() {
        provider.api = PiApiKind::OpenAiCompletions.as_str().to_owned();
    }

    let mut seen = HashSet::new();
    provider.models.retain_mut(|m| {
        m.id = m.id.trim().to_owned();
        !m.id.is_empty() && seen.insert(m.id.clone())
    });

    let mut root = read_root_object(path)?;
    let providers_map = root
        .entry("providers".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    let providers = providers_map.as_object_mut().context(t(
        "The providers field in models.json is not an object",
        "models.json 中的 providers 字段不是对象",
    ))?;

    let renaming = original_name.is_some_and(|old| old != provider.name);
    if (original_name.is_none() || renaming) && providers.contains_key(&provider.name) {
        bail!(tf!(
            "A proxy named \"{}\" already exists",
            "已存在名为「{}」的中转站配置",
            provider.name
        ));
    }
    if let Some(old) = original_name
        && old != provider.name
    {
        providers.remove(old);
    }
    providers.insert(provider.name.clone(), provider.to_json());
    write_root_object(path, &root)?;
    load_providers_from(path)
}

pub(crate) fn delete_provider_default(name: &str) -> Result<Vec<PiCustomProvider>> {
    let path = models_json_path()?;
    delete_provider_from(&path, name)
}

pub(crate) fn delete_provider_from(path: &Path, name: &str) -> Result<Vec<PiCustomProvider>> {
    if !path.try_exists().unwrap_or(false) {
        return Ok(Vec::new());
    }
    let mut root = read_root_object(path)?;
    if let Some(providers) = root.get_mut("providers").and_then(Value::as_object_mut) {
        providers.remove(name);
    }
    write_root_object(path, &root)?;
    load_providers_from(path)
}

fn read_root_object(path: &Path) -> Result<Map<String, Value>> {
    if !path.try_exists().unwrap_or(false) {
        return Ok(Map::new());
    }
    let text = fs::read_to_string(path)
        .with_context(|| tf!("Failed to read {}", "读取 {} 失败", path.display()))?;
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    let parsed: Value = serde_json::from_str(&text)
        .with_context(|| tf!("Failed to parse {}", "解析 {} 失败", path.display()))?;
    match parsed {
        Value::Object(map) => Ok(map),
        _ => bail!(tf!(
            "Root of {} is not a JSON object",
            "{} 的根节点不是 JSON 对象",
            path.display()
        )),
    }
}

fn write_root_object(path: &Path, root: &Map<String, Value>) -> Result<()> {
    let parent = path.parent().context(t(
        "Unable to determine directory for models.json",
        "无法确定 models.json 所在目录",
    ))?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(file.as_file_mut(), &Value::Object(root.clone()))?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist(path)
        .map_err(|err| err.error)
        .with_context(|| tf!("Failed to write {}", "写入 {} 失败", path.display()))?;
    Ok(())
}

pub(crate) fn normalize_base_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_owned()
}

pub(crate) fn resolve_api_key_value(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if let Some(rest) = trimmed.strip_prefix("$$") {
        return Ok(format!("${rest}"));
    }
    if let Some(rest) = trimmed.strip_prefix("$!") {
        return Ok(format!("!{rest}"));
    }
    if trimmed.starts_with('!') {
        bail!(t(
            "Fetching models directly via command syntax is not supported. Add model IDs manually or enter a literal API key / $ENV_VAR",
            "当前不支持通过命令语法直接拉取模型，请手动添加模型 ID 或填写真实 Key / $环境变量",
        ));
    }
    if let Some(var_name) = trimmed
        .strip_prefix("${")
        .and_then(|s| s.strip_suffix('}'))
        .or_else(|| trimmed.strip_prefix('$'))
        && !var_name.is_empty()
        && var_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return std::env::var(var_name).with_context(|| {
            tf!(
                "Environment variable {var_name} not found",
                "未找到环境变量 {var_name}"
            )
        });
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn candidate_models_urls(base_url: &str, api: &str) -> Result<Vec<String>> {
    let normalized = normalize_base_url(base_url);
    ensure!(
        normalized.starts_with("http://") || normalized.starts_with("https://"),
        t(
            "Endpoint URL must start with http:// or https://",
            "接口地址必须以 http:// 或 https:// 开头",
        )
    );
    let parsed = url::Url::parse(&normalized)
        .context(t("Invalid endpoint URL format", "接口地址格式无效"))?;
    let path = parsed.path().trim_end_matches('/');
    let mut urls = Vec::new();
    let push_unique = |list: &mut Vec<String>, candidate: String| {
        if !list.contains(&candidate) {
            list.push(candidate);
        }
    };
    if api.trim() == PiApiKind::GoogleGenerativeAi.as_str() {
        if path.ends_with("/models") {
            push_unique(&mut urls, normalized);
        } else {
            push_unique(&mut urls, format!("{normalized}/models"));
            if path.is_empty() {
                push_unique(&mut urls, format!("{normalized}/v1beta/models"));
            }
        }
        return Ok(urls);
    }
    if path.ends_with("/models") {
        push_unique(&mut urls, normalized);
    } else if path.is_empty() {
        push_unique(&mut urls, format!("{normalized}/v1/models"));
        push_unique(&mut urls, format!("{normalized}/models"));
    } else {
        push_unique(&mut urls, format!("{normalized}/models"));
        if !path.ends_with("/v1") {
            push_unique(&mut urls, format!("{normalized}/v1/models"));
        }
    }
    Ok(urls)
}

fn curl_config_escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace(['\r', '\n'], "")
}

fn build_curl_stdin_config(url: &str, api: &str, api_key: &str) -> String {
    let mut cfg = String::new();
    cfg.push_str(&format!("url = \"{}\"\n", curl_config_escape(url)));
    cfg.push_str("header = \"Accept: application/json\"\n");
    if !api_key.is_empty() {
        if api.trim() == PiApiKind::GoogleGenerativeAi.as_str() {
            cfg.push_str(&format!(
                "header = \"x-goog-api-key: {}\"\n",
                curl_config_escape(api_key)
            ));
            cfg.push_str(&format!(
                "header = \"Authorization: Bearer {}\"\n",
                curl_config_escape(api_key)
            ));
        } else if api.trim() == PiApiKind::AnthropicMessages.as_str() {
            cfg.push_str(&format!(
                "header = \"x-api-key: {}\"\n",
                curl_config_escape(api_key)
            ));
            cfg.push_str("header = \"anthropic-version: 2023-06-01\"\n");
            cfg.push_str(&format!(
                "header = \"Authorization: Bearer {}\"\n",
                curl_config_escape(api_key)
            ));
        } else {
            cfg.push_str(&format!(
                "header = \"Authorization: Bearer {}\"\n",
                curl_config_escape(api_key)
            ));
        }
    }
    cfg
}

pub(crate) fn fetch_remote_models(
    base_url: &str,
    api: &str,
    raw_api_key: &str,
) -> Result<Vec<FetchedModel>> {
    let urls = candidate_models_urls(base_url, api)?;
    let api_key = resolve_api_key_value(raw_api_key)?;
    #[cfg(windows)]
    let system = std::env::var_os("SystemRoot").context(t(
        "SystemRoot environment variable not found",
        "找不到 SystemRoot",
    ))?;
    #[cfg(windows)]
    let curl = PathBuf::from(system).join("System32/curl.exe");
    #[cfg(target_os = "macos")]
    let curl = PathBuf::from("/usr/bin/curl");
    ensure!(
        curl.is_file(),
        t("System curl not found", "找不到系统 curl")
    );

    let mut last_error: Option<anyhow::Error> = None;
    for url in urls {
        let stdin_cfg = build_curl_stdin_config(&url, api, &api_key);
        let mut child = crate::command::command(&curl)
            .args([
                "--silent",
                "--show-error",
                "--location",
                "--max-time",
                "15",
                "--connect-timeout",
                "8",
                "--write-out",
                "\n__YI_HTTP_STATUS__:%{http_code}",
                "-K",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context(t("Failed to launch system curl", "无法启动系统 curl"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(stdin_cfg.as_bytes())?;
        }
        let output = child.wait_with_output().context(t(
            "Failed while waiting for model list request",
            "等待模型列表请求失败",
        ))?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            last_error = Some(anyhow!(if err.is_empty() {
                tf!("Request to {url} failed", "请求 {url} 失败")
            } else {
                tf!("Request to {url} failed: {err}", "请求 {url} 失败：{err}")
            }));
            continue;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let (body, status_code) = split_curl_status(&stdout);
        if !(200..300).contains(&status_code) {
            let excerpt = body.trim().chars().take(180).collect::<String>();
            last_error = Some(anyhow!(if excerpt.is_empty() {
                tf!(
                    "Endpoint returned HTTP {status_code} ({url})",
                    "接口返回 HTTP {status_code}（{url}）"
                )
            } else {
                tf!(
                    "Endpoint returned HTTP {status_code}: {excerpt}",
                    "接口返回 HTTP {status_code}：{excerpt}"
                )
            }));
            if status_code == 404 {
                continue;
            }
            break;
        }
        match parse_models_response(body) {
            Ok(models) if !models.is_empty() => return Ok(models),
            Ok(_) => {
                last_error = Some(anyhow!(tf!(
                    "Endpoint succeeded, but the model list is empty ({url})",
                    "接口返回成功，但模型列表为空（{url}）"
                )));
            }
            Err(err) => {
                last_error = Some(err);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| {
        anyhow!(t(
            "Unable to fetch model list from this URL",
            "无法从该地址拉取模型列表",
        ))
    }))
}

fn split_curl_status(raw: &str) -> (&str, u16) {
    if let Some((body, tail)) = raw.rsplit_once("\n__YI_HTTP_STATUS__:") {
        let code = tail.trim().parse::<u16>().unwrap_or(0);
        (body, code)
    } else {
        (raw, 200)
    }
}

pub(crate) fn parse_models_response(body: &str) -> Result<Vec<FetchedModel>> {
    let value: Value = serde_json::from_str(body)
        .context(t("Response is not valid JSON", "返回的不是合法 JSON"))?;
    let items = if let Some(arr) = value.get("data").and_then(Value::as_array) {
        arr.as_slice()
    } else if let Some(arr) = value.get("models").and_then(Value::as_array) {
        arr.as_slice()
    } else if let Some(arr) = value.as_array() {
        arr.as_slice()
    } else {
        bail!(t(
            "No data or models list found in response",
            "未在响应中找到 data 或 models 列表",
        ));
    };

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let (raw_id, name, explicit_reasoning) = if let Some(s) = item.as_str() {
            (s, None, None)
        } else if let Some(obj) = item.as_object() {
            let id = obj
                .get("id")
                .or_else(|| obj.get("name"))
                .or_else(|| obj.get("model"))
                .and_then(Value::as_str);
            let Some(id) = id else { continue };
            let display = obj
                .get("displayName")
                .or_else(|| obj.get("display_name"))
                .or_else(|| obj.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != id)
                .map(str::to_owned);
            let reasoning = obj.get("reasoning").and_then(Value::as_bool);
            (id, display, reasoning)
        } else {
            continue;
        };
        let cleaned = raw_id
            .trim()
            .strip_prefix("models/")
            .unwrap_or(raw_id.trim());
        if cleaned.is_empty() || !seen.insert(cleaned.to_owned()) {
            continue;
        }
        out.push(FetchedModel {
            id: cleaned.to_owned(),
            name: name.filter(|n| n != cleaned),
            reasoning: explicit_reasoning.unwrap_or_else(|| infer_reasoning_model(cleaned)),
        });
    }
    out.sort_by_key(|model| model.id.to_ascii_lowercase());
    Ok(out)
}

pub(crate) fn infer_reasoning_model(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    lower.contains("reasoner")
        || lower.contains("thinking")
        || lower.contains("deepseek-r1")
        || lower.contains("-r1")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
        || lower.contains("/o1")
        || lower.contains("/o3")
        || lower.contains("/o4")
        || lower.contains("gpt-5")
        || lower.contains("gpt-6")
        || lower.contains("claude")
        || lower.contains("gemini-2.5")
        || lower.contains("gemini-3")
        || lower.contains("gemini-4")
        || lower.contains("qwq")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn roundtrips_models_json_preserving_extra_fields_and_renaming() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("models.json");
        fs::write(
            &path,
            serde_json::to_string_pretty(&json!({
                "$schema": "https://pi.dev/schemas/models.schema.json",
                "providers": {
                    "CPA": {
                        "baseUrl": "https://cpa.example.com/v1",
                        "api": "openai-responses",
                        "apiKey": "sk-old",
                        "headers": {"X-Custom": "1"},
                        "models": [
                            {
                                "id": "gpt-6.3-astra",
                                "reasoning": true,
                                "contextWindow": 200000
                            }
                        ]
                    }
                }
            }))?,
        )?;

        let loaded = load_providers_from(&path)?;
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "CPA");
        assert_eq!(loaded[0].models.len(), 1);
        assert_eq!(loaded[0].extra["headers"]["X-Custom"], "1");
        assert_eq!(loaded[0].models[0].extra["contextWindow"], 200000);

        let mut updated = loaded[0].clone();
        updated.name = "CPA-Prod".into();
        updated.api_key = "sk-new".into();
        updated
            .models
            .push(PiModelEntry::new("deepseek-reasoner", true));
        let saved = save_provider_to(&path, Some("CPA"), updated)?;
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].name, "CPA-Prod");
        assert_eq!(saved[0].models.len(), 2);

        let raw: Value = serde_json::from_str(&fs::read_to_string(&path)?)?;
        assert_eq!(raw["$schema"], "https://pi.dev/schemas/models.schema.json");
        assert!(raw["providers"].get("CPA").is_none());
        assert_eq!(raw["providers"]["CPA-Prod"]["headers"]["X-Custom"], "1");
        assert_eq!(
            raw["providers"]["CPA-Prod"]["models"][0]["contextWindow"],
            200000
        );

        let after_del = delete_provider_from(&path, "CPA-Prod")?;
        assert!(after_del.is_empty());
        Ok(())
    }

    #[test]
    fn builds_candidate_urls_and_parses_openai_and_google_model_lists() -> Result<()> {
        assert_eq!(
            candidate_models_urls("https://api.example.com/", "openai-completions")?,
            vec![
                "https://api.example.com/v1/models",
                "https://api.example.com/models"
            ]
        );
        assert_eq!(
            candidate_models_urls("https://cpa.example.com:8443/v1/", "openai-responses")?,
            vec!["https://cpa.example.com:8443/v1/models"]
        );
        assert_eq!(
            candidate_models_urls("https://gemini.example.com/v1beta", "google-generative-ai")?,
            vec!["https://gemini.example.com/v1beta/models"]
        );

        let openai = parse_models_response(
            r#"{"object":"list","data":[{"id":"gpt-6.3-astra"},{"id":"deepseek-chat"},{"id":"gpt-6.3-astra"}]}"#,
        )?;
        assert_eq!(openai.len(), 2);
        assert_eq!(openai[0].id, "deepseek-chat");
        assert!(!openai[0].reasoning);
        assert_eq!(openai[1].id, "gpt-6.3-astra");
        assert!(openai[1].reasoning);

        let google = parse_models_response(
            r#"{"models":[{"name":"models/gemini-2.5-pro","displayName":"Gemini 2.5 Pro"}]}"#,
        )?;
        assert_eq!(google.len(), 1);
        assert_eq!(google[0].id, "gemini-2.5-pro");
        assert_eq!(google[0].name.as_deref(), Some("Gemini 2.5 Pro"));
        assert!(google[0].reasoning);
        Ok(())
    }
}
