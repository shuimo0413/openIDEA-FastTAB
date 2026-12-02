//! 请求体格式与输出清洗；代码前导空白视为有效数据，不可 trim。
//! 提示与后处理借鉴 Continue / Copilot 公开做法：稳定短指令、可多行补全、
//! 去散文/围栏/FIM 泄漏、去与前后文重叠；非抄专有实现。
use crate::context::{Mode, head};
use serde_json::{Value, json};

/// 多行函数级补全需要足够 token；仍远小于通用对话上限以控延迟。
fn max_tokens(mode: Mode) -> u32 {
    match mode {
        Mode::Manual => 256,
        Mode::Auto => 192,
    }
}

fn output_chars(mode: Mode) -> usize {
    match mode {
        Mode::Manual => 1200,
        Mode::Auto => 960,
    }
}

pub fn completions_body(
    prefix: &str,
    suffix: &str,
    model: &str,
    mode: Mode,
    language: &str,
    path: &str,
) -> String {
    // FIM 无 system 指令：用短文件头锚定语言，避免 Python 文件吐出裸 SQL。
    let prompt = fim_prompt(prefix, language, path);
    json!({
        "model": model,
        "prompt": prompt,
        "suffix": suffix,
        "max_tokens": max_tokens(mode),
        "stream": true,
        "temperature": 0,
        "stop": stops(mode),
    })
    .to_string()
}

fn effective_language(path: &str, language: &str) -> String {
    let trimmed = language.trim();
    if !trimmed.is_empty() {
        return trimmed.to_ascii_lowercase();
    }
    let ext = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let ext = ext.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    match ext {
        "py" | "pyw" => "python",
        "rs" => "rust",
        "js" | "mjs" | "cjs" => "javascript",
        "ts" | "tsx" => "typescript",
        "jsx" => "javascript",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "go" => "go",
        "c" => "c",
        "cc" | "cpp" | "cxx" | "hpp" => "cpp",
        "cs" => "csharp",
        "swift" => "swift",
        "rb" => "ruby",
        "php" => "php",
        "sql" => "sql",
        _ => "",
    }
    .into()
}


/// FIM prompt：在代码前加一行语言锚点（注释形态，尽量不破坏续写）。
fn fim_prompt(prefix: &str, language: &str, path: &str) -> String {
    let lang = effective_language(path, language);
    if lang.is_empty() {
        return prefix.to_owned();
    }
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("file");
    let header = match lang.as_str() {
        "python" => format!("# file: {name} | language: python\n"),
        "sql" => format!("-- file: {name} | language: sql\n"),
        _ => format!("// file: {name} | language: {lang}\n"),
    };
    format!("{header}{prefix}")
}

fn stops(mode: Mode) -> Value {
    // 多行：用空行结束一段；仍挡住常见 FIM/对话泄漏标记。
    let _ = mode;
    json!([
        "\n\n",
        "```",
        "<|fim_prefix|>",
        "<|fim_suffix|>",
        "<|fim_middle|>",
        "<fim_prefix>",
        "<fim_suffix>",
        "<fim_middle>",
        "<|cursor|>",
        "<|im_end|>",
        "<|endoftext|>"
    ])
}

/// Append same-event content before recognizing a string finish_reason or [DONE].
/// A content_filter rejection discards the entire accumulated suggestion.
pub fn append_stream_delta(acc: &mut String, data: &str) -> bool {
    let data = data.trim();
    if data.is_empty() || data == "[DONE]" {
        return data == "[DONE]";
    }
    let Ok(v) = serde_json::from_str::<Value>(data) else {
        return false;
    };
    let piece = v["choices"][0]["text"]
        .as_str()
        .or_else(|| v["choices"][0]["delta"]["text"].as_str());
    if let Some(piece) = piece {
        acc.push_str(piece);
    }
    let reason = v["choices"][0]["finish_reason"].as_str();
    if reason == Some("content_filter") {
        acc.clear();
    }
    reason.is_some()
}

/// 已凑齐一段可采纳补全（空行分隔），可提前关流。
pub fn first_action_ready(acc: &str) -> bool {
    acc.contains("\n\n") || acc.contains("\r\n\r\n")
}

