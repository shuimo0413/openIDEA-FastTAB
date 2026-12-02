//! FIM Completions 传输层。Probe 仅在命令路径做无凭证 GET /models，供 net:ask 授权主机。
//! 补全走 API 1.19 `fetch_stream` + SSE，首行就绪即关流（First Action）。
use crate::{
    config::{self, Config, Endpoint},
    context::{Context, Mode},
    prompt,
};
use openidea_plugin::{Error, HttpRequest, host};
use serde_json::Value;
use std::time::{Duration, Instant};
pub fn request(
    c: &Config,
    context: &Context,
    language: &str,
    path: &str,
    mode: Mode,
) -> HttpRequest {
    let body = prompt::completions_body(
        &context.prefix,
        &context.suffix,
        &c.model,
        mode,
        language,
        path,
    );
    let mut req = HttpRequest::post(
        &c.endpoint.api_url(config::COMPLETIONS_RESOURCE),
        body,
    )
    .header("Content-Type", "application/json")
    .header("Accept", "text/event-stream");
    // 密钥可选；宿主只解析已声明的 secret 占位符。
    if host::secret_is_set("api-key") {
        req = req.header("Authorization", "Bearer {{secret:api-key}}");
    }
    // timeout_ms 只约束等响应头；正文按块读，见 complete 内的 read 超时。
    req.timeout_ms = Some(c.timeout_ms(mode));
    req
}
pub fn complete(
    c: &Config,
    context: &Context,
    language: &str,
    path: &str,
    mode: Mode,
) -> Result<Option<String>, Error> {
    // 内联与命令初始墙钟预算约 5s；begin_task 可延到 60s，阻塞前立即 report 续命。
    let task = host::begin_task("FastTAB completion", true);
    let req = request(c, context, language, path, mode);
    let budget = Duration::from_millis(u64::from(c.timeout_ms(mode)));
    task.report(0, None, None);
    // Start immediately before the header wait; streaming shares this instant.
    let started = Instant::now();
    let stream = host::fetch_stream(&req).map_err(|e| transport_error(e, c, mode))?;
    if stream.status() != 200 {
        // 不回显响应体：可能含代码或反射出的密钥。
        let detail = match stream.status() {
            401 | 403 if !host::secret_is_set("api-key") => format!(
                "Completion HTTP {}。未配置 api-key：请在插件 Secrets 保存 API key 后重试；并运行 Probe 授权网络。",
                stream.status()
            ),
            401 | 403 => format!(
                "Completion HTTP {}。已发送 api-key 但仍被拒绝：请核对密钥、endpoint、model；Probe 只授权网络，不验证密钥。",
                stream.status()
            ),
            502 | 503 | 504 => format!(
                "Completion HTTP {}：中转/上游暂时不可用或过载，请稍后重试；也可换更快模型或提高 manual_timeout_ms。",
                stream.status()
            ),
            status => format!(
                "Completion HTTP {}。请检查 endpoint、model 与 api-key；运行 Probe 授权网络。",
                status
            ),
        };
        stream.close();
        return Err(Error::Invalid(detail));
    }
    // EventStream::next resets its timeout for every underlying read, even
    // for comments or partial events. Use Parser directly to bound each read.
    let result = collect_stream(
        |timeout_ms| {
            task.report(0, None, None);
            stream.read(64 << 10, timeout_ms)
        },
        || remaining_ms(budget, started.elapsed()),
    );
    // Close explicitly on terminal events, EOF, timeout and read errors. SDK
    // Drop also closes as a fallback, including Cancelled/Stale unwinding.
    stream.close();
    let acc = result.map_err(|e| transport_error(e, c, mode))?;
    Ok(prompt::clean(&acc, mode, &context.prefix, &context.suffix))
}

fn timeout_error() -> Error {
    Error::Failed("operation timed out".into())
}

/// Never pass zero downstream: expire a sub-millisecond remainder instead.
fn remaining_ms(budget: Duration, elapsed: Duration) -> Option<u32> {
    let ms = budget.checked_sub(elapsed)?.as_millis();
    (ms > 0).then(|| ms.min(u128::from(u32::MAX)) as u32)
}

