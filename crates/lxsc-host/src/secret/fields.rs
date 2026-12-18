//! 插件设置与音源实例 fields 共用的 secret 字段变换。
//!
//! 输入对象只允许字段描述中声明的键。`null` 表示移除保存的覆盖值，缺失键不落盘；
//! 下发和网页展示时应用清单的非空默认值。这里只校验已提供值的类型/选项/范围，
//! 是否必须填写 `required` 由对应的创建/启用入口决定，避免未配置插件无法保存草稿。
//! 密文用版本化 JSON 对象表示，不接受管理端提交密文对象，也不兼容旧明文落盘。

use anyhow::{Result, anyhow, ensure};
use lxsc_proto::{FieldSpec, FieldType, Settings};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::SecretBox;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EncryptedField {
    #[serde(rename = "$lxscSecret")]
    version: u8,
    ciphertext: String,
    #[serde(rename = "isSet")]
    is_set: bool,
}

/// 管理员提交明文后调用，将结果写入 plugins.settings 或 source_instances.fields。
/// 返回对象中的 secret 值为 SecretBox 密文，其他字段保留原 JSON 类型。
/// 本函数不合并旧配置；要保留未提交的 secret，应先加密本次 patch，再由更新入口
/// 合并已保存对象（并处理 null 的清除语义），不能把旧密文作为本函数的明文输入。
pub fn encrypt_fields(
    fields: &[FieldSpec],
    plaintext: &Settings,
    key: &SecretBox,
) -> Result<Settings> {
    for name in plaintext.keys() {
        ensure!(
            fields.iter().any(|field| &field.key == name),
            "字段未在清单声明：{name}"
        );
    }
    let mut result = Settings::new();
    for field in fields {
        let Some(value) = plaintext.get(&field.key).filter(|value| !value.is_null()) else {
            continue;
        };
        validate_value(field, value)?;
        let value = if field.field_type == FieldType::Secret {
            let plain = value.as_str().expect("已校验 secret 为字符串");
            serde_json::to_value(EncryptedField {
                version: 1,
                ciphertext: key.encrypt(plain)?,
                is_set: !plain.is_empty(),
            })?
        } else {
            value.clone()
        };
        result.insert(field.key.clone(), value);
    }
    Ok(result)
}

/// 从已保存对象恢复插件 configure / 实例装载的明文对象，只返回已声明字段。
/// 缺失项应用非空默认值；密文被篡改、密钥不匹配或仍是旧明文时失败，绝不原样下发。
pub fn decrypt_fields(
    fields: &[FieldSpec],
    stored: &Settings,
    key: &SecretBox,
) -> Result<Settings> {
    let mut result = Settings::new();
    for field in fields {
        let value = if let Some(value) = stored.get(&field.key).filter(|value| !value.is_null()) {
            if field.field_type == FieldType::Secret {
                let encrypted = read_encrypted(field, value)?;
                Value::String(key.decrypt(&encrypted.ciphertext)?)
            } else {
                value.clone()
            }
        } else if !field.default.is_null() {
            field.default.clone()
        } else {
            continue;
        };
        validate_value(field, &value)?;
        result.insert(field.key.clone(), value);
    }
    Ok(result)
}

/// Web 读取必须调用本函数：每个 secret 仅输出 {"isSet": true/false}，
/// 包括清单的 secret 默认值，永不回传默认明文、保存密文或其它未声明键。
/// 不需要解密密钥，适用于插件管理和音源实例管理的列表/详情响应。
pub fn redact_fields(fields: &[FieldSpec], stored: &Settings) -> Result<Settings> {
    let mut result = Settings::new();
    for field in fields {
        let saved = stored.get(&field.key).filter(|value| !value.is_null());
        if field.field_type == FieldType::Secret {
            let is_set = match saved {
                Some(value) => read_encrypted(field, value)?.is_set,
                None => field
                    .default
                    .as_str()
                    .is_some_and(|value| !value.is_empty()),
            };
            result.insert(field.key.clone(), json!({ "isSet": is_set }));
        } else if let Some(value) =
            saved.or_else(|| (!field.default.is_null()).then_some(&field.default))
        {
            validate_value(field, value)?;
            result.insert(field.key.clone(), value.clone());
        }
    }
    Ok(result)
}

fn read_encrypted(field: &FieldSpec, value: &Value) -> Result<EncryptedField> {
    let encrypted: EncryptedField = serde_json::from_value(value.clone())
        .map_err(|_| anyhow!("secret 字段 {} 的存储格式无效", field.key))?;
    ensure!(
        encrypted.version == 1,
        "secret 字段 {} 的加密版本不受支持",
        field.key
    );
    Ok(encrypted)
}

fn validate_value(field: &FieldSpec, value: &Value) -> Result<()> {
    let valid = match field.field_type {
        FieldType::String | FieldType::Secret => value.is_string(),
        FieldType::Boolean => value.is_boolean(),
        FieldType::Number => value.as_f64().is_some_and(|number| {
            field
                .min
                .as_ref()
                .and_then(|value| value.as_f64())
                .is_none_or(|minimum| number >= minimum)
                && field
                    .max
                    .as_ref()
                    .and_then(|value| value.as_f64())
                    .is_none_or(|maximum| number <= maximum)
        }),
        FieldType::Select => value.as_str().is_some_and(|value| {
            field
                .options
                .as_ref()
                .is_some_and(|options| options.iter().any(|option| option.value == value))
        }),
    };
    ensure!(valid, "字段 {} 的值不符合清单类型、选项或范围", field.key);
    Ok(())
}
