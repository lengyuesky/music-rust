//! 曲目与榜单标识只有这一处生成、解析。歌手与专辑直接使用协议引用，不发行宿主标识。

use lxsc_proto::{validate_platform_id, validate_track_key};

use super::{CatalogError, CatalogResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TrackId<'a> {
    pub(crate) platform: &'a str,
    pub(crate) key: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BoardId<'a> {
    pub(crate) platform: &'a str,
    pub(crate) key: &'a str,
}

pub(crate) fn track_id(platform: &str, key: &str) -> CatalogResult<String> {
    if !validate_platform_id(platform) || !validate_track_key(key) {
        return Err(CatalogError::bad_request("曲目平台或键格式无效"));
    }
    Ok(format!("tr-{platform}-{key}"))
}

pub(crate) fn parse_track_id(id: &str) -> CatalogResult<TrackId<'_>> {
    let (platform, key) = split_id(id, "tr")?;
    if !validate_track_key(key) {
        return Err(CatalogError::bad_request("曲目标识格式无效"));
    }
    Ok(TrackId { platform, key })
}

// 协议没有给非曲目的平台原始标识限定字符集；保留连字符及 Unicode，拒绝控制符和无界标识。
pub(crate) fn valid_remote_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 512
        && id.trim() == id
        && id != "0"
        && !id.chars().any(char::is_control)
}

pub(crate) fn board_id(platform: &str, key: &str) -> CatalogResult<String> {
    if !validate_platform_id(platform) || !valid_remote_id(key) {
        return Err(CatalogError::bad_request("榜单平台或原始标识无效"));
    }
    Ok(format!("lb-{platform}-{key}"))
}

pub(crate) fn parse_board_id(id: &str) -> CatalogResult<BoardId<'_>> {
    let (platform, key) = split_id(id, "lb")?;
    if !valid_remote_id(key) {
        return Err(CatalogError::bad_request("榜单标识格式无效"));
    }
    Ok(BoardId { platform, key })
}

fn split_id<'a>(id: &'a str, prefix: &str) -> CatalogResult<(&'a str, &'a str)> {
    let mut parts = id.splitn(3, '-');
    let (Some(kind), Some(platform), Some(key)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(CatalogError::bad_request("宿主标识格式无效"));
    };
    if kind != prefix || !validate_platform_id(platform) {
        return Err(CatalogError::bad_request("宿主标识种类或平台格式无效"));
    }
    Ok((platform, key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 曲目与榜单的原始连字符不会丢失() {
        let id = track_id("wy", "a-b_c-9").unwrap();
        assert_eq!(id, "tr-wy-a-b_c-9");
        assert_eq!(
            parse_track_id(&id).unwrap(),
            TrackId {
                platform: "wy",
                key: "a-b_c-9"
            }
        );
        let id = board_id("fa", "榜单-a-b").unwrap();
        assert_eq!(
            parse_board_id(&id).unwrap(),
            BoardId {
                platform: "fa",
                key: "榜单-a-b"
            }
        );
    }

    #[test]
    fn 标识集中拒绝错种类平台和危险键() {
        for id in [
            "tr-wy",
            "tr-WY-1",
            "tr-w-1",
            "tr-123-1",
            "lb-wy-1",
            "tr-wy-",
            "tr-wy-a/b",
            "tr-wy-a?b",
        ] {
            assert!(parse_track_id(id).is_err(), "{id}");
        }
        assert!(track_id("wy", &"a".repeat(129)).is_err());
        assert!(parse_track_id(&format!("tr-abcdefgh-{}", "a".repeat(128))).is_ok());
        for id in ["lb-wy-", "lb-wy-0", "lb-wy- a", "lb-wy-a\n", "tr-wy-1"] {
            assert!(parse_board_id(id).is_err(), "{id}");
        }
    }
}