fn collect_stream(
    mut read: impl FnMut(u32) -> Result<host::BodyChunk, Error>,
    mut remaining: impl FnMut() -> Option<u32>,
) -> Result<String, Error> {
    let mut parser = openidea_plugin::sse::Parser::new();
    let mut acc = String::new();
    loop {
        let timeout_ms = remaining().ok_or_else(timeout_error)?;
        let chunk = read(timeout_ms)?;
        // The host may return late; do not accept data or EOF past the budget.
        remaining().ok_or_else(timeout_error)?;
        for event in parser.push(&chunk.bytes) {
            if prompt::append_stream_delta(&mut acc, &event.data)
                || prompt::first_action_ready(&acc)
            {
                return Ok(acc);
            }
        }
        if chunk.done {
            return Ok(acc);
        }
        if chunk.bytes.is_empty() {
            return Err(timeout_error());
        }
    }
}
// SDK 无类型化超时。仅按宿主超时原文分类；绝不回显可能含 URL/密钥的原始错误。
fn transport_error(error: Error, c: &Config, mode: Mode) -> Error {
    if matches!(error, Error::Cancelled | Error::Stale) {
        return error;
    }
    let message = error.to_string().to_ascii_lowercase();
    let reason = if matches!(&error, Error::Failed(_))
        && ["timed out", "operation timeout", "request timeout"]
            .iter()
            .any(|s| message.contains(s))
    {
        "timed out"
    } else if matches!(&error, Error::Denied(_)) {
        "permission denied; run Probe and check network/secrets grants"
    } else if message.contains("connection refused") {
        "connection refused; check server availability"
    } else if message.contains("dns") || message.contains("resolve") {
        "name resolution failed; check endpoint and network"
    } else if message.contains("certificate") || message.contains("tls") {
        "TLS/certificate failure; check server certificate and proxy"
    } else if matches!(&error, Error::Invalid(_)) {
        "invalid transport configuration; check endpoint and secret configuration"
    } else {
        "transport failed; check endpoint, proxy and server availability"
    };
    let budget = c.timeout_ms(mode);
    let mode = match mode {
        Mode::Auto => "auto",
        Mode::Manual => "manual",
    };
    // 只暴露 origin：代理路径也可能含凭证。JSON 转义避免模型名注入控制字符。
    let endpoint = url::Url::parse(&c.endpoint.canonical())
        .unwrap()
        .origin()
        .ascii_serialization();
    let model = serde_json::to_string(&crate::context::head(&c.model, 128)).unwrap();
    Error::Failed(format!(
        "Completion {reason} (mode={mode}, budget={budget} ms, model={model}, endpoint={endpoint}). Host may shorten the budget; no retry was attempted.",
    ))
}
pub fn probe(endpoint: &Endpoint) -> Result<String, Error> {
    let task = host::begin_task("FastTAB probe", true);
    let mut req = HttpRequest::get(&endpoint.models_url());
    req.timeout_ms = Some(8000);
    task.report(0, None, None);
    let response = host::fetch(&req)?;
    match response.status {
        200 => {
            let value: Value = serde_json::from_str(&response.text()).map_err(|_| {
                Error::Invalid("Probe 已连通，但 /models 返回的不是合法 JSON。".into())
            })?;
            let data = value["data"].as_array().ok_or_else(|| {
                Error::Invalid(
                    "Probe 已连通，但 /models 没有 data 数组。请检查 API 基路径。".into(),
                )
            })?;
            let ids: Vec<&str> = data
                .iter()
                .filter_map(|m| m["id"].as_str())
                .take(20)
                .collect();
            Ok(format!(
                "无鉴权 /models 探测成功。模型：{}。请显式 Set Model；本次未测试密钥与生成。",
                if ids.is_empty() {
                    "(无)".into()
                } else {
                    ids.join(", ")
                }
            ))
        }
        401 | 403 => Ok(format!(
            "Probe 已连通服务器 (HTTP {})，但未测试鉴权：未发送密钥。请配置 api-key 与 model；这不是凭证校验成功。",
            response.status
        )),
        status => Err(Error::Invalid(format!(
            "Probe HTTP {status}。请检查 endpoint 与 API 基路径；未发送密钥，也未发起生成请求。"
        ))),
    }
}
#[cfg(test)]
fn sse_completion(text: &str) -> Vec<u8> {
    let chunk = serde_json::json!({"choices":[{"text": text}]});
    format!("data: {chunk}\n\ndata: [DONE]\n\n").into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::{HttpResponse, mock::MockHost};
    fn sample_config() -> Config {
        Config {
            endpoint: Endpoint::parse("https://example.com/v1").unwrap(),
            model: "m".into(),
            enabled: true,
            auto_timeout_ms: crate::config::AUTO_TIMEOUT_MS,
            manual_timeout_ms: crate::config::MANUAL_TIMEOUT_MS,
            debounce_ms: crate::config::DEBOUNCE_MS,
        }
    }
    fn sample_context() -> Context {
        Context {
            prefix: "x".into(),
            suffix: String::new(),
            offset: 1,
            whole_prefix: true,
            whole_suffix: true,
        }
    }
    #[test]
    fn fim_backend_attaches_optional_secret() {
        let host = MockHost::install().with_capabilities(&["secrets"]);
        host.set_secret("api-key", "test");
        let c = Config {
            endpoint: Endpoint::parse("https://example.com/v2").unwrap(),
            model: "custom".into(),
            enabled: true,
            auto_timeout_ms: crate::config::AUTO_TIMEOUT_MS,
            manual_timeout_ms: crate::config::MANUAL_TIMEOUT_MS,
            debounce_ms: crate::config::DEBOUNCE_MS,
        };
        let req = request(&c, &sample_context(), "rust", "a.rs", Mode::Auto);
        assert!(
            req.headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v == "Bearer {{secret:api-key}}")
        );
        assert!(req.url.ends_with("/v2/completions"));
    }
    #[test]
    fn probe_never_sends_secret_or_generates_and_401_is_not_credentials_success() {
        let host = MockHost::install().with_capabilities(&["net:example.com", "secrets"]);
        host.set_secret("api-key", "test");
        host.on_fetch(|r| {
            assert_eq!(r.method, "GET");
            assert!(r.url.ends_with("/v2/models"));
            assert!(r.body.is_none());
            assert!(
                !r.headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            );
            Ok(HttpResponse {
                status: 401,
                headers: vec![],
                body: vec![],
            })
        });
        let message =
            probe(&Endpoint::parse("https://example.com/v2/completions").unwrap()).unwrap();
        assert!(message.contains("不是凭证校验成功"));
    }
    #[test]
    fn http_401_without_secret_is_explicit() {
        let host = MockHost::install().with_capabilities(&["net:example.com"]);
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 401,
                headers: vec![],
                body: b"secret-token".to_vec(),
            })
        });
        let message = complete(&sample_config(), &sample_context(), "rust", "a.rs", Mode::Manual)
            .unwrap_err()
            .to_string();
        assert!(message.contains("HTTP 401"));
        assert!(message.contains("未配置 api-key"));
        assert!(!message.contains("secret-token"));
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    use openidea_plugin::{HttpResponse, mock::MockHost};
    #[test]
    fn optional_secret_is_resolved_for_fim() {
        let host = MockHost::install().with_capabilities(&["secrets", "net:example.com"]);
        let context = Context {
            prefix: "x = ".into(),
            suffix: String::new(),
            offset: 4,
            whole_prefix: true,
            whole_suffix: true,
        };
        for secret in [false, true] {
            if secret {
                host.set_secret("api-key", "test-token");
            }
            host.on_fetch(move |r| {
                let auth = r
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("authorization"));
                if secret {
                    assert_eq!(auth.unwrap().1, "Bearer test-token");
                } else {
                    assert!(auth.is_none());
                }
                assert!(r.url.ends_with("/completions"));
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: sse_completion("  result"),
                })
            });
            let c = Config {
                endpoint: Endpoint::parse("https://example.com/custom/v3").unwrap(),
                model: "chosen".into(),
                enabled: true,
                auto_timeout_ms: crate::config::AUTO_TIMEOUT_MS,
                manual_timeout_ms: crate::config::MANUAL_TIMEOUT_MS,
                debounce_ms: crate::config::DEBOUNCE_MS,
            };
            assert_eq!(
                complete(&c, &context, "rust", "a.rs", Mode::Auto)
                    .unwrap()
                    .as_deref(),
                Some("  result")
            );
        }
    }
    #[test]
    fn probe_lists_models_without_claiming_generation_or_credentials_work() {
        let host = MockHost::install().with_capabilities(&["net:example.com"]);
        host.on_fetch(|r| {
            assert_eq!(r.method, "GET");
            assert!(r.body.is_none());
            assert!(r.headers.is_empty());
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: serde_json::json!({"data":[{"id":"provider-model"}]})
                    .to_string()
                    .into_bytes(),
            })
        });
        let result = probe(&Endpoint::parse("https://example.com/v2").unwrap()).unwrap();
        assert!(result.contains("provider-model"));
        assert!(result.contains("未测试密钥与生成"));
    }
}

