//! FastTAB 补全编排：代码上下文与建议仅存内存；宿主提供整份 Document，而非视口。
mod api;
mod cache;
mod config;
mod context;
mod local;
mod prompt;

use context::Mode;
use openidea_plugin::host::{self, storage};
use openidea_plugin::providers::{self, InlineSuggestion, Providers};
use openidea_plugin::{Error, Invocation, NotificationLevel, Plugin, Position, register_plugin};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct FastTab {
    /// 自动补全最近一次已提示的错误文案，避免每个按键重复弹窗。
    last_auto_error: String,
}

/// 打字停顿后再打网：宿主会在续打时 Cancel；论文/VS 用 pause debounce 降低盲拒与闪烁。
fn wait_typing_pause(ms: u32) -> Result<(), Error> {
    // 单测不睡墙钟，避免整套 cargo test 被 debounce 拖慢。
    if ms == 0 || cfg!(test) {
        return Ok(());
    }
    let task = host::begin_task("FastTAB pause", true);
    let deadline = Instant::now() + Duration::from_millis(u64::from(ms));
    while Instant::now() < deadline {
        if task.is_cancelled() {
            return Err(Error::Cancelled);
        }
        task.report(0, None, None);
        std::thread::sleep(Duration::from_millis(40));
    }
    if task.is_cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(())
}

struct Suggestion {
    text: String,
}

struct TriggerResult {
    message: Option<String>,
    /// false：宿主已接受 inline trigger；灰字由 UI 异步绘制，此时弹「已显示」会早于幽灵字。
    notify: bool,
}

impl FastTab {
    fn clear_suggestions(&mut self) {
        // 缓存关闭期间无状态可清；保留钩子供配置变更路径调用。
    }

    fn fetch_suggestion(
        &mut self,
        doc: &providers::Document,
        at: Position,
        mode: Mode,
    ) -> Result<Option<Suggestion>, Error> {
        // 即使其它配置损坏，disabled 也必须能生效。
        if !config::enabled().map_err(Error::Invalid)? {
            return Ok(None);
        }
        let c = config::load().map_err(Error::Invalid)?;
        if !c.enabled {
            return Ok(None);
        }
        let Some(context) = context::extract(doc, at) else {
            return Ok(None);
        };
        // 暂时不走 LRU/ready：优先避免改上下文后仍显示旧幽灵字。
        if let Some(text) = local::supported(&doc.language)
            .then(|| local::suggest(&context))
            .flatten()
            .and_then(|s| prompt::clean(&s, mode, &context.prefix, &context.suffix))
        {
            return Ok(Some(Suggestion { text }));
        }
        // Auto：停顿后再请求；续打时宿主取消本调用。Alt+P（Manual）立即请求。
        if matches!(mode, Mode::Auto) {
            wait_typing_pause(c.debounce_ms)?;
        }
        // Cancelled 静默上抛：不写日志。
        let text = api::complete(&c, &context, &doc.language, &doc.path, mode)?;
        Ok(text.map(|text| Suggestion { text }))
    }

    fn trigger(&mut self, ctx: &Invocation) -> Result<TriggerResult, Error> {
        let editor = ctx
            .editor()
            .ok_or_else(|| Error::Invalid("请先聚焦一个编辑器。".into()))?;
        let before = editor.document()?;
        let selections = editor.selections()?;
        let [range] = selections.as_slice() else {
            return Err(Error::Invalid(
                "Alt+P 仅支持单个空选区（一个光标）。".into(),
            ));
        };
        if range.start != range.end {
            return Err(Error::Invalid(
                "请将光标放在无选中文本的位置后再按 Alt+P。".into(),
            ));
        }
        let doc = providers::Document {
            path: editor.path(),
            language: editor.language(),
            version: before.version,
            text: before.text,
        };
        // Alt+P：Manual 超时、无 debounce；仍不写入，只唤起灰色幽灵。
        let suggestion = match self.fetch_suggestion(&doc, range.end, Mode::Manual) {
            Err(Error::Cancelled) => {
                return Ok(TriggerResult {
                    message: None,
                    notify: false,
                });
            }
            other => other?,
        };
        if suggestion.is_none() {
            return Ok(TriggerResult {
                message: Some(
                    "无建议。请检查 enabled/model，或把光标放在可补全的代码位置。".into(),
                ),
                notify: true,
            });
        }
        // 宿主才能画灰色幽灵字；有 ide.commands 时唤起 Call Inline Completion。
        // execute_command 成功只表示命令已接受，不表示灰字已绘制（宿主常异步再调 provider）。
        match host::execute_command("editor.inlineCompletion.trigger", None) {
            Ok(_) => Ok(TriggerResult {
                message: None,
                notify: false,
            }),
            Err(Error::Cancelled) => Ok(TriggerResult {
                message: None,
                notify: false,
            }),
            Err(Error::Denied(_)) | Err(Error::NotFound(_)) => Ok(TriggerResult {
                message: Some(
                    "建议已生成（未写入）。请打字触发灰色提示，或命令面板运行 Call Inline Completion；Tab 接受。若要 Alt+P 直接弹出灰色，请授予 ide.commands。".into(),
                ),
                notify: true,
            }),
            Err(error) => Err(error),
        }
    }
}

