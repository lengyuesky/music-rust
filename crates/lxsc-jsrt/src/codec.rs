use std::{
    io::{Read, Write},
    rc::Rc,
};

use aes::cipher::{
    AsyncStreamCipher, BlockDecryptMut, BlockEncryptMut, KeyInit, KeyIvInit, StreamCipher,
    block_padding::{NoPadding, Pkcs7},
};
use anyhow::{Result, anyhow, bail, ensure};
use encoding::Encoding as _;
use hmac::{Hmac, Mac};
use rand::{RngCore, rngs::OsRng};
use rquickjs::{
    ArrayBuffer, Coerced, Ctx, Exception, Function, Object, TypedArray, Value,
    function::{Opt, This},
};
use rsa::{
    BigUint, Oaep, Pkcs1v15Encrypt, RsaPublicKey, pkcs1::DecodeRsaPublicKey,
    pkcs8::DecodePublicKey, traits::PublicKeyParts,
};
use sha2::Digest;

use crate::worker::State;

/// 通过安全的属性接口复制视图，绝不借出 JS 内存，不需要 unsafe，也正确尊重视图偏移。
/// 大输入分段检查调用是否仍有效；不能让原生复制过程无限拖延取消。
pub(crate) fn bytes<'js>(
    ctx: &Ctx<'js>,
    input: Value<'js>,
    state: &State,
) -> rquickjs::Result<Vec<u8>> {
    let view = match TypedArray::<u8>::from_value(input.clone()) {
        Ok(view) => view,
        Err(_) => TypedArray::<u8>::from_arraybuffer(ArrayBuffer::from_value(input).ok_or_else(
            || Exception::throw_type(ctx, "expected Buffer/Uint8Array/ArrayBuffer"),
        )?)?,
    };
    if view.as_raw().is_none() {
        return Err(Exception::throw_type(ctx, "detached Buffer/Uint8Array"));
    }
    let length: usize = view.as_object().get("length")?;
    if length > state.options.max_body_bytes {
        return Err(Exception::throw_range(ctx, "输入超过大小限制"));
    }
    let mut output = Vec::with_capacity(length);
    for index in 0..length {
        if index.is_multiple_of(1024) {
            state.check(ctx)?;
        }
        output.push(view.as_object().get::<_, u8>(index as u32)?);
    }
    Ok(output)
}

pub(crate) fn buffer<'js>(ctx: &Ctx<'js>, data: Vec<u8>) -> rquickjs::Result<Value<'js>> {
    let view = TypedArray::<u8>::new(ctx.clone(), data)?;
    if let Some(constructor) = ctx.globals().get::<_, Option<Object>>("Buffer")? {
        let from: Function = constructor.get("from")?;
        from.call((This(constructor), view))
    } else {
        Ok(view.into_value())
    }
}

