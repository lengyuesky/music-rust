use super::*;
use lxsc_proto::{FieldSpec, Settings};
use serde_json::{Value, json};

fn fields() -> Vec<FieldSpec> {
    serde_json::from_value(json!([
        {"key": "apiKey", "label": "密钥", "type": "secret", "required": true, "default": null},
        {"key": "text", "label": "文本", "type": "string", "required": false, "default": "默认文本"},
        {"key": "number", "label": "数字", "type": "number", "required": false, "min": 1, "max": 10},
        {"key": "enabled", "label": "启用", "type": "boolean", "required": false},
        {"key": "choice", "label": "选项", "type": "select", "required": false, "options": [{"value": "a", "label": "甲"}]},
    ])).unwrap()
}

fn values(value: Value) -> Settings {
    value.as_object().unwrap().clone()
}

#[test]
fn secret字段随机加密落盘而下发恢复原_json类型() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let key = SecretBox::load(dir.path(), None)?;
    let plain = values(
        json!({"apiKey": "敏感 API 密钥", "text": "文字", "number": 5, "enabled": true, "choice": "a"}),
    );
    let first = encrypt_fields(&fields(), &plain, &key)?;
    let second = encrypt_fields(&fields(), &plain, &key)?;
    assert_ne!(first["apiKey"], second["apiKey"]);
    assert!(!serde_json::to_string(&first)?.contains("敏感 API 密钥"));
    assert_eq!(decrypt_fields(&fields(), &first, &key)?, plain);
    assert_eq!(first["number"], 5);
    assert_eq!(first["enabled"], true);
    Ok(())
}

#[test]
fn 网页脱敏只报告secret是否设置而不返回明文或密文() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let key = SecretBox::load(dir.path(), None)?;
    let stored = encrypt_fields(&fields(), &values(json!({"apiKey": "secret-text"})), &key)?;
    let redacted = redact_fields(&fields(), &stored)?;
    assert_eq!(
        redacted,
        values(json!({"apiKey": {"isSet": true}, "text": "默认文本"}))
    );
    let text = serde_json::to_string(&redacted)?;
    assert!(!text.contains("secret-text"));
    assert!(!text.contains("ciphertext"));
    assert_eq!(
        redact_fields(&fields(), &Settings::new())?["apiKey"],
        json!({"isSet": false})
    );
    let empty = encrypt_fields(&fields(), &values(json!({"apiKey": ""})), &key)?;
    assert_eq!(
        redact_fields(&fields(), &empty)?["apiKey"],
        json!({"isSet": false})
    );
    Ok(())
}

#[test]
fn secret默认值仅下发给插件而网页仍脱敏() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let key = SecretBox::load(dir.path(), None)?;
    let mut specs = fields();
    specs[0].default = json!("default-secret");
    assert_eq!(
        decrypt_fields(&specs, &Settings::new(), &key)?["apiKey"],
        "default-secret"
    );
    assert_eq!(
        redact_fields(&specs, &Settings::new())?["apiKey"],
        json!({"isSet": true})
    );
    assert!(
        !serde_json::to_string(&redact_fields(&specs, &Settings::new())?)?
            .contains("default-secret")
    );
    Ok(())
}

#[test]
fn secret解密拒绝错密钥篡改密文与旧明文存储() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let key = SecretBox::load(dir.path(), Some("first"))?;
    let wrong = SecretBox::load(dir.path(), Some("second"))?;
    let mut stored = encrypt_fields(&fields(), &values(json!({"apiKey": "secret-text"})), &key)?;
    assert!(decrypt_fields(&fields(), &stored, &wrong).is_err());
    stored.get_mut("apiKey").unwrap()["ciphertext"] = json!("broken");
    assert!(decrypt_fields(&fields(), &stored, &key).is_err());
    let plaintext = values(json!({"apiKey": "secret-text"}));
    assert!(decrypt_fields(&fields(), &plaintext, &key).is_err());
    assert!(redact_fields(&fields(), &plaintext).is_err());
    Ok(())
}

#[test]
fn 字段变换拒绝未声明提交及错误类型选项和数字范围() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let key = SecretBox::load(dir.path(), None)?;
    for value in [
        json!({"unknown": 1}),
        json!({"apiKey": {"isSet": true}}),
        json!({"number": 11}),
        json!({"number": "5"}),
        json!({"enabled": 1}),
        json!({"choice": "b"}),
    ] {
        assert!(encrypt_fields(&fields(), &values(value), &key).is_err());
    }
    let mut stored = encrypt_fields(&fields(), &values(json!({"apiKey": "secret-text"})), &key)?;
    stored.insert("removedField".into(), json!("不得泄露"));
    assert!(!decrypt_fields(&fields(), &stored, &key)?.contains_key("removedField"));
    assert!(!redact_fields(&fields(), &stored)?.contains_key("removedField"));
    Ok(())
}

#[test]
fn null移除覆盖值且没有非空默认的键不下发() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let key = SecretBox::load(dir.path(), None)?;
    let stored = encrypt_fields(
        &fields(),
        &values(json!({"apiKey": null, "number": null})),
        &key,
    )?;
    assert!(stored.is_empty());
    assert_eq!(
        decrypt_fields(&fields(), &stored, &key)?,
        values(json!({"text": "默认文本"}))
    );
    Ok(())
}
