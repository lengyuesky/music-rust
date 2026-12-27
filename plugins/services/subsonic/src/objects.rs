use std::collections::{HashMap, HashSet};

use chrono::{Datelike as _, SecondsFormat};
use lxsc_proto::{
    AlbumRef, ArtistRef, Quality, Track,
    host::{Board, Playlist, StarItem},
};
use serde_json::{Value, json};

use crate::{
    RequestContext,
    ids::{album_id, artist_id},
};

pub(crate) const GENERATED_TIME: &str = "2000-01-01T00:00:00Z";

pub(crate) fn timestamp(ms: i64) -> String {
    if ms <= 0 {
        return GENERATED_TIME.into();
    }
    chrono::DateTime::from_timestamp_millis(ms).map_or_else(
        || GENERATED_TIME.into(),
        |time| time.to_rfc3339_opts(SecondsFormat::Millis, true),
    )
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_millis().min(i64::MAX as u128) as i64)
}

pub(crate) fn platform_name(platform: &str) -> &str {
    match platform {
        "wy" => "网易云",
        "tx" => "QQ音乐",
        "kw" => "酷我",
        "kg" => "酷狗",
        "mg" => "咪咕",
        other => other,
    }
}

pub(crate) fn track_artists(track: &Track) -> Vec<ArtistRef> {
    let mut artists = track
        .artists
        .iter()
        .map(|artist| ArtistRef {
            platform: track.platform.clone(),
            id: artist.id.clone(),
            name: artist.name.clone(),
            avatar: None,
            album_count: None,
        })
        .collect::<Vec<_>>();
    if artists.is_empty() {
        artists.push(ArtistRef {
            platform: track.platform.clone(),
            id: None,
            name: "未知歌手".into(),
            avatar: None,
            album_count: None,
        });
    }
    artists
}

pub(crate) fn track_album(track: &Track) -> AlbumRef {
    let artist = track_artists(track).remove(0);
    AlbumRef {
        platform: track.platform.clone(),
        id: track.album.as_ref().and_then(|album| album.id.clone()),
        name: track
            .album
            .as_ref()
            .map_or_else(|| "未知专辑".into(), |album| album.name.clone()),
        artist: artist.name,
        artist_id: artist.id,
        cover: track.cover.clone(),
        publish_time: None,
        track_count: None,
    }
}

pub(crate) fn album_year(album: &AlbumRef) -> Option<i32> {
    album
        .publish_time
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|time| time.year())
}

pub(crate) fn album_artist(album: &AlbumRef) -> ArtistRef {
    ArtistRef {
        platform: album.platform.clone(),
        id: album.artist_id.clone(),
        name: album.artist.clone(),
        avatar: None,
        album_count: None,
    }
}

pub(crate) fn singer(track: &Track) -> String {
    track_artists(track)
        .iter()
        .map(|artist| artist.name.as_str())
        .collect::<Vec<_>>()
        .join("、")
}

pub(crate) fn quality_meta(quality: Quality) -> (u64, &'static str, &'static str) {
    match quality {
        Quality::K128 => (128, "mp3", "audio/mpeg"),
        Quality::K192 => (192, "mp3", "audio/mpeg"),
        Quality::K320 => (320, "mp3", "audio/mpeg"),
        Quality::Flac => (1000, "flac", "audio/flac"),
        _ => (2304, "flac", "audio/flac"),
    }
}

pub(crate) fn safe_path(text: &str) -> String {
    let text = text
        .replace('/', "／")
        .replace('\\', "＼")
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>();
    if text.is_empty() { "_".into() } else { text }
}

impl RequestContext {
    fn starred_at(&self, id: &str) -> Option<i64> {
        self.stars
            .as_deref()
            .unwrap_or_default()
            .iter()
            .find_map(|entry| {
                let item_id = match &entry.item {
                    StarItem::Track { track_id } => track_id.clone(),
                    StarItem::Artist { artist } => artist_id(artist),
                    StarItem::Album { album } => album_id(album),
                };
                (item_id == id).then_some(entry.created_at)
            })
    }

    pub fn song_object(&mut self, track: &Track, album_override: Option<&str>) -> Value {
        let id = track.id.clone().unwrap_or_else(|| track.host_id());
        let artists = track_artists(track);
        let artist_objects = artists
            .iter()
            .map(|artist| json!({"id": self.ids.artist(artist), "name": artist.name}))
            .collect::<Vec<_>>();
        let artist = &artists[0];
        let artist_id = artist_id(artist);
        let album = track_album(track);
        let album_id = album_override.map_or_else(|| self.ids.album(&album), str::to_owned);
        // 平台特殊档无法推断编码，列表和详情只按声明的最高标准档估算。
        let quality = track
            .qualities
            .iter()
            .filter(|quality| quality.rank() <= Quality::Flac24bit.rank())
            .max_by_key(|quality| quality.rank())
            .copied()
            .unwrap_or(Quality::K320);
        let (bit_rate, suffix, content_type) = quality_meta(quality);
        let duration = (track.duration_ms / 1_000).min(i32::MAX as u64);
        let mut object = json!({
            "id": id, "parent": album_id, "isDir": false, "title": track.name,
            "album": album.name, "artist": singer(track), "albumId": album_id, "artistId": artist_id,
            "coverArt": id, "duration": duration, "bitRate": bit_rate,
            "size": bit_rate.saturating_mul(125).saturating_mul(duration), "suffix": suffix,
            "contentType": content_type, "track": 1, "discNumber": 1, "isVideo": false,
            "type": "music", "mediaType": "song", "created": GENERATED_TIME, "genre": platform_name(&track.platform),
            "path": format!("{}/{}/{}/{}.{}", platform_name(&track.platform), safe_path(&artist.name), safe_path(&album.name), safe_path(&track.name), suffix),
            "musicBrainzId": "", "artists": artist_objects,
            "albumArtists": [{"id": artist_id, "name": artist.name}],
            "displayArtist": singer(track), "displayAlbumArtist": artist.name,
        });
        if let Some(rating) = self.ratings.get(&id) {
            object["userRating"] = json!(rating);
        }
        if let Some(time) = self.starred_at(&id) {
            object["starred"] = json!(timestamp(time));
        }
        object
    }

