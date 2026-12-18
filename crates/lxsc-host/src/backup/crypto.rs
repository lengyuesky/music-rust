use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
};

use aead::{
    Payload,
    stream::{DecryptorBE32, EncryptorBE32},
};
use aes_gcm::Aes256Gcm;
use argon2::{Algorithm, Argon2, Params, Version};
use rand::{RngCore, rngs::OsRng};

use super::types::{BackupError, Result};

const MAGIC: &[u8; 8] = b"LXSCBAK\x01";
const CHUNK_BYTES: usize = 64 * 1024;
const TAG_BYTES: usize = 16;
const HEADER_BYTES: usize = 8 + 12 + 16 + 7;
const DEFAULT_KDF: [u32; 3] = [64 * 1024, 3, 1];
const MAX_KDF: [u32; 3] = [256 * 1024, 10, 4];

pub(crate) fn is_encrypted(path: &Path) -> Result<bool> {
    let mut input = File::open(path)?;
    let mut prefix = [0u8; 8];
    let len = read_chunk(&mut input, &mut prefix)?;
    if len >= 2 && prefix[..2] == [0x1f, 0x8b] {
        return Ok(false);
    }
    if len == MAGIC.len() && &prefix == MAGIC {
        return Ok(true);
    }
    Err(BackupError::Invalid("文件不是受支持的备份格式".into()))
}

/// 每个满块使用非末块认证，最后一个短块（可以为空）必须带 STREAM 结束标记。
pub(crate) fn encrypt(input: impl Read, output: impl Write, passphrase: &str) -> Result<()> {
    if !(8..=256).contains(&passphrase.chars().count()) {
        return Err(BackupError::BadRequest("下载口令须为 8–256 个字符".into()));
    }
    encrypt_with_params(input, output, passphrase, DEFAULT_KDF)
}

fn encrypt_with_params(
    mut input: impl Read,
    mut output: impl Write,
    passphrase: &str,
    parameters: [u32; 3],
) -> Result<()> {
    let mut header = [0u8; HEADER_BYTES];
    header[..8].copy_from_slice(MAGIC);
    for (index, value) in parameters.into_iter().enumerate() {
        header[8 + index * 4..12 + index * 4].copy_from_slice(&value.to_le_bytes());
    }
    OsRng
        .try_fill_bytes(&mut header[20..])
        .map_err(|error| BackupError::Internal(anyhow::anyhow!("生成备份随机数失败：{error}")))?;
    let key = derive_key(passphrase, &header)?;
    let nonce: [u8; 7] = header[36..].try_into().expect("固定长度的 nonce 前缀");
    let mut cipher = EncryptorBE32::<Aes256Gcm>::new((&key).into(), (&nonce).into());
    output.write_all(&header)?;
    let mut buffer = vec![0u8; CHUNK_BYTES];
    loop {
        let len = read_chunk(&mut input, &mut buffer)?;
        let payload = Payload {
            msg: &buffer[..len],
            aad: &header,
        };
        if len < CHUNK_BYTES {
            let ciphertext = cipher
                .encrypt_last(payload)
                .map_err(|_| BackupError::Internal(anyhow::anyhow!("备份末块加密失败")))?;
            output.write_all(&ciphertext)?;
            return Ok(());
        }
        let ciphertext = cipher
            .encrypt_next(payload)
            .map_err(|_| BackupError::Internal(anyhow::anyhow!("备份分块加密失败")))?;
        output.write_all(&ciphertext)?;
    }
}

/// 调用者只能在整个函数成功后发布输出；失败时输出可能含已认证的前缀。
pub(crate) fn decrypt(
    mut input: impl Read,
    mut output: impl Write,
    passphrase: &str,
) -> Result<()> {
    if passphrase.is_empty() || passphrase.chars().count() > 256 {
        return Err(BackupError::BadPassphrase);
    }
    let mut header = [0u8; HEADER_BYTES];
    input
        .read_exact(&mut header)
        .map_err(|_| BackupError::BadPassphrase)?;
    if &header[..8] != MAGIC {
        return Err(BackupError::BadPassphrase);
    }
    let key = derive_key(passphrase, &header)?;
    let nonce: [u8; 7] = header[36..].try_into().expect("固定长度的 nonce 前缀");
    let mut cipher = DecryptorBE32::<Aes256Gcm>::new((&key).into(), (&nonce).into());
    let mut buffer = vec![0u8; CHUNK_BYTES + TAG_BYTES];
    loop {
        let len = read_chunk(&mut input, &mut buffer).map_err(|_| BackupError::BadPassphrase)?;
        let payload = Payload {
            msg: &buffer[..len],
            aad: &header,
        };
        if len < buffer.len() {
            if len < TAG_BYTES {
                return Err(BackupError::BadPassphrase);
            }
            let plaintext = cipher
                .decrypt_last(payload)
                .map_err(|_| BackupError::BadPassphrase)?;
            output.write_all(&plaintext)?;
            return Ok(());
        }
        let plaintext = cipher
            .decrypt_next(payload)
            .map_err(|_| BackupError::BadPassphrase)?;
        output.write_all(&plaintext)?;
    }
}