pub fn clean(text: &str, mode: Mode, prefix: &str, suffix: &str) -> Option<String> {
    let mut text = text.strip_prefix('¦').unwrap_or(text);
    text = strip_fence(text)?;
    text = strip_prose_lead(text);
    text = strip_special_markers(text);
    // 空行后视为下一段，多行补全只取第一段。
    text = text.split("\n\n").next().unwrap_or(text);
    text = text.split("\r\n\r\n").next().unwrap_or(text);
    text = head(text, output_chars(mode));
    text = text.trim_end_matches(['\r', '\n']);
    if text.is_empty() {
        return None;
    }
    text = strip_prefix_overlap(prefix, text);
    text = strip_suffix_overlap(suffix, text);
    if text.trim().is_empty() || is_low_quality(prefix, text) {
        return None;
    }
    Some(text.to_owned())
}

fn strip_fence(mut text: &str) -> Option<&str> {
    if !text.starts_with("```") {
        return Some(text);
    }
    let (_, body) = text.split_once('\n')?;
    text = body;
    if let Some(i) = text.rfind("```")
        && text[i + 3..].trim().is_empty()
    {
        text = &text[..i];
        text = text
            .strip_suffix("\r\n")
            .or_else(|| text.strip_suffix('\n'))
            .unwrap_or(text);
    }
    Some(text)
}

fn strip_prose_lead(text: &str) -> &str {
    let lower = text.to_ascii_lowercase();
    for phrase in [
        "here is the code:",
        "here's the code:",
        "here is the completion:",
        "sure, here",
        "sure thing",
        "certainly,",
        "of course,",
        "the code should be:",
    ] {
        if lower.starts_with(phrase) {
            return text[phrase.len()..].trim_start_matches([' ', '\t', '\r', '\n']);
        }
    }
    text
}

fn strip_special_markers(mut text: &str) -> &str {
    for marker in [
        "<|fim_prefix|>",
        "<|fim_suffix|>",
        "<|fim_middle|>",
        "<fim_prefix>",
        "<fim_suffix>",
        "<fim_middle>",
        "<|cursor|>",
        "<CURSOR>",
        "{{FILL_HERE}}",
    ] {
        if let Some(rest) = text.strip_prefix(marker) {
            text = rest;
        }
        if let Some(i) = text.find(marker) {
            text = &text[..i];
        }
    }
    text
}

/// 模型常把行尾已有片段再吐一遍；Continue 同类后处理会去掉重叠。
/// 纯空白重叠不剥：补全前导缩进是有效数据。
fn strip_prefix_overlap<'a>(prefix: &str, completion: &'a str) -> &'a str {
    let line = prefix.rsplit(['\n', '\r']).next().unwrap_or(prefix);
    if line.is_empty() || completion.is_empty() {
        return completion;
    }
    let max = line.len().min(completion.len());
    let mut best = 0;
    for n in (1..=max).rev() {
        if !line.is_char_boundary(line.len() - n) || !completion.is_char_boundary(n) {
            continue;
        }
        let overlap = &completion[..n];
        if overlap.trim().is_empty() {
            continue;
        }
        if line.ends_with(overlap) {
            best = n;
            break;
        }
    }
    &completion[best..]
}

/// 若补全已撞上光标后文本，截到重叠前，避免重复插入。
fn strip_suffix_overlap<'a>(suffix: &str, completion: &'a str) -> &'a str {
    let follow = suffix.split(['\r', '\n']).next().unwrap_or(suffix);
    let follow = follow.trim_end();
    if follow.is_empty() || completion.is_empty() {
        return completion;
    }
    if let Some(i) = completion.find(follow) {
        return &completion[..i];
    }
    let max = follow.len().min(completion.len());
    for n in (1..=max).rev() {
        if !completion.is_char_boundary(completion.len() - n) || !follow.is_char_boundary(n) {
            continue;
        }
        if completion.ends_with(&follow[..n]) {
            return &completion[..completion.len() - n];
        }
    }
    completion
}

fn normalize_code(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn def_like_header(line: &str) -> bool {
    let line = line.trim_start();
    [
        "fn ",
        "def ",
        "async def ",
        "class ",
        "function ",
        "async function ",
        "impl ",
        "struct ",
        "enum ",
        "interface ",
        "trait ",
        "fun ",
        "func ",
        "pub fn ",
        "pub async fn ",
        "async fn ",
        "pub struct ",
        "pub enum ",
        "pub class ",
        "export function ",
        "export class ",
    ]
    .iter()
    .any(|s| line.starts_with(s))
        || (line.starts_with("pub(") && line.contains(" fn "))
}

/// 从 `def foo(` / `fn foo<` / `class Foo` 等抽出名字；抽不出则 None。
fn defined_name(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let rest = [
        "async def ",
        "async function ",
        "export default function ",
        "export function ",
        "export class ",
        "async fn ",
        "pub async fn ",
        "pub fn ",
        "pub struct ",
        "pub enum ",
        "pub trait ",
        "pub class ",
        "function ",
        "interface ",
        "extension ",
        "protocol ",
        "struct ",
        "trait ",
        "class ",
        "enum ",
        "type ",
        "func ",
        "fun ",
        "def ",
        "fn ",
        "impl ",
    ]
    .iter()
    .find_map(|p| line.strip_prefix(p))?;
    let name = rest
        .trim_start()
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '$')
        .next()
        .unwrap_or("");
    (!name.is_empty()).then_some(name)
}

