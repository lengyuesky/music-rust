use std::{
    fs,
    io::{ErrorKind, Read, Write},
    path::Path,
};

#[cfg(unix)]
use std::{
    fs::File,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
};

use aes_gcm::{Aes256Gcm, KeyInit, aead::Aead};
use anyhow::{Context, Result, anyhow, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rand::{RngCore, rngs::OsRng};
use sha2::{Digest, Sha256};

mod fields;
#[cfg(test)]
mod fields_tests;

pub use fields::{decrypt_fields, encrypt_fields, redact_fields};

const NONCE_BYTES: usize = 12;

#[derive(Clone)]
pub struct SecretBox(Aes256Gcm, String);

impl SecretBox {
    pub fn load(data_dir: &Path, configured_key: Option<&str>) -> Result<Self> {
        let from_disk;
        let key = if let Some(key) = configured_key.filter(|key| !key.is_empty()) {
            key
        } else {
            from_disk = load_or_create_key(data_dir)?;
            &from_disk
        };
        ensure!(!key.trim().is_empty(), "口令加密密钥不能为空白");
        let key = Sha256::digest(key.as_bytes());
        let cipher =
            Aes256Gcm::new_from_slice(&key).map_err(|_| anyhow!("初始化口令加密器失败"))?;
        let mut fingerprint = Sha256::new();
        fingerprint.update(b"lxsc-backup-key-v1");
        fingerprint.update(key);
        Ok(Self(
            cipher,
            hex::encode(fingerprint.finalize())[..32].to_owned(),
        ))
    }

    /// 对真实 AES 密钥进行域分离哈希，不直接暴露密钥文本的摘要。
    pub fn fingerprint(&self) -> String {
        self.1.clone()
    }

    pub fn encrypt(&self, plaintext: &str) -> Result<String> {
        let mut nonce = [0u8; NONCE_BYTES];
        OsRng
            .try_fill_bytes(&mut nonce)
            .context("无法生成口令加密随机数")?;
        let ciphertext = self
            .0
            .encrypt(&nonce.into(), plaintext.as_bytes())
            .map_err(|_| anyhow!("口令加密失败"))?;
        let mut encoded = Vec::with_capacity(nonce.len() + ciphertext.len());
        encoded.extend_from_slice(&nonce);
        encoded.extend_from_slice(&ciphertext);
        Ok(STANDARD.encode(encoded))
    }

    pub fn decrypt(&self, encoded: &str) -> Result<String> {
        let raw = STANDARD
            .decode(encoded)
            .map_err(|_| anyhow!("口令密文格式无效"))?;
        let nonce: [u8; NONCE_BYTES] = raw
            .get(..NONCE_BYTES)
            .and_then(|slice| slice.try_into().ok())
            .ok_or_else(|| anyhow!("口令密文太短"))?;
        let plain = self
            .0
            .decrypt(&nonce.into(), &raw[NONCE_BYTES..])
            .map_err(|_| anyhow!("口令密文认证失败"))?;
        String::from_utf8(plain).map_err(|_| anyhow!("解密的口令并非有效 UTF-8"))
    }
}

pub fn random_token(bytes: usize) -> String {
    let mut value = vec![0u8; bytes];
    // 无法从系统取得随机数时失败，不能退回可预测令牌。
    OsRng.fill_bytes(&mut value);
    hex::encode(value)
}

fn load_or_create_key(data_dir: &Path) -> Result<String> {
    let path = data_dir.join("secret.key");
    if let Some(key) = read_key(&path)? {
        return Ok(key);
    }
    fs::create_dir_all(data_dir).with_context(|| format!("创建数据目录 {}", data_dir.display()))?;
    let mut bytes = [0u8; 32];
    OsRng
        .try_fill_bytes(&mut bytes)
        .context("无法生成口令加密密钥")?;
    let key = STANDARD.encode(bytes);
    // 先完整写入私有暂存文件，再以不覆盖现有文件的方式发布；并发启动共用胜出的密钥。
    let mut temp = tempfile::NamedTempFile::new_in(data_dir).context("创建密钥暂存文件失败")?;
    #[cfg(unix)]
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    temp.write_all(key.as_bytes()).context("写入密钥失败")?;
    temp.as_file().sync_all().context("同步密钥失败")?;
    match temp.persist_noclobber(&path) {
        Ok(_) => {
            #[cfg(unix)]
            File::open(data_dir)?
                .sync_all()
                .context("同步密钥目录失败")?;
            Ok(key)
        }
        Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {
            read_key(&path)?.ok_or_else(|| anyhow!("密钥文件在初始化期间消失"))
        }
        Err(error) => Err(error.error).context("保存密钥文件失败"),
    }
}

fn read_key(path: &Path) -> Result<Option<String>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    // 不跟随符号链接；即使误放了 FIFO，也不能阻塞启动。
    #[cfg(unix)]
    options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("打开密钥文件失败"),
    };
    let metadata = file.metadata().context("检查密钥文件失败")?;
    ensure!(metadata.is_file(), "secret.key 必须是普通文件");
    #[cfg(unix)]
    ensure!(
        metadata.permissions().mode() & 0o077 == 0,
        "secret.key 权限过宽，应只允许所有者访问（0600）"
    );
    let mut key = String::new();
    file.read_to_string(&mut key).context("读取密钥文件失败")?;
    ensure!(
        !key.trim().is_empty(),
        "secret.key 为空；不会覆盖现有密钥文件"
    );
    Ok(Some(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_round_trip_and_integrity() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let key = SecretBox::load(dir.path(), Some("external key"))?;
        let first = key.encrypt("测试口令")?;
        let second = key.encrypt("测试口令")?;
        assert_ne!(first, second);
        assert_eq!(key.decrypt(&first)?, "测试口令");
        assert_eq!(key.decrypt(&second)?, "测试口令");
        assert!(!dir.path().join("secret.key").exists());
        let wrong_key = SecretBox::load(dir.path(), Some("different external key"))?;
        assert!(wrong_key.decrypt(&first).is_err());
        let mut bytes = STANDARD.decode(first)?;
        bytes[NONCE_BYTES] ^= 0x01;
        assert!(key.decrypt(&STANDARD.encode(bytes)).is_err());
        assert!(key.decrypt("a").is_err());
        Ok(())
    }

    #[test]
    fn generated_key_persists_and_bad_file_is_not_replaced() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let key = SecretBox::load(dir.path(), None)?;
        let path = dir.path().join("secret.key");
        #[cfg(unix)]
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        let encoded = key.encrypt("cross restart")?;
        assert_eq!(
            SecretBox::load(dir.path(), None)?.decrypt(&encoded)?,
            "cross restart"
        );
        fs::write(&path, "")?;
        assert!(SecretBox::load(dir.path(), None).is_err());
        assert!(fs::read(&path)?.is_empty());
        Ok(())
    }

    #[test]
    fn concurrent_initializers_share_one_key() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (a, b) = std::thread::scope(|scope| {
            let a = scope.spawn(|| SecretBox::load(dir.path(), None));
            let b = scope.spawn(|| SecretBox::load(dir.path(), None));
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_eq!(b?.decrypt(&a?.encrypt("共享密钥")?)?, "共享密钥");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks_and_overly_broad_permissions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("other.key");
        fs::write(&target, "not the expected key")?;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
        let path = dir.path().join("secret.key");
        std::os::unix::fs::symlink(&target, &path)?;
        assert!(SecretBox::load(dir.path(), None).is_err());
        assert_eq!(fs::read_to_string(&target)?, "not the expected key");
        fs::remove_file(&path)?;
        fs::write(&path, "not private")?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640))?;
        assert!(SecretBox::load(dir.path(), None).is_err());
        // 显式密钥覆盖旧文件，不开启也不修改该文件。
        assert!(SecretBox::load(dir.path(), Some("explicit key")).is_ok());
        assert_eq!(fs::read_to_string(&path)?, "not private");
        Ok(())
    }

    #[test]
    fn backup_fingerprint_uses_the_actual_aes_key_and_is_stable() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let text = "用于指纹测试的密钥文本";
        let secret = SecretBox::load(dir.path(), Some(text))?;
        let aes_key = Sha256::digest(text.as_bytes());
        let mut expected = Sha256::new();
        expected.update(b"lxsc-backup-key-v1");
        expected.update(aes_key);
        assert_eq!(secret.fingerprint(), hex::encode(expected.finalize())[..32]);
        let mut raw_text_hash = Sha256::new();
        raw_text_hash.update(b"lxsc-backup-key-v1");
        raw_text_hash.update(text.as_bytes());
        assert_ne!(
            secret.fingerprint(),
            hex::encode(raw_text_hash.finalize())[..32]
        );
        assert_eq!(
            secret.fingerprint(),
            SecretBox::load(dir.path(), Some(text))?.fingerprint()
        );
        let generated = SecretBox::load(dir.path(), None)?;
        assert_eq!(
            generated.fingerprint(),
            SecretBox::load(dir.path(), None)?.fingerprint()
        );
        assert_eq!(generated.fingerprint().len(), 32);
        Ok(())
    }

    #[test]
    fn tokens_are_hex_encoded() {
        let token = random_token(16);
        assert_eq!(token.len(), 32);
        assert_eq!(hex::decode(&token).unwrap().len(), 16);
        assert_ne!(token, random_token(16));
    }
}