#[cfg(test)]
mod timeout_tests {
    use super::*;
    use openidea_plugin::{HttpResponse, mock::MockHost};
    fn config() -> Config {
        Config {
            endpoint: Endpoint::parse("https://example.com/private-path").unwrap(),
            model: "chosen-model".into(),
            enabled: true,
            auto_timeout_ms: 7_000,
            manual_timeout_ms: 42_000,
            debounce_ms: 0,
        }
    }
    fn context() -> Context {
        Context {
            prefix: "PRIVATE_CODE = ".into(),
            suffix: String::new(),
            offset: 15,
            whole_prefix: true,
            whole_suffix: true,
        }
    }
    #[test]
    fn modes_send_budgets_streaming_and_short_outputs() {
        let host = MockHost::install().with_capabilities(&["net:example.com"]);
        for mode in [Mode::Auto, Mode::Manual] {
            let c = config();
            let budget = c.timeout_ms(mode);
            host.on_fetch(move |r| {
                assert!(matches!(r.timeout_ms, Some(ms) if ms > 0 && ms <= budget));
                assert!(
                    r.headers
                        .iter()
                        .any(|(k, v)| k == "Accept" && v == "text/event-stream")
                );
                let body: Value = serde_json::from_slice(r.body.as_ref().unwrap()).unwrap();
                assert_eq!(body["stream"], true);
                assert_eq!(body["model"], "chosen-model");
                assert!(body.get("prompt").is_some());
                assert!(body.get("suffix").is_some());
                assert_eq!(
                    body["max_tokens"],
                    if mode == Mode::Manual { 256 } else { 192 }
                );
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: sse_completion("value"),
                })
            });
            assert_eq!(
                complete(&c, &context(), "rust", "a.rs", mode)
                    .unwrap()
                    .as_deref(),
                Some("value")
            );
        }
        assert_eq!(host.requests().len(), 2);
        assert_eq!(host.tasks().len(), 2);
        assert!(host.tasks().iter().all(|t| !t.reports.is_empty()));
    }

    #[test]
    fn early_stops_after_blank_line_without_waiting_for_done() {
        let host = MockHost::install().with_capabilities(&["net:example.com"]);
        host.on_fetch(|_| {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: b"data: {\"choices\":[{\"text\":\"first\\n\\nignored\"}]}\n\n".to_vec(),
            })
        });
        assert_eq!(
            complete(&config(), &context(), "rust", "a.rs", Mode::Auto)
                .unwrap()
                .as_deref(),
            Some("first")
        );
    }
    #[test]
    fn timeout_reports_correct_mode_and_budget_without_sensitive_data() {
        let host = MockHost::install().with_capabilities(&["net:example.com"]);
        for (mode, budget, name) in [
            (Mode::Auto, "7000", "auto"),
            (Mode::Manual, "42000", "manual"),
        ] {
            host.on_fetch(|_| {
                Err(Error::Failed(
                    "operation timed out https://secret-url/token PRIVATE_CODE secret-token".into(),
                ))
            });
            let error = complete(&config(), &context(), "rust", "a.rs", mode)
                .unwrap_err()
                .to_string();
            assert!(error.contains("timed out"));
            assert!(error.contains(&format!("mode={name}")));
            assert!(error.contains(&format!("budget={budget} ms")));
            assert!(error.contains("chosen-model"));
            assert!(error.contains("https://example.com"));
            for private in ["private-path", "secret-url", "PRIVATE_CODE", "secret-token"] {
                assert!(!error.contains(private));
            }
        }
        assert_eq!(host.requests().len(), 2);
    }
    #[test]
    fn cancellation_is_not_rewritten_and_never_retries() {
        let host = MockHost::install().with_capabilities(&["net:example.com"]);
        host.on_fetch(|_| Err(Error::Cancelled));
        assert_eq!(
            complete(&config(), &context(), "rust", "a.rs", Mode::Manual),
            Err(Error::Cancelled)
        );
        assert_eq!(host.requests().len(), 1);
    }
    #[test]
    fn non_timeout_diagnostics_remain_distinct_and_safe() {
        for (error, expected) in [
            (Error::Denied("secret-token".into()), "permission denied"),
            (
                Error::Invalid("secret-token".into()),
                "invalid transport configuration",
            ),
            (
                Error::Failed("connection refused secret-token".into()),
                "connection refused",
            ),
            (
                Error::Failed("certificate secret-token".into()),
                "TLS/certificate",
            ),
            (
                Error::Failed("dns error secret-token".into()),
                "name resolution",
            ),
            (
                Error::Failed(
                    "error sending request for https://timeout.example/secret-token".into(),
                ),
                "transport failed",
            ),
        ] {
            let message = transport_error(error, &config(), Mode::Manual).to_string();
            assert!(message.contains(expected), "{message}");
            assert!(!message.contains("secret-token"));
            assert!(!message.contains("timed out"));
        }
    }
    #[test]
    fn auth_and_http_errors_do_not_retry_or_echo_bodies() {
        let host = MockHost::install().with_capabilities(&["net:example.com"]);
        for status in [400, 401, 403, 404, 422] {
            host.on_fetch(move |_| {
                Ok(HttpResponse {
                    status,
                    headers: vec![],
                    body: b"secret-token PRIVATE_CODE".to_vec(),
                })
            });
            let message = complete(&config(), &context(), "rust", "a.rs", Mode::Manual)
                .unwrap_err()
                .to_string();
            assert!(message.contains(&format!("HTTP {status}")));
            assert!(!message.contains("secret-token"));
            assert!(!message.contains("PRIVATE_CODE"));
        }
        assert_eq!(host.requests().len(), 5);
    }
    #[test]
    fn terminal_rejection_eof_and_http_errors_release_stream_slots() {
        let host = MockHost::install().with_capabilities(&["net:example.com"]);
        let c = config();
        for kind in 0..4 {
            host.on_fetch(move |_| {
                let body = match kind {
                    0 => b"data: {\"choices\":[{\"text\":\"value\",\"finish_reason\":\"stop\"}]}\n\n".to_vec(),
                    1 => b"data: {\"choices\":[{\"text\":\"partial\",\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"finish_reason\":\"content_filter\"}]}\n\n".to_vec(),
                    2 => Vec::new(),
                    _ => b"private response".to_vec(),
                };
                Ok(HttpResponse { status: if kind == 3 { 503 } else { 200 }, headers: vec![], body })
            });
            for _ in 0..12 {
                let result = complete(&c, &context(), "rust", "a.rs", Mode::Auto);
                match kind {
                    0 => assert_eq!(result.unwrap().as_deref(), Some("value")),
                    1 | 2 => assert_eq!(result.unwrap(), None),
                    _ => assert!(result.unwrap_err().to_string().contains("503")),
                }
            }
        }
        assert_eq!(host.requests().len(), 48);
    }

    #[test]
    fn probe_keeps_independent_eight_second_task_backed_budget() {
        let host = MockHost::install().with_capabilities(&["net:example.com"]);
        host.on_fetch(|r| {
            assert_eq!(r.timeout_ms, Some(8_000));
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: br#"{"data":[]}"#.to_vec(),
            })
        });
        probe(&config().endpoint).unwrap();
        assert_eq!(host.tasks().len(), 1);
        assert!(!host.tasks()[0].reports.is_empty());
    }
}