pub(crate) fn install<'js>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: Rc<State>,
) -> rquickjs::Result<()> {
    let shared = state.clone();
    host.set(
        "hash",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, alg: Coerced<String>, data: Value<'js>| {
                shared.check(&ctx)?;
                let data = bytes(&ctx, data, &shared)?;
                let result = hash(&alg.0, None, &data)
                    .map_err(|e| Exception::throw_type(&ctx, &e.to_string()))?;
                buffer(&ctx, result)
            },
        )?,
    )?;
    let shared = state.clone();
    host.set(
        "hmac",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, alg: Coerced<String>, key: Value<'js>, data: Value<'js>| {
                shared.check(&ctx)?;
                let key = bytes(&ctx, key, &shared)?;
                let data = bytes(&ctx, data, &shared)?;
                let result = hash(&alg.0, Some(&key), &data)
                    .map_err(|e| Exception::throw_type(&ctx, &e.to_string()))?;
                buffer(&ctx, result)
            },
        )?,
    )?;
    let shared = state.clone();
    host.set(
        "aes",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  op: Coerced<String>,
                  mode: Coerced<String>,
                  key: Value<'js>,
                  iv: Option<Value<'js>>,
                  data: Value<'js>,
                  auto_pad: Opt<Coerced<bool>>| {
                shared.check(&ctx)?;
                let key = bytes(&ctx, key, &shared)?;
                let iv = iv
                    .map(|v| bytes(&ctx, v, &shared))
                    .transpose()?
                    .unwrap_or_default();
                let data = bytes(&ctx, data, &shared)?;
                output(
                    &ctx,
                    aes(
                        &op.0,
                        &mode.0,
                        &key,
                        &iv,
                        data,
                        auto_pad.0.is_none_or(|v| v.0),
                    ),
                )
            },
        )?,
    )?;
    let shared = state.clone();
    host.set(
        "rsaPublicEncrypt",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, pem: Coerced<String>, data: Value<'js>, padding: Coerced<i32>| {
                shared.check(&ctx)?;
                let data = bytes(&ctx, data, &shared)?;
                output(&ctx, rsa(&pem.0, &data, padding.0))
            },
        )?,
    )?;
    let shared = state.clone();
    host.set(
        "randomBytes",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, n: Coerced<i64>| {
            shared.check(&ctx)?;
            if !(0..=1 << 20).contains(&n.0) {
                return Err(Exception::throw_type(&ctx, "invalid size"));
            }
            let mut data = vec![0; n.0 as usize];
            OsRng
                .try_fill_bytes(&mut data)
                .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))?;
            buffer(&ctx, data)
        })?,
    )?;
    let shared = state.clone();
    host.set(
        "zlib",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, op: Coerced<String>, data: Value<'js>| {
                shared.check(&ctx)?;
                let data = bytes(&ctx, data, &shared)?;
                output(&ctx, zlib(&op.0, &data, shared.options.max_body_bytes))
            },
        )?,
    )?;
    host.set(
        "iconv",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, op: Coerced<String>, enc: Coerced<String>, data: Value<'js>| {
                state.check(&ctx)?;
                let enc = Encoding::new(&enc.0);
                if op.0 == "decode" {
                    let data = bytes(&ctx, data, &state)?;
                    Ok(rquickjs::String::from_str(ctx, &enc.decode(&data))?.into_value())
                } else {
                    let text = data.get::<Coerced<String>>()?.0;
                    output(&ctx, enc.encode(&text))
                }
            },
        )?,
    )
}

fn output<'js>(ctx: &Ctx<'js>, result: Result<Vec<u8>>) -> rquickjs::Result<Value<'js>> {
    buffer(
        ctx,
        result.map_err(|e| Exception::throw_message(ctx, &e.to_string()))?,
    )
}

fn hash(alg: &str, key: Option<&[u8]>, data: &[u8]) -> Result<Vec<u8>> {
    macro_rules! digest {
        ($alg:ty) => {{
            match key {
                None => <$alg>::digest(data).to_vec(),
                Some(key) => {
                    let mut h = <Hmac<$alg> as Mac>::new_from_slice(key)
                        .map_err(|_| anyhow!("invalid HMAC key"))?;
                    h.update(data);
                    h.finalize().into_bytes().to_vec()
                }
            }
        }};
    }
    Ok(match alg.to_ascii_lowercase().replace('-', "").as_str() {
        "md5" => digest!(md5::Md5),
        "sha1" => digest!(sha1::Sha1),
        "sha256" => digest!(sha2::Sha256),
        "sha512" => digest!(sha2::Sha512),
        _ => bail!(
            "unsupported {}: {alg}",
            if key.is_some() { "hmac" } else { "hash" }
        ),
    })
}

