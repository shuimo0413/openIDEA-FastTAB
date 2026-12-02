//! 刻意做词法级本地补全，不做 AST。截断或歧义的字符串/注释状态
//! 绝不触发本地编辑。最多检查 2000 个字符。
use crate::context::Context;
use std::collections::BTreeSet;
fn ident(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}
fn start(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}
fn code_only(s: &str) -> bool {
    // 跨语言保守策略：窗口内出现引号/注释标记即视为词法状态不确定。
    !s.chars().any(|c| matches!(c, '\'' | '"' | '`' | '#' | '/'))
}
pub fn supported(language: &str) -> bool {
    // 未知语言注释/字符串分隔符可能不同，一律交给服务端。
    matches!(
        language,
        "rust"
            | "python"
            | "javascript"
            | "typescript"
            | "java"
            | "c"
            | "cpp"
            | "csharp"
            | "go"
            | "kotlin"
            | "swift"
    )
}
pub fn suggest(c: &Context) -> Option<String> {
    // Without the beginning of the document, a multiline string/comment may
    // have started before the window. Defer rather than guessing.
    if !c.whole_prefix || !code_only(&c.prefix) {
        return None;
    }
    let prefix = &c.prefix;
    if c.suffix.chars().next().is_some_and(ident) {
        return None;
    }
    let token_start = prefix
        .char_indices()
        .rev()
        .find(|(_, ch)| !ident(*ch))
        .map_or(0, |(i, ch)| i + ch.len_utf8());
    let fragment = &prefix[token_start..];
    if fragment.chars().count() >= 2 && fragment.chars().next().is_some_and(start) {
        let before = &prefix[..token_start];
        let mut candidates = BTreeSet::new();
        for word in before.split(|ch: char| !ident(ch)) {
            if word.starts_with(fragment)
                && word.len() > fragment.len()
                && word.chars().next().is_some_and(start)
            {
                candidates.insert(word);
            }
        }
        if candidates.len() == 1 {
            let word = candidates.first()?;
            let rest = &word[fragment.len()..];
            if !c.suffix.starts_with(rest) {
                return Some(rest.into());
            }
        }
    }
    let (open, close) = match prefix.chars().last()? {
        '(' => ('(', ')'),
        '[' => ('[', ']'),
        '{' => ('{', '}'),
        _ => return None,
    };
    if c.suffix.trim_start().starts_with(close) {
        return None;
    }
    // Reject crossing/mismatched delimiters instead of balancing just one kind.
    let mut stack = Vec::new();
    for ch in prefix.chars() {
        match ch {
            '(' | '[' | '{' => stack.push(ch),
            ')' | ']' | '}' => {
                let expected = match ch {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                if stack.pop() != Some(expected) {
                    return None;
                }
            }
            _ => {}
        }
    }
    (stack.last() == Some(&open)).then(|| close.to_string())
}
#[cfg(test)]
mod tests {
    use super::*;
    fn c(p: &str, s: &str) -> Context {
        Context {
            prefix: p.into(),
            suffix: s.into(),
            offset: p.len(),
            whole_prefix: true,
            whole_suffix: true,
        }
    }
    #[test]
    fn only_unique_local_identifier_expansion() {
        assert_eq!(
            suggest(&c("let customer = 1; cust", "")).as_deref(),
            Some("omer")
        );
        assert!(suggest(&c("customer custom cust", "")).is_none());
        assert!(suggest(&c("customer cust", "omer")).is_none());
        assert!(suggest(&c("customer cu", "st")).is_none());
        let mut truncated = c("customer cust", "");
        truncated.whole_prefix = false;
        assert!(suggest(&truncated).is_none());
    }
    #[test]
    fn unknown_languages_never_use_lexical_guesses() {
        for language in ["sql", "html", "lua", "shellscript", ""] {
            assert!(!supported(language));
        }
        assert!(supported("rust"));
    }
    #[test]
    fn safe_pairs_and_uncertain_lexical_state() {
        assert_eq!(suggest(&c("call(", "")).as_deref(), Some(")"));
        assert!(suggest(&c("([)(", "")).is_none());
        for (p, s) in [
            ("call(", ")"),
            ("call(", "  )"),
            ("// call(", ""),
            ("# call(", ""),
            ("/* call(", ""),
            ("'call(", ""),
        ] {
            assert!(suggest(&c(p, s)).is_none(), "{p} | {s}");
        }
    }
}
