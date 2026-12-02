//! 宿主提供整份 Document，而非视口。仅复制有界窗口。
//! 定位光标只扫行分隔符，不扫整份文档 token。
//! 作用域提示是行级启发式，刻意不做 AST。
//! 仅 FIM：前后文按 Completions 预算裁剪，允许行中填空。
use openidea_plugin::{Position, providers::Document};
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Alt+P / 显式触发：更长超时、无打字停顿 debounce。
    Manual,
    /// 打字自动幽灵字：短超时 + debounce_ms 停顿后再请求。
    Auto,
}
#[derive(Clone, Debug)]
pub struct Context {
    pub prefix: String,
    pub suffix: String,
    #[allow(dead_code)] // 缓存键 / 续写复用仍依赖
    pub offset: usize,
    pub whole_prefix: bool,
    #[allow(dead_code)] // 缓存键 / 续写复用仍依赖
    pub whole_suffix: bool,
}
pub fn head(s: &str, max: usize) -> &str {
    s.char_indices().nth(max).map_or(s, |(i, _)| &s[..i])
}
pub fn tail(s: &str, max: usize) -> &str {
    let start = s
        .char_indices()
        .rev()
        .take(max)
        .last()
        .map_or(s.len(), |(i, _)| i);
    &s[start..]
}
fn caret_offset(text: &str, at: Position) -> Option<usize> {
    let mut start = 0;
    for _ in 0..at.line {
        start += text[start..].find('\n')? + 1;
    }
    let mut units = 0;
    for (i, ch) in text[start..].char_indices() {
        if units == at.character {
            return Some(start + i);
        }
        if ch == '\n' || ch == '\r' {
            return None;
        }
        units += ch.len_utf16() as u32;
        if units > at.character {
            return None;
        }
    }
    (units == at.character).then_some(text.len())
}
fn indentation(line: &str) -> usize {
    line.chars()
        .take_while(|c| matches!(c, ' ' | '\t'))
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}
fn header(line: &str) -> bool {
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
        "type ",
        "fun ",  // Kotlin
        "func ", // Swift / Go 偶见
        "extension ",
        "protocol ",
        "pub fn ",
        "pub async fn ",
        "async fn ",
        "pub struct ",
        "pub enum ",
        "pub trait ",
        "pub class ",
        "export function ",
        "export class ",
        "export default function ",
    ]
    .iter()
    .any(|s| line.starts_with(s))
        || (line.starts_with("pub(") && line.contains(" fn "))
        || is_partial_definition(line)
}