#[cfg(test)]
mod stream_budget_tests {
    use super::*;
    use std::cell::Cell;

    fn chunk(bytes: &[u8], done: bool) -> host::BodyChunk {
        host::BodyChunk {
            bytes: bytes.to_vec(),
            done,
        }
    }

    #[test]
    fn millisecond_budget_expires_without_ever_returning_zero() {
        let budget = Duration::from_millis(10);
        assert_eq!(remaining_ms(budget, Duration::ZERO), Some(10));
        assert_eq!(remaining_ms(budget, Duration::from_micros(8_001)), Some(1));
        assert_eq!(remaining_ms(budget, Duration::from_micros(9_001)), None);
        assert_eq!(remaining_ms(budget, budget), None);
        assert_eq!(remaining_ms(budget, Duration::from_millis(11)), None);
        assert_eq!(remaining_ms(Duration::ZERO, Duration::ZERO), None);
    }

    #[test]
    fn headers_comments_and_split_events_share_one_deadline() {
        let elapsed = Cell::new(30);
        let mut timeouts = Vec::new();
        let result = collect_stream(
            |ms| {
                timeouts.push(ms);
                elapsed.set(elapsed.get() + 20);
                Ok(chunk(
                    if timeouts.len() == 1 {
                        b": ping\n\n"
                    } else {
                        b"data: {"
                    },
                    false,
                ))
            },
            || {
                remaining_ms(
                    Duration::from_millis(100),
                    Duration::from_millis(elapsed.get()),
                )
            },
        );
        assert_eq!(timeouts, [70, 50, 30, 10]);
        assert!(result.unwrap_err().to_string().contains("timed out"));
    }