impl Providers for FastTab {
    fn inline_completion(
        &mut self,
        doc: &providers::Document,
        at: Position,
    ) -> Option<InlineSuggestion> {
        // 后台调用无法弹出 net:ask；自定义主机请先交互运行 Probe。
        // 取消保持静默；其它失败弹一次 Warning，便于排查灰色提示不出现。
        match self.fetch_suggestion(doc, at, Mode::Auto) {
            Ok(Some(s)) => {
                self.last_auto_error.clear();
                Some(InlineSuggestion {
                    insert_text: s.text,
                    replace: None,
                })
            }
            Ok(None) => None,
            Err(Error::Cancelled) | Err(Error::Stale) => None,
            Err(error) => {
                let msg = error.to_string();
                if self.last_auto_error != msg {
                    self.last_auto_error = msg.clone();
                    host::notify(NotificationLevel::Warning, "FastTAB", &msg);
                }
                None
            }
        }
    }
}
fn argument(arg: Option<&str>, key: &str, hint: &str) -> Result<String, Error> {
    // 命令面板无参数时直接读 UI Settings，绝不回落到即将被覆盖的 storage 覆盖项。
    let value = match arg {
        Some(value) => Some(value.to_owned()),
        None => host::setting_string(key),
    };
    value
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::Invalid(hint.into()))
}
impl Plugin for FastTab {
    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let msg = match id {
            "trigger" => {
                let result = self.trigger(ctx)?;
                if result.notify {
                    if let Some(message) = &result.message {
                        host::notify(NotificationLevel::Info, "FastTAB", message);
                    }
                }
                return Ok(result.message);
            }
            "guide" => config::setup_guide_text().into(),
            "open-setup" => {
                host::open_settings(Some("setup"))?;
                "已打开 FastTAB › 快速上手。".into()
            }
            "open-api-key" => {
                host::open_permissions()?;
                "已打开插件权限 / Secrets 页：在 Secrets 填写 api-key（DeepSeek 等云端必填；不要写进 Endpoint）。本机无鉴权可跳过。".into()
            }
            "probe" => {
                match api::probe(&config::endpoint().map_err(Error::Invalid)?) {
                    Err(Error::Cancelled) => return Ok(None),
                    other => other?,
                }
            }
            "set-endpoint" => {
                let value = argument(
                    arg,
                    "endpoint",
                    "请在插件 Settings › 连接 填写 endpoint，或传入 FIM API 基址 URL。",
                )?;
                let endpoint = config::Endpoint::parse(&value).map_err(Error::Invalid)?;
                storage::set("endpoint", &endpoint.canonical())?;
                let _ = storage::delete("backend");
                self.clear_suggestions();
                // 交互命令可借 GET /models 拿到 net:ask 授权；不带密钥、不生成 token。
                let probe = match api::probe(&endpoint) {
                    Ok(note) => note,
                    Err(Error::Cancelled) => return Ok(None),
                    Err(_) => "网络授权/探测未完成。请运行 FastTAB: Probe，批准网络访问并检查 API 基路径。".into(),
                };
                format!(
                    "已保存 endpoint: {}（仅 FIM Completions）。请确认 Model 已在「连接」页填写。{probe}",
                    endpoint.canonical()
                )
            }
            "use-settings" => {
                for key in ["endpoint", "model", "backend", "enabled"] {
                    storage::delete(key)?;
                }
                self.clear_suggestions();
                "已清除命令覆盖项。现在由插件 Settings 控制 endpoint/model/enabled。".into()
            }
            "set-model" => {
                let model = argument(
                    arg,
                    "model",
                    "请在插件 Settings › 连接 填写 model，或传入服务商 /models 列出的精确模型 ID。",
                )?;
                storage::set("model", &model)?;
                self.clear_suggestions();
                format!("已设置 model 为 {model}。")
            }
            "toggle" => {
                let enabled = !config::enabled().map_err(Error::Invalid)?;
                storage::set("enabled", if enabled { "true" } else { "false" })?;
                self.clear_suggestions();
                format!("FastTAB 已{}。", if enabled { "开启" } else { "关闭" })
            }
            _ => return Err(Error::NotFound(format!("未知命令 {id}"))),
        };
        host::notify(NotificationLevel::Info, "FastTAB", &msg);
        Ok(Some(msg))
    }
}
register_plugin!(FastTab, providers);

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::{HttpResponse, mock::MockHost};
    use serde_json::Value;
    fn doc(text: &str) -> providers::Document {
        providers::Document {
            path: "/p/a.rs".into(),
            language: "rust".into(),
            version: 1,
            text: text.into(),
        }
    }
    fn response() -> HttpResponse {
        let chunk = serde_json::json!({"choices":[{"text":"  value"}]});
        HttpResponse {
            status: 200,
            headers: vec![],
            body: format!("data: {chunk}\n\ndata: [DONE]\n\n").into_bytes(),
        }
    }
    #[test]
    fn no_argument_commands_read_settings_not_stored_overrides_and_probe_endpoint() {
        let host =
            MockHost::install().with_capabilities(&["storage", "net:example.com", "secrets"]);
        host.set_secret("api-key", "must-not-send");
        storage::set("endpoint", "http://localhost:11434").unwrap();
        storage::set("model", "stale-model").unwrap();
        host.set_setting(
            "endpoint",
            &serde_json::json!("https://example.com/custom/v2/completions").to_string(),
        );
        host.set_setting("model", &serde_json::json!("settings-model").to_string());
        host.on_fetch(|r| {
            assert_eq!(r.method, "GET");
            assert_eq!(r.url, "https://example.com/custom/v2/models");
            assert!(r.headers.is_empty());
            assert!(r.body.is_none());
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: serde_json::json!({"data":[]}).to_string().into_bytes(),
            })
        });
        let mut plugin = FastTab::default();
        plugin
            .run_command("set-endpoint", &host.invocation(), None)
            .unwrap();
        assert_eq!(host.requests().len(), 1);
        // set-endpoint keeps any existing model; Settings model applies via set-model below.
        plugin
            .run_command("set-model", &host.invocation(), None)
            .unwrap();
        assert_eq!(config::load().unwrap().model, "settings-model");
    }
    #[test]
    fn endpoint_probe_failure_retains_configuration_with_actionable_note() {
        let host = MockHost::install().with_capabilities(&["storage", "net:example.com"]);
        host.on_fetch(|_| Err(Error::Failed("unavailable".into())));
        let message = FastTab::default()
            .run_command(
                "set-endpoint",
                &host.invocation(),
                Some("https://example.com/v9"),
            )
            .unwrap()
            .unwrap();
        assert!(message.contains("已保存 endpoint"));
        assert!(message.contains("网络授权/探测未完成"));
        assert!(message.contains("FastTAB: Probe"));
        assert_eq!(
            storage::get("endpoint").unwrap().as_deref(),
            Some("https://example.com/v9")
        );
    }
    #[test]
    fn use_settings_clears_overrides_and_restores_ui_control() {
        let host = MockHost::install().with_capabilities(&["storage"]);
        for key in ["endpoint", "model", "backend", "enabled"] {
            storage::set(key, "override").unwrap();
        }
        storage::set("unrelated", "keep").unwrap();
        host.set_setting(
            "endpoint",
            &serde_json::json!("http://localhost:11434").to_string(),
        );
        host.set_setting("model", &serde_json::json!("qwen-test").to_string());
        host.set_setting("enabled", "false");
        FastTab::default()
            .run_command("use-settings", &host.invocation(), None)
            .unwrap();
        for key in ["endpoint", "model", "backend", "enabled"] {
            assert!(storage::get(key).unwrap().is_none());
        }
        assert_eq!(storage::get("unrelated").unwrap().as_deref(), Some("keep"));
        let c = config::load().unwrap();
        assert_eq!(c.model, "qwen-test");
        assert!(!c.enabled);
    }
    #[test]
    fn missing_ui_setting_never_reuses_stored_command_value() {
        let host = MockHost::install().with_capabilities(&["storage"]);
        for (id, key) in [("set-endpoint", "endpoint"), ("set-model", "model")] {
            storage::set(key, "stale").unwrap();
            let error = FastTab::default()
                .run_command(id, &host.invocation(), None)
                .unwrap_err();
            assert!(error.to_string().contains("Settings"));
            assert_eq!(storage::get(key).unwrap().as_deref(), Some("stale"));
        }
    }
    #[test]
    fn guide_explains_api_and_api_key() {
        let host = MockHost::install().with_capabilities(&["storage"]);
        let message = FastTab::default()
            .run_command("guide", &host.invocation(), None)
            .unwrap()
            .unwrap();
        assert!(message.contains("FIM") || message.contains("Fill-In-the-Middle"));
        assert!(message.contains("api.deepseek.com/beta"));
        assert!(message.contains("deepseek-flash"));
        assert!(message.contains("api-key") || message.contains("Secrets"));
    }
    #[test]
    fn configured_network_without_suggestion_cache() {
        let host = MockHost::install().with_capabilities(&["storage", "net:localhost"]);
        storage::set("endpoint", "http://localhost:11434").unwrap();
        storage::set("model", "test-model").unwrap();
        host.on_fetch(|r| {
            assert_eq!(r.url, "http://localhost:11434/v1/completions");
            let v: Value = serde_json::from_slice(r.body.as_ref().unwrap()).unwrap();
            assert_eq!(v["model"], "test-model");
            assert!(v.get("prompt").is_some());
            assert!(v.get("suffix").is_some());
            Ok(response())
        });
        let mut p = FastTab::default();
        let d = doc("let x = ");
        for _ in 0..2 {
            assert_eq!(
                p.inline_completion(&d, Position::new(0, 8))
                    .unwrap()
                    .insert_text,
                "  value"
            );
        }
        assert_eq!(host.requests().len(), 2);
        let mut other = d.clone();
        other.path = "/p/b.rs".into();
        p.inline_completion(&other, Position::new(0, 8)).unwrap();
        assert_eq!(host.requests().len(), 3);
    }
    #[test]
    fn remote_without_model_is_actionable_and_does_not_fetch() {
        let host = MockHost::install().with_capabilities(&["storage"]);
        storage::set("endpoint", "https://example.com/v1").unwrap();
        let error = FastTab::default()
            .fetch_suggestion(&doc("x = "), Position::new(0, 4), Mode::Auto)
            .err()
            .unwrap();
        assert!(error.to_string().contains("Model") || error.to_string().contains("model"));
        assert!(host.requests().is_empty());
    }
    #[test]
    fn cancellation_is_silent_never_cached() {
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "net:localhost",
            "editor.read",
            "editor.write",
        ]);
        storage::set("endpoint", "http://localhost:11434").unwrap();
        storage::set("model", "test-model").unwrap();
        host.open_editor("/p/a.rs", "rust", "x = ", &[(0, 4, 0, 4)]);
        host.on_fetch(|_| Err(Error::Cancelled));
        let mut p = FastTab::default();
        assert!(
            p.run_command("trigger", &host.invocation(), None)
                .unwrap()
                .is_none()
        );
        assert!(host.notifications().is_empty());
        assert!(
            p.inline_completion(&doc("x = "), Position::new(0, 4))
                .is_none()
        );
        assert_eq!(host.requests().len(), 2);
        host.on_fetch(|_| Ok(response()));
        assert!(
            p.inline_completion(&doc("x = "), Position::new(0, 4))
                .is_some()
        );
        assert_eq!(host.requests().len(), 3);
    }
    #[test]
    fn trigger_never_writes_and_warms_auto_ghost_cache() {
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "net:localhost",
            "editor.read",
            "editor.write",
        ]);
        storage::set("endpoint", "http://localhost:11434").unwrap();
        storage::set("model", "test-model").unwrap();
        host.open_editor(
            "/p/a.rs",
            "rust",
            "let customer = 1; cust",
            &[(0, 22, 0, 22)],
        );
        let mut p = FastTab::default();
        let message = p
            .run_command("trigger", &host.invocation(), None)
            .unwrap()
            .unwrap();
        assert!(
            message.contains("Tab") || message.contains("灰色") || message.contains("就绪"),
            "{message}"
        );
        assert_eq!(host.editor_text(), "let customer = 1; cust");
        assert_eq!(
            p.inline_completion(&doc("let customer = 1; cust"), Position::new(0, 22))
                .unwrap()
                .insert_text,
            "omer"
        );
        host.open_editor("/p/a.rs", "rust", "x = ", &[(0, 4, 0, 4)]);
        host.on_fetch(|_| Ok(response()));
        p.run_command("trigger", &host.invocation(), None).unwrap();
        assert_eq!(host.editor_text(), "x = ");
        assert_eq!(
            p.inline_completion(&doc("x = "), Position::new(0, 4))
                .unwrap()
                .insert_text,
            "  value"
        );
        assert_eq!(host.requests().len(), 2);
    }
    #[test]
    fn trigger_with_ide_commands_stays_silent_without_cache() {
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "net:localhost",
            "editor.read",
            "editor.write",
            "ide.commands",
        ]);
        storage::set("endpoint", "http://localhost:11434").unwrap();
        storage::set("model", "test-model").unwrap();
        host.on_command("editor.inlineCompletion.trigger", |_| Ok(None));
        host.open_editor("/p/a.rs", "rust", "x = ", &[(0, 4, 0, 4)]);
        host.on_fetch(|_| Ok(response()));
        let mut p = FastTab::default();
        assert!(p
            .run_command("trigger", &host.invocation(), None)
            .unwrap()
            .is_none());
        assert!(host
            .notifications()
            .iter()
            .all(|n| !n.body.contains("已显示") && !n.body.contains("已就绪")));
        assert_eq!(
            p.inline_completion(
                &providers::Document {
                    path: "file:///other/a.rs".into(),
                    language: "rust".into(),
                    version: 1,
                    text: "x = ".into(),
                },
                Position::new(0, 4)
            )
            .unwrap()
            .insert_text,
            "  value"
        );
        assert_eq!(host.requests().len(), 2);
    }
    #[test]
    fn manual_rejects_multiple_and_nonempty_selections() {
        let host =
            MockHost::install().with_capabilities(&["storage", "editor.read", "editor.write"]);
        let mut p = FastTab::default();
        for sels in [vec![(0, 0, 0, 0), (0, 1, 0, 1)], vec![(0, 0, 0, 1)]] {
            host.open_editor("/p/a.rs", "rust", "abc", &sels);
            assert!(p.run_command("trigger", &host.invocation(), None).is_err());
            assert_eq!(host.editor_text(), "abc");
        }
    }
    #[test]
    fn manual_config_commands_do_not_invent_presets() {
        let host = MockHost::install().with_capabilities(&["storage"]);
        let mut p = FastTab::default();
        p.run_command(
            "set-endpoint",
            &host.invocation(),
            Some("https://example.com/v7"),
        )
        .unwrap();
        p.run_command("set-model", &host.invocation(), Some("my-model"))
            .unwrap();
        assert_eq!(config::load().unwrap().model, "my-model");
        p.run_command("toggle", &host.invocation(), None).unwrap();
        assert!(!config::enabled().unwrap());
        assert!(p
            .run_command("use-local", &host.invocation(), None)
            .is_err());
        assert!(p
            .run_command("use-deepseek-fim", &host.invocation(), None)
            .is_err());
        assert!(
            !host
                .storage()
                .keys()
                .any(|k| k.contains("key") || k.contains("code"))
        );
    }
    #[test]
    fn manual_deepseek_style_endpoint_uses_beta_completions() {
        let host = MockHost::install().with_capabilities(&["storage", "net:api.deepseek.com"]);
        storage::set("endpoint", "https://api.deepseek.com/beta").unwrap();
        storage::set("model", "deepseek-flash").unwrap();
        let mut p = FastTab::default();
        host.on_fetch(|r| {
            assert!(r.url.ends_with("/beta/completions"));
            let body: Value = serde_json::from_slice(r.body.as_ref().unwrap()).unwrap();
            assert_eq!(body["model"], "deepseek-flash");
            assert_eq!(
                body["prompt"],
                "# file: fib.py | language: python\ndef fib(a):\n"
            );
            assert_eq!(body["suffix"], "    return fib(a-1) + fib(a-2)\n");
            assert_eq!(body["stream"], true);
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: b"data: {\"choices\":[{\"text\":\"    if a < 2:\\n\"}]}\n\ndata: [DONE]\n\n"
                    .to_vec(),
            })
        });
        assert_eq!(
            p.inline_completion(
                &providers::Document {
                    path: "/p/fib.py".into(),
                    language: "python".into(),
                    version: 1,
                    text: "def fib(a):\n    return fib(a-1) + fib(a-2)\n".into(),
                },
                Position::new(1, 0)
            )
            .unwrap()
            .insert_text,
            "    if a < 2:"
        );
    }
}