/// 正在键入的定义头（尚无 `{` / `:` 体），多语言通用。
fn is_partial_definition(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() || t.contains('{') || t.ends_with(':') {
        return false;
    }
    const KEYWORDS: &[&str] = &[
        "def",
        "async def",
        "fn",
        "async fn",
        "pub fn",
        "pub async fn",
        "class",
        "struct",
        "enum",
        "interface",
        "trait",
        "type",
        "fun",
        "func",
        "function",
        "async function",
        "impl",
        "extension",
        "protocol",
        "export function",
        "export class",
    ];
    KEYWORDS.iter().any(|k| {
        t == *k
            || t.starts_with(&format!("{k} "))
            || t.starts_with(&format!("{k}("))
            || t.starts_with(&format!("{k}<"))
    })
}
/// Lexical brace count, not an AST. Common quotes and comments are skipped.
fn brace_balance(text: &str) -> i32 {
    let mut chars = text.chars().peekable();
    let mut quote = None;
    let mut line_comment = false;
    let mut block_comment = false;
    let mut balance = 0;
    while let Some(ch) = chars.next() {
        if line_comment {
            if ch == '\n' {
                line_comment = false;
            }
            continue;
        }
        if block_comment {
            if ch == '*' && chars.peek() == Some(&'/') {
                chars.next();
                block_comment = false;
            }
            continue;
        }
        if let Some(q) = quote {
            if ch == char::from(92) {
                chars.next();
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '/' && chars.peek() == Some(&'/') {
            chars.next();
            line_comment = true;
        } else if ch == '/' && chars.peek() == Some(&'*') {
            chars.next();
            block_comment = true;
        } else if ch == '#' {
            line_comment = true;
        } else if ch == char::from(34) || ch == char::from(39) || ch == '`' {
            quote = Some(ch);
        } else if ch == '{' {
            balance += 1;
        } else if ch == '}' {
            balance -= 1;
            // Once this header's opening brace closes, a later anonymous
            // block must not reactivate the finished function/class.
            if balance <= 0 {
                return 0;
            }
        }
    }
    balance
}
/// Select the nearest active function/class-like header within the budget.
/// Brace/indentation checks are heuristics, not AST scope guarantees.
fn scoped_prefix(before: &str, budget: usize) -> &str {
    let window = tail(before, budget);
    let truncated = window.len() != before.len();
    let mut lines = Vec::new();
    let mut offset = 0;
    for line in window.split_inclusive('\n') {
        lines.push((offset, line));
        offset += line.len();
    }
    for (index, &(start, line)) in lines.iter().enumerate().rev() {
        let cut_first_line =
            truncated && start == 0 && !before[..before.len() - window.len()].ends_with('\n');
        if cut_first_line || !header(line) {
            continue;
        }
        let body = &window[start..];
        let active = if line.contains('{') {
            brace_balance(body) > 0
        } else if line.trim_end().ends_with(':') {
            let indent = indentation(line);
            let no_dedent = lines[index + 1..]
                .iter()
                .all(|(_, line)| line.trim().is_empty() || indentation(line) > indent);
            let current = window.rsplit('\n').next().unwrap_or("");
            no_dedent && indentation(current) > indent
        } else {
            false
        };
        if active {
            return body;
        }
    }
    if truncated {
        // Align to a complete line/statement if possible, retaining a giant
        // current line when no usable boundary fits the strict budget.
        if let Some(i) = window.find('\n')
            && i + 1 < window.len()
        {
            return &window[i + 1..];
        }
        if let Some(i) = window.find(';')
            && i + 1 < window.len()
        {
            return &window[i + 1..];
        }
    }
    window
}
fn bounded_suffix(after: &str, budget: usize) -> &str {
    let window = head(after, budget);
    if window.len() < after.len() && !window.ends_with('\n') {
        if let Some(i) = window.rfind('\n') {
            return &window[..i + 1];
        }
        if let Some(i) = window.rfind(';') {
            return &window[..i + 1];
        }
    }
    window
}

/// 识别「要写什么」的意图注释，排除 noqa/pyright 等工具注释。
/// 支持 `#` / `//` / `--`（SQL）等常见行注释。
pub fn is_intent_comment(line: &str) -> bool {
    let trimmed = line.trim();
    let body = if let Some(rest) = trimmed.strip_prefix("//") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix('#') {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("--") {
        rest
    } else {
        return false;
    };
    let body = body.trim();
    if body.is_empty() || !body.chars().any(|c| c.is_alphabetic()) {
        return false;
    }
    let lower = body.to_ascii_lowercase();
    for skip in [
        "noqa",
        "type: ignore",
        "pyright:",
        "pylint:",
        "fmt:",
        "prettier-",
        "eslint-",
        "region",
        "endregion",
        "eslint ",
        "nolint",
        "todo",
        "fixme",
        "xxx",
        "hack",
    ] {
        if lower.starts_with(skip) {
            return false;
        }
    }
    true
}

pub fn is_comment_line(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("//")
        || t.starts_with('#')
        || t.starts_with("--")
        || t.starts_with("/*")
        || t.starts_with('*')
}

/// 光标前最近非空内容若是意图注释（或注释后只键入了半截 `def`/`fn`）：
/// 保留最近定义块作风格范例，绝不能只剩注释。
fn intent_focused_prefix(prefix: &str) -> String {
    let mut start = 0;
    let mut intent_at = None;
    for line in prefix.split_inclusive('\n') {
        let end = start + line.len();
        if !line.trim().is_empty() {
            if is_intent_comment(line) {
                intent_at = Some(start);
            } else if intent_at.is_some() && is_partial_definition(line) {
                // `# 修改用户` 后刚打出 `def`：仍算意图续写，不清空。
            } else {
                intent_at = None;
            }
        }
        start = end;
    }
    let Some(at) = intent_at.filter(|at| *at > 0) else {
        return prefix.to_owned();
    };
    let before = &prefix[..at];
    let intent = &prefix[at..];
    let mut header_at = None;
    let mut pos = 0;
    for line in before.split_inclusive('\n') {
        let end = pos + line.len();
        // 完整定义才当风格范例；半截 def 不算。
        if header(line) && !is_partial_definition(line) {
            header_at = Some(pos);
        }
        pos = end;
    }
    // 放大风格窗：便于模仿邻近完整函数（多语言通用）。
    let style = match header_at {
        Some(h) => tail(&before[h..], 900),
        None => tail(before, 400),
    };
    if style.is_empty() {
        intent.to_owned()
    } else if style.ends_with('\n') {
        format!("{style}{intent}")
    } else {
        format!("{style}\n{intent}")
    }
}

pub fn extract(doc: &Document, at: Position) -> Option<Context> {
    let offset = caret_offset(&doc.text, at)?;
    let (before, after) = doc.text.split_at(offset);
    // FIM 前后文：更能看到周围代码并模仿；仍远小于 Copilot 全仓上下文。
    let prefix = intent_focused_prefix(scoped_prefix(before, 2800));
    let suffix = bounded_suffix(after, 480);
    if suffix.len() < after.len() && !suffix.contains(['\r', '\n']) {
        return None;
    }
    Some(Context {
        whole_prefix: prefix == before,
        whole_suffix: suffix.len() == after.len(),
        prefix,
        suffix: suffix.into(),
        offset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn doc(text: String) -> Document {
        Document {
            path: "a.rs".into(),
            language: "rust".into(),
            version: 1,
            text,
        }
    }
    #[test]
    fn closed_method_is_not_reactivated_by_later_block() {
        let text = "impl Outer {\n    fn previous() { old(); }\n    {\n        value = ";
        let d = doc(text.into());
        let at = openidea_plugin::text::position(&d.text, d.text.len());
        assert_eq!(extract(&d, at).unwrap().prefix, text);
    }
    #[test]
    fn suffix_trims_partial_line_at_budget_boundary() {
        let text = format!("x = \n{}\nnext", "界".repeat(500));
        let d = doc(text);
        assert_eq!(extract(&d, Position::new(0, 4)).unwrap().suffix, "\n");
    }
    #[test]
    fn selects_active_scope_and_excludes_previous_function() {
        for (text, expected) in [
            (
                "def previous():\n    old = 1\n\ndef current():\n    result = ",
                "def current():\n    result = ",
            ),
            (
                "fn previous() { old(); }\nfn current() {\n    result = ",
                "fn current() {\n    result = ",
            ),
            (
                "class Container:\n    def previous(self):\n        old = 1\n    def current(self):\n        result = ",
                "    def current(self):\n        result = ",
            ),
            (
                "class Container:\n    def previous(self):\n        old = 1\n    result = ",
                "class Container:\n    def previous(self):\n        old = 1\n    result = ",
            ),
        ] {
            let d = doc(text.into());
            let at = openidea_plugin::text::position(&d.text, d.text.len());
            let context = extract(&d, at).unwrap();
            assert_eq!(context.prefix, expected);
            assert!(!context.whole_prefix || expected == text);
        }
    }
    #[test]
    fn aligns_truncated_lines_and_statements_with_strict_budgets() {
        let text = format!("{}\nlet valid = 1;\nx = ", "界".repeat(3000));
        let d = doc(text);
        let at = openidea_plugin::text::position(&d.text, d.text.len());
        let c = extract(&d, at).unwrap();
        assert_eq!(c.prefix, "let valid = 1;\nx = ");
        let text = format!("{};x = ", "界".repeat(3000));
        let d = doc(text);
        let at = openidea_plugin::text::position(&d.text, d.text.len());
        assert_eq!(extract(&d, at).unwrap().prefix, "x = ");
    }
    #[test]
    fn invalid_utf16_and_out_of_bounds_positions_are_rejected() {
        let d = doc("😀x\r\nnext".into());
        for at in [
            Position::new(0, 1),
            Position::new(0, 4),
            Position::new(0, 500),
            Position::new(1, 5),
            Position::new(2, 0),
        ] {
            assert!(extract(&d, at).is_none(), "{at:?}");
        }
        assert_eq!(
            extract(&d, Position::new(1, 4)).unwrap().offset,
            d.text.len()
        );
    }
    #[test]
    fn giant_line_respects_fim_budget_and_utf8() {
        let d = doc(format!("{}\r\n", "界".repeat(100_000)));
        let c = extract(&d, Position::new(0, 100_000)).unwrap();
        assert_eq!(c.prefix.chars().count(), 2800);
        assert_eq!(c.suffix, "\r\n");
        assert!(!c.whole_prefix);
    }
    #[test]
    fn utf16_crlf_and_fim_mid_line() {
        let d = doc("😀x\r\n    )\r\n".into());
        assert!(extract(&d, Position::new(0, 1)).is_none());
        let c = extract(&d, Position::new(1, 4)).unwrap();
        assert_eq!(c.prefix, "😀x\r\n    ");
        assert_eq!(c.suffix, ")\r\n");
        let lead = extract(&doc("a + b".into()), Position::new(0, 0)).unwrap();
        assert_eq!(lead.prefix, "");
        assert_eq!(lead.suffix, "a + b");
        let fim = doc("def fib(a):\n    return fib(a-1) + fib(a-2)\n".into());
        let c = extract(&fim, Position::new(1, 0)).unwrap();
        assert_eq!(c.prefix, "def fib(a):\n");
        assert_eq!(c.suffix, "    return fib(a-1) + fib(a-2)\n");
    }
    #[test]
    fn intent_comment_keeps_nearby_def_style_drops_earlier_noise() {
        let text = concat!(
            "x = 1\n",
            "@router.get(path=\"/{user_id}\")\n",
            "async def get_user_by_id(user_id: int) -> Result:\n",
            "    return Result.success(data)\n",
            "\n",
            "# 冒泡排序\n",
        );
        let d = doc(text.into());
        let at = openidea_plugin::text::position(&d.text, d.text.len());
        let c = extract(&d, at).unwrap();
        assert!(c.prefix.contains("# 冒泡排序"));
        assert!(
            c.prefix.contains("async def get_user_by_id"),
            "{}",
            c.prefix
        );
        assert!(!c.prefix.contains("x = 1"));
        assert!(!c.whole_prefix);
        let service = concat!(
            "def create_user(dto: UserCreateDTO) -> dict:\n",
            "    return {\"username\": dto.username}\n",
            "\n",
            "# 删除用户\n",
            "\n",
        );
        let d = doc(service.into());
        let at = openidea_plugin::text::position(&d.text, d.text.len());
        let c = extract(&d, at).unwrap();
        assert!(c.prefix.contains("def create_user"));
        assert!(c.prefix.contains("# 删除用户"));
        let partial = concat!(
            "def create_user(dto: UserCreateDTO) -> dict:\n",
            "    return {\"username\": dto.username}\n",
            "\n",
            "# 修改用户\n",
            "def ",
        );
        let d = doc(partial.into());
        let at = openidea_plugin::text::position(&d.text, d.text.len());
        let c = extract(&d, at).unwrap();
        assert!(c.prefix.contains("def create_user"), "{}", c.prefix);
        assert!(c.prefix.contains("# 修改用户"));
        assert!(c.prefix.trim_end().ends_with("def"));
        let tooling = doc("x = 1\n# pyright: ignore\n".into());
        let at = openidea_plugin::text::position(&tooling.text, tooling.text.len());
        let c = extract(&tooling, at).unwrap();
        assert!(c.prefix.contains("x = 1"));
        assert!(c.prefix.contains("pyright"));
    }
    #[test]
    fn bounded_suffix() {
        let d = doc(format!("x{}", "\n".repeat(1000)));
        assert_eq!(
            extract(&d, Position::new(0, 1))
                .unwrap()
                .suffix
                .chars()
                .count(),
            480
        );
        assert!(extract(&doc(")".repeat(10000)), Position::new(0, 0)).is_none());
    }
}
