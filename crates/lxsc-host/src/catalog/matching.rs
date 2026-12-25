//! 换平台只做严格元数据等价匹配，不选源、不取链、不判定可播放性。

use std::collections::HashSet;

use lxsc_proto::{Track, host::CatalogSearchRequest};

use super::{
    Catalog, CatalogResult,
    settings::{DEFAULT_PLATFORMS, selected_platforms},
};

const VERSION_MARKERS: [&str; 10] = [
    "live",
    "版",
    "remaster",
    "伴奏",
    "demo",
    "cover",
    "翻唱",
    "instrumental",
    "acoustic",
    "mix",
];

fn title_with_version(title: &str) -> String {
    title
        .trim()
        .to_lowercase()
        .chars()
        .map(|character| match character {
            '（' => '(',
            '）' => ')',
            '【' => '[',
            '】' => ']',
            character if character.is_whitespace() => ' ',
            character => character,
        })
        .collect()
}

pub(super) fn normalize_title(title: &str) -> String {
    let title = title_with_version(title);
    let mut out = String::new();
    let mut tail = title.as_str();
    while let Some(index) = tail.find(['(', '[']) {
        out.push_str(&tail[..index]);
        tail = &tail[index..];
        let closing = if tail.starts_with('(') { ')' } else { ']' };
        let Some(end) = tail.find(closing) else {
            break;
        };
        let inner = &tail[1..end];
        if !VERSION_MARKERS.iter().any(|marker| inner.contains(marker)) {
            out.push_str(&tail[..=end]);
        }
        tail = &tail[end + 1..];
    }
    out.push_str(tail);
    for decoration in ["(explicit)", "(clean)", "(remaster)", "(remastered)"] {
        out = out.replace(decoration, "");
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn singer_names(track: &Track) -> HashSet<String> {
    let mut names = HashSet::new();
    for artist in &track.artists {
        let mut name = artist.name.to_lowercase();
        for separator in ["、", "/", "&", ",", "，", " feat. ", " feat ", " ft. "] {
            name = name.replace(separator, "\0");
        }
        for part in name
            .split('\0')
            .map(str::trim)
            .filter(|part| !part.is_empty())
        {
            names.insert(part.to_owned());
        }
    }
    names
}

pub(super) fn cross_matches(input: &Track, candidate: &Track) -> bool {
    if input.platform == candidate.platform {
        return false;
    }
    let title = normalize_title(&input.name);
    if title.is_empty() || title != normalize_title(&candidate.name) {
        return false;
    }
    let singers = singer_names(input);
    if !singers.is_empty() && singers.is_disjoint(&singer_names(candidate)) {
        return false;
    }
    input.duration_ms == 0
        || candidate.duration_ms == 0
        || input.duration_ms.abs_diff(candidate.duration_ms) <= 3000
}

pub(super) fn rank_candidates(input: &Track, candidates: Vec<Track>) -> Vec<Track> {
    let mut matches = candidates
        .into_iter()
        .enumerate()
        .filter(|(_, candidate)| cross_matches(input, candidate))
        .collect::<Vec<_>>();
    matches.sort_by_key(|(index, candidate)| {
        (
            if input.duration_ms > 0 && candidate.duration_ms > 0 {
                input.duration_ms.abs_diff(candidate.duration_ms)
            } else {
                0
            },
            *index,
        )
    });
    let mut seen = HashSet::new();
    matches
        .into_iter()
        .map(|(_, track)| track)
        .filter(|track| seen.insert(track.platform.clone()))
        .collect()
}

impl Catalog {
    /// 只从已通过 cross_matches 的候选中提前取链。原平台仍有机会成功时，
    /// 要求有歌手、时长依据，并保留现场版、伴奏等版本信息。
    pub(crate) fn same_version(input: &Track, candidate: &Track) -> bool {
        input.duration_ms != 0
            && candidate.duration_ms != 0
            && !singer_names(input).is_disjoint(&singer_names(candidate))
            && title_with_version(&input.name)
                .chars()
                .filter(|c| !c.is_whitespace())
                .eq(title_with_version(&candidate.name)
                    .chars()
                    .filter(|c| !c.is_whitespace()))
    }

    /// 所有就绪的其它平台都参与（不受管理员搜索子集限制）。
    /// 每个平台最多一首，按时长差、搜索排名排序，仍带完整 extra，完全不请求音频。
    pub(crate) async fn cross_candidates(&self, input: &Track) -> CatalogResult<Vec<Track>> {
        if input.name.trim().is_empty() {
            return Ok(Vec::new());
        }
        let ready = self.0.platforms.ready();
        let defaults = DEFAULT_PLATFORMS.map(str::to_owned);
        let platforms = selected_platforms(&defaults, false, &ready)
            .into_iter()
            .filter(|platform| platform != &input.platform)
            .collect::<Vec<_>>();
        if platforms.is_empty() {
            return Ok(Vec::new());
        }
        let singer = input
            .artists
            .first()
            .map_or("", |artist| artist.name.as_str());
        let result = self
            .search_tracks(CatalogSearchRequest {
                query: format!("{} {}", input.name.trim(), singer.trim())
                    .trim()
                    .to_owned(),
                platforms: Some(platforms),
                page: 1,
                limit: 20,
            })
            .await?;
        Ok(rank_candidates(input, result.items))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lxsc_proto::TrackArtist;

    fn info(platform: &str, title: &str, singer: &str, duration_ms: u64) -> Track {
        Track {
            id: None,
            platform: platform.into(),
            key: format!("{platform}-1"),
            name: title.into(),
            artists: vec![TrackArtist {
                name: singer.into(),
                id: None,
            }],
            album: None,
            duration_ms,
            cover: None,
            qualities: Vec::new(),
            extra: Some(serde_json::json!({})),
        }
    }

    #[test]
    fn 提前换源保留版本且要求歌手和时长已知() {
        let original = info("wy", "歌曲 (Live)", "甲", 100_000);
        let same = info("tx", "歌曲（live）", "甲/乙", 101_000);
        assert!(Catalog::same_version(&original, &same));
        for candidate in [
            info("tx", "歌曲", "甲", 100_000),
            info("tx", "歌曲 (伴奏)", "甲", 100_000),
            info("tx", "歌曲 (Live)", "甲", 0),
        ] {
            assert!(cross_matches(&original, &candidate));
            assert!(!Catalog::same_version(&original, &candidate));
        }
        assert!(!Catalog::same_version(
            &info("wy", "歌曲 (Live)", "", 100_000),
            &same
        ));
    }

    #[test]
    fn 搬运旧版换平台必须同一首歌用例() {
        let base = info("tx", "曾经是情侣 (Live)", "梁博", 270_000);
        for (name, candidate, expected) in [
            (
                "同名同歌手跨平台",
                info("wy", "曾经是情侣 (Live)", "梁博", 271_000),
                true,
            ),
            (
                "全角与修饰词归一化",
                info("kw", "曾经是情侣（live）", "梁博", 0),
                true,
            ),
            (
                "多歌手写法差异",
                info("kg", "曾经是情侣 (Live)", "梁博/某某", 270_000),
                true,
            ),
            ("不同歌名", info("wy", "日落大道", "梁博", 270_000), false),
            (
                "不同歌手",
                info("wy", "曾经是情侣 (Live)", "张三", 270_000),
                false,
            ),
            (
                "时长差距过大",
                info("wy", "曾经是情侣 (Live)", "梁博", 300_000),
                false,
            ),
            (
                "同平台不算兜底",
                info("tx", "曾经是情侣 (Live)", "梁博", 270_000),
                false,
            ),
        ] {
            assert_eq!(cross_matches(&base, &candidate), expected, "{name}");
        }
    }

    #[test]
    fn 搬运旧版歌名归一化并保留非版本括号() {
        for (input, expected) in [
            ("曾经是情侣 (Live)", "曾经是情侣"),
            ("曾经是情侣（LIVE）", "曾经是情侣"),
            ("Song　Name  (Remastered)", "song name"),
            ("冻结 (DJ 阿若版)", "冻结"),
            ("Song (feat. A)", "song (feat. a)"),
            ("Song (broken", "song (broken"),
        ] {
            assert_eq!(normalize_title(input), expected);
        }
    }

    #[test]
    fn 每个平台保留时长最近且排名靠前的候选() {
        let input = info("tx", "歌曲", "张三、李四", 100_000);
        let mut closer = info("wy", "歌曲", "李四", 100_500);
        closer.key = "closer".into();
        let items = rank_candidates(
            &input,
            vec![
                info("wy", "歌曲", "张三", 102_000),
                info("kw", "歌曲", "张三", 101_000),
                closer,
            ],
        );
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].key, "closer");
        assert_eq!(items[1].platform, "kw");
        assert!(cross_matches(&input, &info("mg", "歌曲", "李四", 103_000)));
        assert!(!cross_matches(&input, &info("mg", "歌曲", "李四", 103_001)));
    }
}