fn derive_key(passphrase: &str, header: &[u8; HEADER_BYTES]) -> Result<[u8; 32]> {
    let parameters: [u32; 3] = std::array::from_fn(|index| {
        u32::from_le_bytes(
            header[8 + index * 4..12 + index * 4]
                .try_into()
                .expect("固定长度的参数"),
        )
    });
    if parameters
        .iter()
        .zip(MAX_KDF)
        .any(|(&value, maximum)| value == 0 || value > maximum)
    {
        return Err(BackupError::Invalid("备份密钥派生参数超出安全范围".into()));
    }
    let params = Params::new(parameters[0], parameters[1], parameters[2], Some(32))
        .map_err(|_| BackupError::Invalid("备份密钥派生参数无效".into()))?;
    let mut key = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), &header[20..36], &mut key)
        .map_err(|error| BackupError::Internal(anyhow::anyhow!("派生备份密钥失败：{error}")))?;
    Ok(key)
}

fn read_chunk(input: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match input.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(len) => filled += len,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWORD: &str = "测试专用备份口令";

    fn encrypted(input: &[u8]) -> Vec<u8> {
        let mut output = Vec::new();
        encrypt_with_params(input, &mut output, PASSWORD, [32, 1, 1]).unwrap();
        output
    }

    #[test]
    fn round_trip_including_empty_and_chunk_boundaries() {
        for size in [
            0,
            1,
            CHUNK_BYTES - 1,
            CHUNK_BYTES,
            CHUNK_BYTES + 1,
            CHUNK_BYTES * 3,
        ] {
            let input: Vec<u8> = (0..size).map(|index| (index % 251) as u8).collect();
            let ciphertext = encrypted(&input);
            let mut output = Vec::new();
            decrypt(ciphertext.as_slice(), &mut output, PASSWORD).unwrap();
            assert_eq!(output, input);
        }
    }

    #[test]
    fn default_parameters_and_randomized_encryption() {
        let mut ciphertext = Vec::new();
        encrypt("默认参数".as_bytes(), &mut ciphertext, PASSWORD).unwrap();
        assert_eq!(
            u32::from_le_bytes(ciphertext[8..12].try_into().unwrap()),
            DEFAULT_KDF[0]
        );
        let mut output = Vec::new();
        decrypt(ciphertext.as_slice(), &mut output, PASSWORD).unwrap();
        assert_eq!(output, "默认参数".as_bytes());
        assert_ne!(encrypted(b"same"), encrypted(b"same"));
    }

    #[test]
    fn missing_wrong_password_tampering_truncation_and_reordering_are_indistinguishable() {
        let ciphertext = encrypted(&vec![42; CHUNK_BYTES * 2 + 20]);
        for password in ["", "错误口令"] {
            assert!(matches!(
                decrypt(ciphertext.as_slice(), io::sink(), password),
                Err(BackupError::BadPassphrase)
            ));
        }
        for index in [20, 36, HEADER_BYTES, ciphertext.len() - 1] {
            let mut damaged = ciphertext.clone();
            damaged[index] ^= 1;
            assert!(matches!(
                decrypt(damaged.as_slice(), io::sink(), PASSWORD),
                Err(BackupError::BadPassphrase)
            ));
        }
        for end in [
            0,
            HEADER_BYTES - 1,
            HEADER_BYTES,
            HEADER_BYTES + CHUNK_BYTES + TAG_BYTES,
            ciphertext.len() - 1,
        ] {
            assert!(matches!(
                decrypt(&ciphertext[..end], io::sink(), PASSWORD),
                Err(BackupError::BadPassphrase)
            ));
        }
        let mut reordered = ciphertext.clone();
        let block = CHUNK_BYTES + TAG_BYTES;
        let (first, rest) = reordered[HEADER_BYTES..].split_at_mut(block);
        first.swap_with_slice(&mut rest[..block]);
        assert!(matches!(
            decrypt(reordered.as_slice(), io::sink(), PASSWORD),
            Err(BackupError::BadPassphrase)
        ));
        let mut extended = ciphertext;
        extended.push(0);
        assert!(matches!(
            decrypt(extended.as_slice(), io::sink(), PASSWORD),
            Err(BackupError::BadPassphrase)
        ));
    }

    #[test]
    fn kdf_limits_are_checked_before_allocating_memory() {
        let ciphertext = encrypted(b"payload");
        for (index, value) in [
            (0, MAX_KDF[0] + 1),
            (1, 11),
            (2, 5),
            (0, 0),
            (1, 0),
            (2, 0),
            (0, 1),
        ] {
            let mut damaged = ciphertext.clone();
            damaged[8 + index * 4..12 + index * 4].copy_from_slice(&value.to_le_bytes());
            assert!(matches!(
                decrypt(damaged.as_slice(), io::sink(), PASSWORD),
                Err(BackupError::Invalid(_))
            ));
        }
    }

    #[test]
    fn sniffing_accepts_only_supported_magic() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("upload");
        for (data, expected) in [(vec![0x1f, 0x8b], false), (encrypted(b"payload"), true)] {
            std::fs::write(&path, data).unwrap();
            assert_eq!(is_encrypted(&path).unwrap(), expected);
        }
        for data in [
            b"".as_slice(),
            b"LXSCBAK\x02".as_slice(),
            b"invalid".as_slice(),
        ] {
            std::fs::write(&path, data).unwrap();
            assert!(matches!(is_encrypted(&path), Err(BackupError::Invalid(_))));
        }
    }
}
