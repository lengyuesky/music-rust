use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Settings, ValidationError};

pub const STORAGE_KEY_MAX_BYTES: usize = 256;
pub const STORAGE_VALUE_MAX_BYTES: usize = 64 * 1024;

pub fn validate_storage_key(key: &str) -> bool {
    (1..=STORAGE_KEY_MAX_BYTES).contains(&key.len())
}

fn validate_keys(keys: &[String]) -> Result<(), ValidationError> {
    for (index, key) in keys.iter().enumerate() {
        if !validate_storage_key(key) {
            return Err(ValidationError::new(
                format!("keys[{index}]"),
                "键长须为 1–256 字节",
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageGetRequest {
    pub keys: Vec<String>,
}

impl StorageGetRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_keys(&self.keys)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageGetResponse {
    pub items: Settings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoragePutItem {
    pub key: String,
    pub value: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<u64>,
}

impl StoragePutItem {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if !validate_storage_key(&self.key) {
            return Err(ValidationError::new("key", "键长须为 1–256 字节"));
        }
        let encoded = serde_json::to_vec(&self.value)
            .map_err(|_| ValidationError::new("value", "值不能编码为 JSON"))?;
        if encoded.len() > STORAGE_VALUE_MAX_BYTES {
            return Err(ValidationError::new("value", "单个 JSON 值不得超过 64 KiB"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoragePutRequest {
    pub items: Vec<StoragePutItem>,
}

impl StoragePutRequest {
    /// 一次写入的校验应在宿主开启存储事务前全部完成。
    pub fn validate(&self) -> Result<(), ValidationError> {
        for (index, item) in self.items.iter().enumerate() {
            item.validate()
                .map_err(|e| e.at(format_args!("items[{index}]")))?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageDeleteRequest {
    pub keys: Vec<String>,
}

impl StorageDeleteRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_keys(&self.keys)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageListRequest {
    pub prefix: String,
    pub limit: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageItem {
    pub key: String,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageListResponse {
    pub items: Vec<StorageItem>,
    pub next_cursor: Option<String>,
}
