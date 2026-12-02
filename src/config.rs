//! 宿主 Settings 与命令覆盖项共用 endpoint/model/enabled 键。
//! SDK 的 settings 读到的是 JSON；storage 是独立的字符串命名空间。
//! 命令写入的 storage 覆盖 schema 默认值；从不把源码或密钥写入 storage。
//! 本版本仅 FIM Completions（prompt + suffix），不再支持 chat / auto。
use openidea_plugin::host::{self, storage};
use url::{Host, Url};

// ba880da：任务可将调用延长到 60s；预留 1s 给建立/收尾。
// 默认偏短：中转 502/慢响应时尽快失败，而不是干等到近一分钟。
pub const AUTO_TIMEOUT_MS: u32 = 5_000;
pub const MANUAL_TIMEOUT_MS: u32 = 12_000;
pub const MANUAL_TIMEOUT_MAX_MS: u32 = 59_000;
/// 打字停顿后再请求（论文/VS 实践约 0.8–1.4s）；0=立即。测试可设 0。
pub const DEBOUNCE_MS: u32 = 750;
pub const DEBOUNCE_MAX_MS: u32 = 2_000;

/// FIM Completions 路径片段（始终 `/…/completions`，带 prompt+suffix）。
pub const COMPLETIONS_RESOURCE: &str = "completions";

#[derive(Clone, Debug)]
pub struct Endpoint {
    url: Url,
}
impl Endpoint {
    pub fn is_loopback(url: &Url) -> bool {
        match url.host() {
            Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        }
    }
    pub fn parse(value: &str) -> Result<Self, String> {
        let url = Url::parse(value).map_err(|_| "Set endpoint to an absolute HTTP(S) URL.")?;
        if !matches!(url.scheme(), "https" | "http") || url.host().is_none() {
            return Err("Set endpoint to an absolute HTTP(S) URL.".into());
        }
        // 拒绝空 userinfo（https://@host）以及任何非空凭证。
        let authority = value
            .split_once("://")
            .map_or("", |(_, s)| s.split('/').next().unwrap_or(""));
        if !url.username().is_empty()
            || url.password().is_some()
            || authority.contains('@')
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("Endpoint must not contain credentials, query, or fragment; use the api-key secret.".into());
        }
        if url.scheme() != "https" && !Self::is_loopback(&url) {
            return Err("Remote endpoints require HTTPS; HTTP is allowed only on loopback.".into());
        }
        Ok(Self { url })
    }
    pub fn canonical(&self) -> String {
        self.url.as_str().trim_end_matches('/').into()
    }
    pub fn api_url(&self, resource: &str) -> String {
        let path = self.url.path().trim_end_matches('/');
        let base = path
            .strip_suffix("/chat/completions")
            .or_else(|| path.strip_suffix("/completions"))
            .unwrap_or(path);
        // A non-root path is an explicit version/proxy prefix, not necessarily /v1.
        let full = path.ends_with("/completions");
        let base = if base.is_empty() && !full {
            "/v1"
        } else {
            base
        };
        let mut url = self.url.clone();
        url.set_path(&format!("{base}/{}", resource.trim_start_matches('/')));
        url.into()
    }
    /// FIM Beta 基路径（如 DeepSeek `/beta`）的补全在 `/beta/completions`，
    /// 但模型列表通常在稳定根路径 `/models`。
    pub fn models_url(&self) -> String {
        let path = self.url.path().trim_end_matches('/');
        if path.eq_ignore_ascii_case("/beta") {
            let mut url = self.url.clone();
            url.set_path("/models");
            return url.into();
        }
        self.api_url("models")
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub endpoint: Endpoint,
    pub model: String,
    pub enabled: bool,
    pub auto_timeout_ms: u32,
    pub manual_timeout_ms: u32,
    pub debounce_ms: u32,
}

impl Config {
    pub fn timeout_ms(&self, mode: crate::context::Mode) -> u32 {
        match mode {
            crate::context::Mode::Auto => self.auto_timeout_ms,
            crate::context::Mode::Manual => self.manual_timeout_ms,
        }
    }
}

// Read numeric host JSON directly: command storage must never shadow timeouts/debounce.
fn timeout_setting(key: &str, default: u32, max: u32) -> Result<u32, String> {
    numeric_setting(key, default, 1_000, max)
}