fn aes(
    op: &str,
    algorithm: &str,
    key: &[u8],
    iv: &[u8],
    mut data: Vec<u8>,
    auto_pad: bool,
) -> Result<Vec<u8>> {
    let algorithm = algorithm.to_ascii_lowercase();
    let parts = algorithm.split('-').collect::<Vec<_>>();
    ensure!(
        parts.len() == 3 && parts[0] == "aes",
        "unsupported cipher: {algorithm}"
    );
    // Go 根据实际 key 长度选 AES，而不是检查模式名称中的位数。
    let decrypt = op == "decrypt";
    let bad_key = |_| anyhow!("wrong AES key/IV size");
    macro_rules! block {
        ($enc:expr, $dec:expr) => {{
            ensure!(
                data.len().is_multiple_of(16) || (!decrypt && auto_pad),
                "input not full blocks"
            );
            if decrypt {
                let cipher = $dec.map_err(bad_key)?;
                let mut result = cipher
                    .decrypt_padded_vec_mut::<NoPadding>(&data)
                    .map_err(|_| anyhow!("input not full blocks"))?;
                if auto_pad {
                    ensure!(!result.is_empty(), "bad padded data length");
                    let n = usize::from(*result.last().unwrap());
                    // 保留 Go 桥只检查末字节的解填充语义。
                    ensure!(n > 0 && n <= 16 && n <= result.len(), "bad padding");
                    result.truncate(result.len() - n);
                }
                result
            } else {
                let cipher = $enc.map_err(bad_key)?;
                if auto_pad {
                    cipher.encrypt_padded_vec_mut::<Pkcs7>(&data)
                } else {
                    cipher.encrypt_padded_vec_mut::<NoPadding>(&data)
                }
            }
        }};
    }
    macro_rules! crypt {
        ($aes:ty) => {{
            match parts[2] {
                "cbc" => block!(
                    cbc::Encryptor::<$aes>::new_from_slices(key, iv),
                    cbc::Decryptor::<$aes>::new_from_slices(key, iv)
                ),
                "ecb" => block!(
                    ecb::Encryptor::<$aes>::new_from_slice(key),
                    ecb::Decryptor::<$aes>::new_from_slice(key)
                ),
                "ctr" => {
                    ctr::Ctr128BE::<$aes>::new_from_slices(key, iv)
                        .map_err(bad_key)?
                        .apply_keystream(&mut data);
                    data
                }
                "cfb" => {
                    if decrypt {
                        cfb_mode::Decryptor::<$aes>::new_from_slices(key, iv)
                            .map_err(bad_key)?
                            .decrypt(&mut data);
                    } else {
                        cfb_mode::Encryptor::<$aes>::new_from_slices(key, iv)
                            .map_err(bad_key)?
                            .encrypt(&mut data);
                    }
                    data
                }
                "ofb" => {
                    ofb::Ofb::<$aes>::new_from_slices(key, iv)
                        .map_err(bad_key)?
                        .apply_keystream(&mut data);
                    data
                }
                _ => bail!("unsupported cipher mode: {algorithm}"),
            }
        }};
    }
    Ok(match key.len() {
        16 => crypt!(aes::Aes128),
        24 => crypt!(aes::Aes192),
        32 => crypt!(aes::Aes256),
        _ => bail!("invalid AES key length"),
    })
}

fn rsa(pem: &str, data: &[u8], padding: i32) -> Result<Vec<u8>> {
    let key =
        RsaPublicKey::from_public_key_pem(pem).or_else(|_| RsaPublicKey::from_pkcs1_pem(pem))?;
    match padding {
        3 => {
            ensure!(data.len() <= key.size(), "data too large for key");
            let encrypted = BigUint::from_bytes_be(data)
                .modpow(key.e(), key.n())
                .to_bytes_be();
            let mut result = vec![0; key.size()];
            result[key.size() - encrypted.len()..].copy_from_slice(&encrypted);
            Ok(result)
        }
        4 => Ok(key.encrypt(&mut OsRng, Oaep::new::<sha1::Sha1>(), data)?),
        _ => Ok(key.encrypt(&mut OsRng, Pkcs1v15Encrypt, data)?),
    }
}