    pub fn songs(&mut self, tracks: &[Track], album_override: Option<&str>) -> Vec<Value> {
        tracks
            .iter()
            .map(|track| self.song_object(track, album_override))
            .collect()
    }

    pub fn artist_object(&mut self, artist: &ArtistRef) -> Value {
        let id = self.ids.artist(artist);
        let mut object = json!({"id": id, "name": artist.name, "title": artist.name, "isDir": true,
            "coverArt": id, "albumCount": artist.album_count.unwrap_or(0), "sortName": artist.name, "musicBrainzId": ""});
        if let Some(time) = self.starred_at(&id) {
            object["starred"] = json!(timestamp(time));
        }
        object
    }

    pub fn album_object(&mut self, album: &AlbumRef, tracks: Option<&[Track]>) -> Value {
        let id = self.ids.album(album);
        let artist = album_artist(album);
        let artist_id = self.ids.artist(&artist);
        let count = tracks.map_or(album.track_count.unwrap_or(0), |tracks| tracks.len() as u64);
        let duration = tracks.map_or(0, |tracks| {
            tracks.iter().fold(0u64, |duration, track| {
                duration.saturating_add(track.duration_ms)
            }) / 1_000
        });
        let mut object = json!({
            "id": id, "name": album.name, "title": album.name, "album": album.name,
            "artist": album.artist, "artistId": artist_id, "coverArt": id, "songCount": count,
            "duration": duration, "created": GENERATED_TIME, "isDir": true, "parent": artist_id,
            "genre": platform_name(&album.platform), "artists": [{"id": artist_id, "name": album.artist}],
            "displayArtist": album.artist, "isCompilation": false, "musicBrainzId": "",
        });
        if let Some(year) = album_year(album) {
            object["year"] = json!(year);
        }
        if let Some(time) = self.starred_at(&id) {
            object["starred"] = json!(timestamp(time));
        }
        object
    }
}

pub(crate) struct AlbumGroup {
    pub album: AlbumRef,
    pub tracks: Vec<Track>,
}

pub(crate) fn group_albums(tracks: &[Track]) -> Vec<AlbumGroup> {
    let mut groups: Vec<AlbumGroup> = Vec::new();
    let mut indexes = HashMap::new();
    for track in tracks {
        let album = track_album(track);
        let index = *indexes.entry(album_id(&album)).or_insert_with(|| {
            groups.push(AlbumGroup {
                album,
                tracks: Vec::new(),
            });
            groups.len() - 1
        });
        groups[index].tracks.push(track.clone());
    }
    for group in &mut groups {
        group.album.track_count = Some(group.tracks.len() as u64);
    }
    groups
}

pub(crate) fn group_artists(tracks: &[Track]) -> Vec<ArtistRef> {
    let mut groups: Vec<(ArtistRef, HashSet<String>)> = Vec::new();
    let mut indexes = HashMap::new();
    for track in tracks {
        for artist in track_artists(track) {
            let index = *indexes.entry(artist_id(&artist)).or_insert_with(|| {
                groups.push((artist, HashSet::new()));
                groups.len() - 1
            });
            groups[index].1.insert(album_id(&track_album(track)));
        }
    }
    groups
        .into_iter()
        .map(|(mut artist, albums)| {
            artist.album_count = Some(albums.len() as u64);
            artist
        })
        .collect()
}

pub(crate) fn playlist_object(playlist: &Playlist, tracks: Option<&[Track]>) -> Value {
    json!({
        "id": playlist.id, "name": playlist.name, "comment": playlist.comment.as_deref().unwrap_or(""),
        "owner": playlist.owner_name, "public": playlist.public,
        "songCount": tracks.map_or(playlist.track_count, |tracks| tracks.len() as u64),
        "duration": tracks.map_or(playlist.duration_ms / 1_000, |tracks| tracks.iter().fold(0u64, |duration, track| duration.saturating_add(track.duration_ms)) / 1_000),
        "created": timestamp(playlist.created_at), "changed": timestamp(playlist.updated_at), "coverArt": playlist.id,
    })
}

pub(crate) fn board_object(board: &Board, tracks: Option<&[Track]>) -> Value {
    json!({
        "id": board.id, "name": format!("{} · {}", platform_name(&board.platform), board.name),
        "comment": "在线榜单，只读", "owner": "榜单", "public": true,
        "songCount": tracks.map_or(board.track_count.max(1), |tracks| tracks.len() as u64),
        "duration": tracks.map_or(board.duration_ms / 1_000, |tracks| tracks.iter().fold(0u64, |duration, track| duration.saturating_add(track.duration_ms)) / 1_000),
        "created": GENERATED_TIME, "changed": timestamp(board.updated_at), "coverArt": board.id,
    })
}
