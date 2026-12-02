//! 仅内存 LRU：永不持久化代码。键包含完整有界上下文，以及
//! endpoint/model/language/path/mode 与光标偏移。
//! 续打复用：整窗精确续写，或有界窗口滑动续写（Copilot/NES 同类思路）。
//! 建议缓存暂关；模块保留供日后恢复。
#![allow(dead_code)]
use crate::{
    config::Config,
    context::{Context, Mode},
};
use std::collections::VecDeque;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    endpoint: String,
    model: String,
    language: String,
    path: String,
    mode: Mode,
    prefix: String,
    suffix: String,
    offset: usize,
    whole_prefix: bool,
    whole_suffix: bool,
}
impl Key {
    pub fn new(config: &Config, language: &str, path: &str, mode: Mode, c: &Context) -> Self {
        Self {
            endpoint: config.endpoint.canonical(),
            model: config.model.clone(),
            language: language.into(),
            path: path.into(),
            mode,
            prefix: c.prefix.clone(),
            suffix: c.suffix.clone(),
            offset: c.offset,
            whole_prefix: c.whole_prefix,
            whole_suffix: c.whole_suffix,
        }
    }
    fn same_document_config(&self, other: &Self) -> bool {
        self.endpoint == other.endpoint
            && self.model == other.model
            && self.language == other.language
            && self.path == other.path
            && self.mode == other.mode
    }
}
#[derive(Default)]
pub struct Cache {
    entries: VecDeque<(Key, String)>,
}
impl Cache {
    #[allow(dead_code)] // 建议缓存暂关；配置变更路径仍可能恢复调用。
    pub fn clear(&mut self) {
        self.entries.clear();
    }
    pub fn get(&mut self, key: &Key) -> Option<String> {
        let found = self.entries.iter().position(|(old, _)| old == key);
        if let Some(i) = found {
            let entry = self.entries.remove(i)?;
            let text = entry.1.clone();
            self.entries.push_back(entry);
            return Some(text);
        }
        let hit = self
            .entries
            .iter()
            .rev()
            .find_map(|(old, text)| reuse_remaining(old, key, text));
        if let Some(text) = &hit {
            self.insert(key.clone(), text.clone());
        }
        hit
    }
    pub fn insert(&mut self, key: Key, text: String) {
        if text.trim().is_empty() {
            return;
        }
        self.entries.retain(|(old, _)| old != &key);
        self.entries.push_back((key, text));
        while self.entries.len() > 32 {
            self.entries.pop_front();
        }
    }
}