    #[test]
    fn no_read_after_exhausted_headers_and_late_result_is_rejected() {
        assert!(collect_stream(|_| panic!("budget exhausted before read"), || None).is_err());
        for done in [false, true] {
            let mut checks = 0;
            let result = collect_stream(
                |_| Ok(chunk(b"data: [DONE]\n\n", done)),
                || {
                    checks += 1;
                    (checks == 1).then_some(1)
                },
            );
            assert!(result.is_err());
        }
    }

    #[test]
    fn terminal_events_preserve_content_and_skip_later_events_and_reads() {
        for reason in ["stop", "length", ""] {
            let first = serde_json::json!({"text":"value","finish_reason":null});
            let last = serde_json::json!({"text":"!","finish_reason":reason});
            let bytes = format!(
                "data: {}\n\ndata: {}\n\ndata: {{\"choices\":[{{\"text\":\"bad\"}}]}}\n\n",
                serde_json::json!({"choices":[first]}),
                serde_json::json!({"choices":[last]})
            );
            let mut reads = 0;
            let result = collect_stream(
                |_| {
                    reads += 1;
                    assert_eq!(reads, 1, "must stop without waiting for EOF or DONE");
                    Ok(chunk(bytes.as_bytes(), false))
                },
                || Some(100),
            )
            .unwrap();
            assert_eq!(result, "value!");
        }
    }

    #[test]
    fn done_eof_empty_reads_and_read_errors_keep_existing_semantics() {
        let mut reads = 0;
        assert_eq!(
            collect_stream(
                |_| {
                    reads += 1;
                    assert_eq!(reads, 1);
                    Ok(chunk(b"data: [DONE]\n\n", false))
                },
                || Some(1)
            )
            .unwrap(),
            ""
        );
        assert_eq!(
            collect_stream(|_| Ok(chunk(b"", true)), || Some(1)).unwrap(),
            ""
        );
        assert!(collect_stream(|_| Ok(chunk(b"", false)), || Some(1)).is_err());
        for error in [
            Error::Cancelled,
            Error::Stale,
            Error::Failed("read failed".into()),
        ] {
            let result = collect_stream(|_| Err(error.clone()), || Some(1));
            assert_eq!(result, Err(error));
        }
    }
}