fn prefix_defines_name(prefix: &str, name: &str) -> bool {
    for line in prefix.lines() {
        if def_like_header(line)
            && defined_name(line) == Some(name)
        {
            return true;
        }
    }
    false
}

/// 上文已有意图注释时，禁止再补「纯注释」。
fn redundant_comment_completion(prefix: &str, text: &str) -> bool {
    let significant: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if significant.is_empty() || !significant.iter().all(|l| crate::context::is_comment_line(l)) {
        return false;
    }
    prefix
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(6)
        .any(crate::context::is_intent_comment)
}

/// SynthCoder「code-echo」：整块复制或同名定义才抑制。
/// 风格相近的兄弟函数（如 create_user → update_user）必须放行，否则会「无建议」。
fn echoes_nearby_prefix(prefix: &str, text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let significant: Vec<&str> = trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if significant.len() < 2 && trimmed.len() < 40 {
        return false;
    }
    let norm = normalize_code(trimmed);
    if norm.len() < 24 {
        return false;
    }
    let prefix_norm = normalize_code(prefix);
    // 整段已在上文：真回声。
    if prefix_norm.contains(&norm) {
        return true;
    }
    // 同名定义已存在：再补一遍同名函数。
    if let Some(name) = significant.first().and_then(|l| defined_name(l))
        && prefix_defines_name(prefix, name)
    {
        return true;
    }
    false
}