#[cfg(test)]
mod timeout_regressions {
    use super::*;
    use openidea_plugin::{HttpResponse, mock::MockHost};
    #[test]
    fn changing_only_timeout_still_refetches_without_cache() {
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "net:localhost",
            "editor.read",
            "editor.write",
        ]);
        storage::set("endpoint", "http://localhost:11434").unwrap();
        storage::set("model", "test-model").unwrap();
        host.open_editor("/p/a.rs", "rust", "x = ", &[(0, 4, 0, 4)]);
        host.on_fetch(|r| {
            assert!(matches!(r.timeout_ms, Some(ms) if ms > 0 && ms <= 12_000));
            let chunk = serde_json::json!({"choices":[{"text":"value"}]});
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: format!("data: {chunk}\n\ndata: [DONE]\n\n").into_bytes(),
            })
        });
        let mut p = FastTab::default();
        let message = p
            .run_command("trigger", &host.invocation(), None)
            .unwrap()
            .unwrap();
        assert!(
            message.contains("Tab") || message.contains("灰色") || message.contains("就绪") || message.contains("生成"),
            "{message}"
        );
        assert_eq!(host.editor_text(), "x = ");
        host.set_setting("auto_timeout_ms", "4000");
        p.run_command("trigger", &host.invocation(), None).unwrap();
        let warmed = providers::Document {
            path: "/p/a.rs".into(),
            language: "rust".into(),
            version: 1,
            text: "x = ".into(),
        };
        assert_eq!(
            p.inline_completion(&warmed, Position::new(0, 4))
                .unwrap()
                .insert_text,
            "value"
        );
        assert_eq!(host.requests().len(), 3);
        assert_eq!(host.editor_text(), "x = ");
    }
    #[test]
    fn timeout_is_never_cached_and_auto_surfaces_once() {
        let host = MockHost::install().with_capabilities(&[
            "storage",
            "net:localhost",
            "editor.read",
            "editor.write",
        ]);
        storage::set("endpoint", "http://localhost:11434").unwrap();
        storage::set("model", "test-model").unwrap();
        host.open_editor("/p/a.rs", "rust", "x = ", &[(0, 4, 0, 4)]);
        host.on_fetch(|_| Err(Error::Failed("operation timed out".into())));
        let mut p = FastTab::default();
        for _ in 0..2 {
            let message = p
                .run_command("trigger", &host.invocation(), None)
                .unwrap_err()
                .to_string();
            assert!(message.contains("budget=12000 ms"));
            assert!(message.contains("mode=manual"));
        }
        let doc = providers::Document {
            path: "/p/a.rs".into(),
            language: "rust".into(),
            version: 1,
            text: "x = ".into(),
        };
        assert!(p.inline_completion(&doc, Position::new(0, 4)).is_none());
        assert!(p.inline_completion(&doc, Position::new(0, 4)).is_none());
        assert_eq!(host.requests().len(), 4);
        assert_eq!(host.notifications().len(), 1);
        assert!(host.notifications()[0].body.contains("budget=5000 ms"));
        assert_eq!(host.editor_text(), "x = ");
    }
}