pub(crate) fn zlib(op: &str, data: &[u8], limit: usize) -> Result<Vec<u8>> {
    use flate2::{Compression, bufread, write};
    fn read(r: impl Read, limit: usize) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let result = r.take(limit.saturating_add(1) as u64).read_to_end(&mut out);
        ensure!(out.len() <= limit, "解压结果超过大小限制");
        if let Err(e) = result
            && e.kind() != std::io::ErrorKind::UnexpectedEof
        {
            return Err(e.into());
        }
        Ok(out)
    }
    macro_rules! compress {
        ($encoder:ty) => {{
            let mut enc = <$encoder>::new(Vec::new(), Compression::default());
            enc.write_all(data)?;
            Ok(enc.finish()?)
        }};
    }
    match op {
        "inflate" => read(bufread::ZlibDecoder::new(data), limit),
        "inflateRaw" => read(bufread::DeflateDecoder::new(data), limit),
        "gunzip" => read(bufread::MultiGzDecoder::new(data), limit),
        "unzip" if data.starts_with(&[0x1f, 0x8b]) => {
            read(bufread::MultiGzDecoder::new(data), limit)
        }
        "unzip" => read(bufread::ZlibDecoder::new(data), limit),
        "deflate" => compress!(write::ZlibEncoder<_>),
        "deflateRaw" => compress!(write::DeflateEncoder<_>),
        "gzip" => compress!(write::GzEncoder<_>),
        _ => bail!("unsupported zlib op: {op}"),
    }
}

enum Encoding {
    Utf8,
    Latin1,
    Utf16(bool),
    Gb18030,
    Other(&'static encoding_rs::Encoding),
}

impl Encoding {
    fn new(name: &str) -> Self {
        match name.to_ascii_lowercase().replace('_', "-").as_str() {
            "gbk" | "gb2312" | "cp936" => Self::Other(encoding_rs::GBK),
            "gb18030" => Self::Gb18030,
            "big5" => Self::Other(encoding_rs::BIG5),
            "latin1" | "iso-8859-1" | "binary" => Self::Latin1,
            "utf16le" | "utf-16le" | "ucs2" | "ucs-2" => Self::Utf16(true),
            "utf16be" | "utf-16be" => Self::Utf16(false),
            _ => Self::Utf8,
        }
    }

    fn decode(&self, data: &[u8]) -> String {
        match self {
            Self::Utf8 => String::from_utf8_lossy(data).into_owned(),
            Self::Latin1 => data.iter().copied().map(char::from).collect(),
            Self::Utf16(little) => {
                let units = data.chunks(2).map(|v| {
                    if v.len() == 1 {
                        0xfffd
                    } else if *little {
                        u16::from_le_bytes([v[0], v[1]])
                    } else {
                        u16::from_be_bytes([v[0], v[1]])
                    }
                });
                char::decode_utf16(units)
                    .map(|v| v.unwrap_or(char::REPLACEMENT_CHARACTER))
                    .collect()
            }
            Self::Gb18030 => encoding_rs::GB18030
                .decode_without_bom_handling(data)
                .0
                .into_owned(),
            Self::Other(enc) => enc.decode_without_bom_handling(data).0.into_owned(),
        }
    }

    fn encode(&self, text: &str) -> Result<Vec<u8>> {
        match self {
            Self::Utf8 => Ok(text.as_bytes().to_vec()),
            Self::Latin1 => text
                .chars()
                .map(|c| u8::try_from(c as u32).map_err(|_| anyhow!("character outside Latin-1")))
                .collect(),
            Self::Utf16(little) => Ok(text
                .encode_utf16()
                .flat_map(|v| {
                    if *little {
                        v.to_le_bytes()
                    } else {
                        v.to_be_bytes()
                    }
                })
                .collect()),
            // encoding_rs 的编码器只输出 GBK；此处使用完整 GB18030 编码器以支持四字节字符。
            Self::Gb18030 => encoding::all::GB18030
                .encode(text, encoding::EncoderTrap::Strict)
                .map_err(|e| anyhow!("{e}")),
            Self::Other(enc) => {
                let (bytes, _, erroneous) = enc.encode(text);
                ensure!(!erroneous, "string cannot be represented in {enc:?}");
                Ok(bytes.into_owned())
            }
        }
    }
}