fn is_low_quality(prefix: &str, text: &str) -> bool {
    let trimmed = text.trim();
    // 形如 abcdabcd 的块重复；单字符铺满（如界界界…）不算低质。
    if trimmed.len() >= 8 {
        let half = trimmed.len() / 2;
        if trimmed.is_char_boundary(half) {
            let (a, b) = trimmed.split_at(half);
            if a == b {
                let mut chars = a.chars();
                if let Some(first) = chars.next()
                    && chars.any(|c| c != first)
                {
                    return true;
                }
            }
        }
    }
    let line = prefix.rsplit(['\n', '\r']).next().unwrap_or(prefix);
    if !line.is_empty() && trimmed == line.trim() {
        return true;
    }
    if redundant_comment_completion(prefix, text) {
        return true;
    }
    echoes_nearby_prefix(prefix, text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finish_reasons_append_content_then_terminate() {
        for reason in ["stop", "length", "tool_calls", ""] {
            let mut acc = "before".to_string();
            let mut choice = json!({"text": " after"});
            choice["finish_reason"] = json!(reason);
            assert!(append_stream_delta(
                &mut acc,
                &json!({"choices": [choice]}).to_string(),
            ));
            assert_eq!(acc, "before after", "{reason}");
        }
    }

    #[test]
    fn null_missing_and_non_string_reasons_do_not_finish() {
        for reason in [Value::Null, json!(false), json!(0), json!({}), json!([])] {
            let mut acc = String::new();
            let choice = json!({"text": "x", "finish_reason": reason});
            assert!(!append_stream_delta(
                &mut acc,
                &json!({"choices": [choice]}).to_string(),
            ));
            assert_eq!(acc, "x");
        }
        for data in ["", " ", "{}", "{", r#"{"choices":[]}"#] {
            let mut acc = "keep".to_string();
            assert!(!append_stream_delta(&mut acc, data));
            assert_eq!(acc, "keep");
        }
        let mut acc = "partial".to_string();
        assert!(append_stream_delta(
            &mut acc,
            r#"{"choices":[{"text":" rejected","finish_reason":"content_filter"}]}"#,
        ));
        assert!(acc.is_empty());
    }

    #[test]
    fn appends_fim_sse_deltas_and_detects_done() {
        let mut fim = String::new();
        assert!(!append_stream_delta(
            &mut fim,
            r#"{"choices":[{"text":"ab"}]}"#,
        ));
        assert!(!append_stream_delta(
            &mut fim,
            r#"{"choices":[{"text":"cd"}]}"#,
        ));
        assert_eq!(fim, "abcd");
        assert!(append_stream_delta(&mut fim, "[DONE]"));
        assert!(first_action_ready("line\n\nmore"));
        assert!(!first_action_ready("line\nmore"));
        assert!(!first_action_ready("same-line"));
    }
    #[test]
    fn fim_prompt_and_mode_token_budgets() {
        for (mode, tokens) in [(Mode::Manual, 256), (Mode::Auto, 192)] {
            let fim: Value = serde_json::from_str(&completions_body(
                "PREFIX", "SUFFIX", "m", mode, "python", "svc.py",
            ))
            .unwrap();
            assert_eq!(fim["max_tokens"], tokens);
            assert_eq!(
                fim["prompt"],
                "# file: svc.py | language: python\nPREFIX"
            );
            assert_eq!(fim["suffix"], "SUFFIX");
            assert_eq!(fim["stream"], true);
        }
    }
    #[test]
    fn preserves_whitespace_and_strips_only_wrappers() {
        assert_eq!(
            clean("  return x ", Mode::Manual, "x = ", "").as_deref(),
            Some("  return x ")
        );
        assert_eq!(
            clean("```rust\r\n    value\r\n```", Mode::Auto, "", "").as_deref(),
            Some("    value")
        );
        assert_eq!(clean("¦ x", Mode::Auto, "", "").as_deref(), Some(" x"));
        assert!(clean("  ", Mode::Manual, "", "").is_none());
    }
    #[test]
    fn strips_overlap_prose_and_rejects_repeats() {
        assert_eq!(
            clean("omer", Mode::Auto, "cust", "").as_deref(),
            Some("omer")
        );
        // 行尾回声与整行回声均丢弃
        assert!(clean("customer", Mode::Auto, "let customer", "").is_none());
        assert!(clean("let customer", Mode::Auto, "let customer", "").is_none());
        assert_eq!(
            clean("value);", Mode::Auto, "x = ", ");").as_deref(),
            Some("value")
        );
        assert_eq!(
            clean("here is the code: foo", Mode::Auto, "", "").as_deref(),
            Some("foo")
        );
        assert!(clean("abcdabcd", Mode::Auto, "", "").is_none());
    }
    #[test]
    fn rejects_code_echo_of_function_already_above() {
        let prefix = r#"
def get_user_by_id_serice(id)-> UserVO:
    return UserVO(
        id=0,
        username="",
        email=None,
        age=None,
        create_time=datetime.now(),
    )

def get_user_by_id(id)-> UserVO:
    return UserVO(
        id=0,
        username="",
        email=None,
        age=None,
        create_time=datetime.now(),
    )

"#;
        let echo = r#"def get_user_by_id(id)-> UserVO:
    return UserVO(
        id=0,
        username="",
        email=None,
        age=None,
        create_time=datetime.now(),
    )"#;
        assert!(clean(echo, Mode::Auto, prefix, "").is_none());
        assert_eq!(
            clean("    return fetch(id)", Mode::Auto, "def load():\n", "").as_deref(),
            Some("    return fetch(id)")
        );
        // 风格相近的兄弟函数必须放行（否则 Alt+P 变成「无建议」）。
        let sibling = r#"def update_user(dto: UserUpdateDTO) -> dict:
    entity: UserEntity = to_entity(dto, entity=UserEntity)
    return {
        "username": entity.username,
        "email": entity.email,
    }"#;
        assert_eq!(
            clean(sibling, Mode::Auto, prefix, "").as_deref(),
            Some(sibling)
        );
        // 上文已有意图注释时，禁止再补纯注释。
        assert!(clean(
            "# 再写一个删除",
            Mode::Auto,
            "def create_user():\n    pass\n\n# 删除用户\n",
            ""
        )
        .is_none());
    }
    #[test]
    fn output_caps_are_unicode_safe_and_modes_explicit() {
        assert_eq!(
            clean("first\r\nsecond", Mode::Manual, "", "").unwrap(),
            "first\r\nsecond"
        );
        assert_eq!(
            clean("first\n\nsecond", Mode::Auto, "", "").unwrap(),
            "first"
        );
        assert_eq!(
            clean(&"界".repeat(1200), Mode::Auto, "", "")
                .unwrap()
                .chars()
                .count(),
            960
        );
        for body in [
            completions_body("", "", "m", Mode::Manual, "rust", "a.rs"),
            completions_body("", "", "m", Mode::Auto, "rust", "a.rs"),
        ] {
            let v: Value = serde_json::from_str(&body).unwrap();
            assert!(v["stop"].as_array().unwrap().contains(&json!("\n\n")));
            assert!(!v["stop"].as_array().unwrap().contains(&json!("\n")));
        }
    }
}