/// 用户沿建议续打时复用剩余补全，避免重复打网。
fn reuse_remaining(old: &Key, key: &Key, text: &str) -> Option<String> {
    if !old.same_document_config(key) || old.suffix != key.suffix || key.offset <= old.offset {
        return None;
    }
    let typed_bytes = key.offset - old.offset;
    if typed_bytes == 0 || typed_bytes > key.prefix.len() {
        return None;
    }
    let cut = key.prefix.len() - typed_bytes;
    if !key.prefix.is_char_boundary(cut) {
        return None;
    }
    let typed = &key.prefix[cut..];
    if typed.is_empty() || typed.len() != typed_bytes {
        return None;
    }

    if old.whole_prefix && key.whole_prefix && old.whole_suffix && key.whole_suffix {
        // 完整文档窗：prefix 只能是旧 prefix 的精确延长。
        let Some(got) = key.prefix.strip_prefix(&old.prefix) else {
            return None;
        };
        if got != typed {
            return None;
        }
        return text
            .strip_prefix(typed)
            .filter(|rest| !rest.is_empty())
            .map(str::to_owned);
    }

    // 有界滑动窗：字符数不变时，丢掉窗首 typed，窗尾追加 typed。
    if old.prefix.chars().count() != key.prefix.chars().count() {
        return None;
    }
    if !old.prefix.is_char_boundary(typed.len()) {
        return None;
    }
    let old_rest = &old.prefix[typed.len()..];
    if key.prefix.len() != old_rest.len() + typed.len() {
        return None;
    }
    if !(key.prefix.starts_with(old_rest) && key.prefix.ends_with(typed)) {
        return None;
    }
    text.strip_prefix(typed)
        .filter(|rest| !rest.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Endpoint;
    fn key(prefix: &str, suffix: &str) -> Key {
        Key::new(
            &Config {
                endpoint: Endpoint::parse("http://localhost:11434").unwrap(),
                model: "m".into(),
                enabled: true,
                auto_timeout_ms: crate::config::AUTO_TIMEOUT_MS,
                manual_timeout_ms: crate::config::MANUAL_TIMEOUT_MS,
                debounce_ms: crate::config::DEBOUNCE_MS,
            },
            "rust",
            "a.rs",
            Mode::Auto,
            &Context {
                prefix: prefix.into(),
                suffix: suffix.into(),
                offset: prefix.len(),
                whole_prefix: true,
                whole_suffix: true,
            },
        )
    }
    fn bounded(prefix: &str, suffix: &str, offset: usize) -> Key {
        let mut k = key(prefix, suffix);
        k.offset = offset;
        k.whole_prefix = false;
        k.whole_suffix = false;
        k
    }
    #[test]
    fn older_prefix_and_suffix_text_never_collide() {
        let shared = "x".repeat(300);
        let prefix = format!("first{shared}");
        let suffix = format!("{}first", "y".repeat(100));
        let mut cache = Cache::default();
        cache.insert(key(&prefix, &suffix), "completion".into());
        assert!(
            cache
                .get(&key(&format!("other{shared}"), &suffix))
                .is_none()
        );
        assert!(
            cache
                .get(&key(&prefix, &format!("{}other", "y".repeat(100))))
                .is_none()
        );
    }
    #[test]
    fn typed_through_requires_exact_continuation_and_document() {
        let mut cache = Cache::default();
        cache.insert(key("let a = ", ";"), "value".into());
        assert_eq!(cache.get(&key("let a = va", ";")).as_deref(), Some("lue"));
        assert!(cache.get(&key("let a = xx", ";")).is_none());
        assert!(cache.get(&key("let a = val", ";changed")).is_none());
        let mut k = key("let a = val", ";");
        k.path = "b.rs".into();
        assert!(cache.get(&k).is_none());
    }
    #[test]
    fn sliding_window_reuses_when_prefix_budget_rolls() {
        let mut cache = Cache::default();
        // 同长窗：旧 "abcdefghi"，键入 x 后窗变为 "bcdefghix"
        cache.insert(bounded("abcdefghi", "\n", 100), "xyz".into());
        assert_eq!(
            cache.get(&bounded("bcdefghix", "\n", 101)).as_deref(),
            Some("yz")
        );
        assert!(cache.get(&bounded("bcdefghiy", "\n", 101)).is_none());
    }
    #[test]
    fn exact_keys_include_all_configuration_and_context() {
        let mut cache = Cache::default();
        let k = key("prefix", "suffix");
        cache.insert(k.clone(), "text".into());
        for field in 0..7 {
            let mut other = k.clone();
            match field {
                0 => other.endpoint = "https://other".into(),
                1 => other.model = "other".into(),
                2 => other.language = "python".into(),
                3 => other.path = "b".into(),
                4 => other.mode = Mode::Manual,
                5 => other.prefix.insert_str(0, "different"),
                _ => other.suffix.push('x'),
            }
            assert!(cache.get(&other).is_none(), "{field}");
        }
        assert_eq!(cache.get(&k).as_deref(), Some("text"));
    }
    #[test]
    fn lru_is_bounded_and_promotes_hits() {
        let mut cache = Cache::default();
        for i in 0..32 {
            cache.insert(key(&i.to_string(), ""), "x".into());
        }
        cache.get(&key("0", "")).unwrap();
        cache.insert(key("32", ""), "x".into());
        assert_eq!(cache.entries.len(), 32);
        assert!(cache.get(&key("1", "")).is_none());
        assert!(cache.get(&key("0", "")).is_some());
    }
}