fn debounce_setting() -> Result<u32, String> {
    numeric_setting("debounce_ms", DEBOUNCE_MS, 0, DEBOUNCE_MAX_MS)
}

fn numeric_setting(key: &str, default: u32, min: u32, max: u32) -> Result<u32, String> {
    let Some(raw) = host::setting(key) else {
        return Ok(default);
    };
    let value = serde_json::from_str::<serde_json::Value>(&raw)
        .ok()
        .and_then(|v| v.as_u64())
        .filter(|v| (u64::from(min)..=u64::from(max)).contains(v));
    value.map(|v| v as u32).ok_or_else(|| {
        format!("{key} must be an integer from {min} to {max} milliseconds in plugin Settings.")
    })
}

fn setting(key: &str) -> Result<Option<String>, String> {
    if let Some(value) = storage::get(key).map_err(|e| e.to_string())? {
        return Ok(Some(value));
    }
    match host::setting(key) {
        None => Ok(None),
        Some(raw) => match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(serde_json::Value::String(s)) => Ok(Some(s)),
            Ok(serde_json::Value::Bool(b)) if key == "enabled" => Ok(Some(b.to_string())),
            _ => Err(format!(
                "Invalid {key} setting; use the plugin settings editor."
            )),
        },
    }
}

pub fn endpoint() -> Result<Endpoint, String> {
    let raw = setting("endpoint")?.unwrap_or_default();
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(
            "Endpoint 未配置。打开 Settings › FastTAB › 连接，填写 API 地址后再 Probe。"
                .into(),
        );
    }
    Endpoint::parse(raw)
}
pub fn enabled() -> Result<bool, String> {
    match setting("enabled")?.as_deref() {
        None | Some("true") => Ok(true),
        Some("false") => Ok(false),
        _ => Err("enabled must be true or false.".into()),
    }
}
pub fn load() -> Result<Config, String> {
    let endpoint = endpoint()?;
    let model = setting("model")?.unwrap_or_default();
    let model = model.trim();
    if model.is_empty() {
        return Err(
            "Model 未配置。打开 Settings › FastTAB › 连接，填写服务商模型 ID。"
                .into(),
        );
    }
    Ok(Config {
        endpoint,
        model: model.into(),
        enabled: enabled()?,
        auto_timeout_ms: timeout_setting("auto_timeout_ms", AUTO_TIMEOUT_MS, 30_000)?,
        manual_timeout_ms: timeout_setting(
            "manual_timeout_ms",
            MANUAL_TIMEOUT_MS,
            MANUAL_TIMEOUT_MAX_MS,
        )?,
        debounce_ms: debounce_setting()?,
    })
}

