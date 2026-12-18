use std::collections::BTreeMap;

use crate::response::{ApiError, ApiResult};

/// 凭据只随本次请求存活；不实现 Debug，避免意外写入日志。
#[derive(Default)]
pub(crate) struct Params {
    query: BTreeMap<String, Vec<String>>,
    form: BTreeMap<String, Vec<String>>,
}

impl Params {
    pub fn new(query: &str) -> Self {
        Self {
            query: parse(query),
            form: BTreeMap::new(),
        }
    }

    pub fn with_form(&mut self, form: &str) {
        self.form = parse(form);
    }

    /// 与 Go 版一致：非空查询值优先，空查询值回落表单首值。
    pub fn get(&self, key: &str) -> &str {
        self.query
            .get(key)
            .and_then(|items| items.first())
            .filter(|value| !value.is_empty())
            .or_else(|| self.form.get(key).and_then(|items| items.first()))
            .map_or("", String::as_str)
    }

    pub fn optional(&self, key: &str) -> Option<String> {
        self.has(key).then(|| self.get(key).to_owned())
    }

    pub fn has(&self, key: &str) -> bool {
        self.query.contains_key(key) || self.form.contains_key(key)
    }

    /// 数组先查询后表单，不丢失重复曲目或与曲目对应的时间戳。
    pub fn all(&self, key: &str) -> Vec<String> {
        self.query
            .get(key)
            .into_iter()
            .flatten()
            .chain(self.form.get(key).into_iter().flatten())
            .cloned()
            .collect()
    }

    pub fn require(&self, key: &str) -> ApiResult<String> {
        let value = self.get(key);
        if value.is_empty() {
            Err(ApiError::missing(key))
        } else {
            Ok(value.to_owned())
        }
    }

    pub fn count(&self, key: &str, default: usize) -> usize {
        self.get(key)
            .parse::<i64>()
            .map_or(default.min(500), |n| n.clamp(0, 500) as usize)
    }

    pub fn offset(&self, key: &str) -> usize {
        self.get(key)
            .parse::<u64>()
            .unwrap_or(0)
            .min((usize::MAX - 500) as u64) as usize
    }

    pub fn positive(&self, key: &str, default: u32) -> ApiResult<u32> {
        if !self.has(key) || self.get(key).is_empty() {
            return Ok(default);
        }
        self.get(key)
            .parse::<u32>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| ApiError::invalid(format!("参数 {key} 必须是正整数")))
    }

    pub fn boolean(&self, key: &str) -> ApiResult<Option<bool>> {
        match self.optional(key).as_deref() {
            None => Ok(None),
            Some("true" | "1") => Ok(Some(true)),
            Some("false" | "0") => Ok(Some(false)),
            Some(_) => Err(ApiError::invalid(format!("参数 {key} 必须是布尔值"))),
        }
    }
}

fn parse(encoded: &str) -> BTreeMap<String, Vec<String>> {
    let mut output: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (key, value) in url::form_urlencoded::parse(encoded.as_bytes()) {
        output
            .entry(key.into_owned())
            .or_default()
            .push(value.into_owned());
    }
    output
}

pub(crate) fn page<T>(items: &[T], offset: usize, count: usize) -> &[T] {
    let start = offset.min(items.len());
    &items[start..start.saturating_add(count).min(items.len())]
}