/// 命令面板上手说明（设置页按钮与 guide 命令共用）。
pub fn setup_guide_text() -> &'static str {
    "【FastTAB · 什么是 FIM】\n\
     FIM（Fill-In-the-Middle）= 根据光标「前面代码 + 后面代码」填中间缺失片段。本插件只走 FIM Completions（请求体为 prompt + suffix），不做聊天补全。\n\
     \n\
     【推荐：DeepSeek FIM 怎么配】\n\
     1) Settings › FastTAB › 连接\n\
        · Endpoint 填：https://api.deepseek.com/beta\n\
          （必须用 /beta，不要用 /v1；官方 FIM 在 beta）\n\
        · Model 填：deepseek-flash（或以探测列出的 ID 为准）\n\
     2) 点「打开 Secrets / 权限」，在 Secrets 填写 api-key（DeepSeek 控制台的 Key）。\n\
        不要把 Key 写进 Endpoint、Model 或普通设置。\n\
     3) 点「探测当前 Endpoint」，网络询问选 Always allow / 一直允许。\n\
     \n\
     其它兼容 FIM 的服务同理：填你的 Completions 基址 + 模型名 +（如需）Secrets 里的 Key，再 Probe。\n\
     配好后打字停顿出灰色提示，Tab 接受，Esc 取消；Alt+P 立即请求。"
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::mock::MockHost;

    fn configure(host: &MockHost, endpoint: &str, model: &str) {
        host.set_setting("endpoint", &serde_json::json!(endpoint).to_string());
        host.set_setting("model", &serde_json::json!(model).to_string());
    }

    #[test]
    fn shipped_schema_requires_manual_endpoint_and_model() {
        let schema: serde_json::Value =
            serde_json::from_str(include_str!("../settings-connection.json")).unwrap();
        assert_eq!(schema["properties"]["endpoint"]["default"], "");
        assert_eq!(schema["properties"]["model"]["default"], "");
        assert!(schema["properties"].get("backend").is_none());
        let host = MockHost::install().with_capabilities(&["storage"]);
        for key in ["endpoint", "model", "enabled"] {
            let page = if key == "enabled" {
                include_str!("../settings-setup.json")
            } else {
                include_str!("../settings-connection.json")
            };
            let page: serde_json::Value = serde_json::from_str(page).unwrap();
            host.set_setting(key, &page["properties"][key]["default"].to_string());
        }
        assert!(load().unwrap_err().contains("Endpoint"));
        configure(&host, "https://remote.example/v1", "");
        assert!(load().unwrap_err().contains("Model"));
        configure(&host, "https://remote.example/v1", "custom");
        assert_eq!(load().unwrap().model, "custom");
        let manifest = include_str!("../plugin.toml");
        assert!(manifest.contains(r#"id = "guide""#));
        assert!(manifest.contains(r#"id = "setup""#));
        assert!(!manifest.contains("use-local"));
        assert!(!manifest.contains("use-deepseek"));
        assert!(!manifest.contains("set-backend"));
    }
    #[test]
    fn validates_endpoint_and_exact_loopback() {
        for s in [
            "http://localhost.evil/v1",
            "http://evil/localhost",
            "https://a/?x=1",
            "https://a/#x",
            "https://u:p@a",
            "https://@a",
            "file:///x",
        ] {
            assert!(Endpoint::parse(s).is_err(), "{s}");
        }
        for s in [
            "http://localhost:11434",
            "http://127.0.0.2",
            "http://[::1]:11434",
        ] {
            assert!(Endpoint::parse(s).is_ok(), "{s}");
            assert!(Endpoint::is_loopback(&Url::parse(s).unwrap()));
        }
        assert!(Endpoint::parse("https://localhost.evil").is_ok());
        assert!(!Endpoint::is_loopback(
            &Url::parse("https://localhost.evil").unwrap()
        ));
        assert!(!Endpoint::is_loopback(
            &Url::parse("https://remote/127.0.0.1").unwrap()
        ));
    }
    #[test]
    fn version_and_full_endpoint_paths() {
        for (base, want) in [
            ("https://x", "https://x/v1/completions"),
            ("https://x/v1/", "https://x/v1/completions"),
            ("https://x/proxy/v2", "https://x/proxy/v2/completions"),
            (
                "https://x/proxy/v2/chat/completions",
                "https://x/proxy/v2/completions",
            ),
            ("https://x/completions", "https://x/completions"),
            (
                "https://api.deepseek.com/beta",
                "https://api.deepseek.com/beta/completions",
            ),
        ] {
            assert_eq!(Endpoint::parse(base).unwrap().api_url("completions"), want);
        }
        let beta = Endpoint::parse("https://api.deepseek.com/beta").unwrap();
        assert_eq!(beta.models_url(), "https://api.deepseek.com/models");
    }
    #[test]
    fn settings_and_storage_require_explicit_endpoint_and_model() {
        let host = MockHost::install().with_capabilities(&["storage"]);
        assert!(load().unwrap_err().contains("Endpoint"));
        configure(&host, "https://remote/v2", "");
        assert!(load().unwrap_err().contains("Model"));
        configure(&host, "https://remote/v2", "custom");
        host.set_setting("enabled", "false");
        assert!(!load().unwrap().enabled);
        storage::set("enabled", "true").unwrap();
        assert!(load().unwrap().enabled);
        storage::set("endpoint", "https://api.deepseek.com/beta").unwrap();
        storage::set("model", "deepseek-flash").unwrap();
        let c = load().unwrap();
        assert_eq!(c.endpoint.canonical(), "https://api.deepseek.com/beta");
        assert_eq!(c.model, "deepseek-flash");
    }
}

#[cfg(test)]
mod timeout_tests {
    use super::*;
    use openidea_plugin::mock::MockHost;

    fn with_connection(host: &MockHost) {
        host.set_setting(
            "endpoint",
            &serde_json::json!("http://localhost:11434").to_string(),
        );
        host.set_setting("model", &serde_json::json!("test-model").to_string());
    }

    #[test]
    fn numeric_schema_defaults_match_runtime_and_host_budget() {
        let host = MockHost::install().with_capabilities(&["storage"]);
        with_connection(&host);
        let c = load().unwrap();
        assert_eq!(c.auto_timeout_ms, AUTO_TIMEOUT_MS);
        assert_eq!(c.manual_timeout_ms, MANUAL_TIMEOUT_MS);
        let schema: serde_json::Value =
            serde_json::from_str(include_str!("../settings-advanced.json")).unwrap();
        for (key, default, min, max) in [
            ("auto_timeout_ms", AUTO_TIMEOUT_MS, 1_000, 30_000),
            (
                "manual_timeout_ms",
                MANUAL_TIMEOUT_MS,
                1_000,
                MANUAL_TIMEOUT_MAX_MS,
            ),
            ("debounce_ms", DEBOUNCE_MS, 0, DEBOUNCE_MAX_MS),
        ] {
            assert_eq!(schema["properties"][key]["type"], "integer");
            assert_eq!(schema["properties"][key]["default"], default);
            assert_eq!(schema["properties"][key]["minimum"], min);
            assert_eq!(schema["properties"][key]["maximum"], max);
            host.set_setting(key, &default.to_string());
        }
        assert_eq!(load().unwrap().manual_timeout_ms, MANUAL_TIMEOUT_MS);
        assert_eq!(load().unwrap().debounce_ms, DEBOUNCE_MS);
    }
    #[test]
    fn numeric_settings_bypass_legacy_storage_overrides() {
        let host = MockHost::install().with_capabilities(&["storage"]);
        storage::set("endpoint", "http://localhost:11434").unwrap();
        storage::set("model", "test-model").unwrap();
        storage::set("auto_timeout_ms", "invalid-stored-value").unwrap();
        storage::set("manual_timeout_ms", "1000").unwrap();
        host.set_setting("auto_timeout_ms", "12000");
        host.set_setting("manual_timeout_ms", "45000");
        host.set_setting("debounce_ms", "0");
        let c = load().unwrap();
        assert_eq!(c.auto_timeout_ms, 12_000);
        assert_eq!(c.manual_timeout_ms, 45_000);
        assert_eq!(c.debounce_ms, 0);
        host.set_setting("manual_timeout_ms", "32000");
        assert_eq!(load().unwrap().manual_timeout_ms, 32_000);
        host.set_setting("debounce_ms", "1500");
        assert_eq!(load().unwrap().debounce_ms, 1_500);
    }
    #[test]
    fn timeout_settings_reject_invalid_types_fractions_overflows_and_bounds() {
        let host = MockHost::install().with_capabilities(&["storage"]);
        with_connection(&host);
        for (key, default, minimum, maximum) in [
            ("auto_timeout_ms", AUTO_TIMEOUT_MS, 1_000, 30_000),
            (
                "manual_timeout_ms",
                MANUAL_TIMEOUT_MS,
                1_000,
                MANUAL_TIMEOUT_MAX_MS,
            ),
            ("debounce_ms", DEBOUNCE_MS, 0, DEBOUNCE_MAX_MS),
        ] {
            for raw in [
                "null",
                "true",
                "false",
                r#""8000""#,
                "[]",
                "{}",
                "8000.5",
                "8000.0",
                "-1",
                "18446744073709551616",
                "4294967296",
                "not-json",
            ] {
                host.set_setting(key, raw);
                let error = load().unwrap_err();
                assert!(error.contains(key), "{key} {raw}: {error}");
            }
            if minimum > 0 {
                host.set_setting(key, "0");
                assert!(load().unwrap_err().contains(key));
                host.set_setting(key, &(minimum - 1).to_string());
                assert!(load().unwrap_err().contains(key));
            }
            for raw in [minimum, maximum] {
                host.set_setting(key, &raw.to_string());
                assert!(load().is_ok());
            }
            host.set_setting(key, &(maximum + 1).to_string());
            assert!(load().unwrap_err().contains(key));
            host.set_setting(key, &default.to_string());
        }
    }
}
