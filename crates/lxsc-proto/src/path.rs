//! 含 axum 参数的绝对路径模板；调用方发送请求前须替换路径参数。

pub const HANDSHAKE: &str = "/v1/handshake";
pub const CONFIGURE: &str = "/v1/configure";
pub const HEALTH: &str = "/v1/health";
pub const SHUTDOWN: &str = "/v1/shutdown";
pub const PLUGIN_CONTROL_PREFIX: &str = "/v1/";
pub const SERVICE_CLIENT_ESCAPE_PREFIX: &str = "/_c";
pub const RESERVED_PUBLIC_MOUNTS: &[&str] = &["/web", "/healthz"];

pub mod source {
    pub const INSTANCE: &str = "/v1/source/instances/{handle}";
    pub const MUSIC_URL: &str = "/v1/source/instances/{handle}/music-url";
    pub const LYRIC: &str = "/v1/source/instances/{handle}/lyric";
    pub const PIC: &str = "/v1/source/instances/{handle}/pic";
}

pub mod platform {
    pub const SEARCH_TRACKS: &str = "/v1/platform/{platform}/search/tracks";
    pub const SEARCH_ARTISTS: &str = "/v1/platform/{platform}/search/artists";
    pub const SEARCH_ALBUMS: &str = "/v1/platform/{platform}/search/albums";
    pub const TRACK: &str = "/v1/platform/{platform}/track";
    pub const BOARDS: &str = "/v1/platform/{platform}/boards";
    pub const BOARD_TRACKS: &str = "/v1/platform/{platform}/board/tracks";
    pub const SONGLISTS: &str = "/v1/platform/{platform}/songlists";
    pub const SONGLIST_TAGS: &str = "/v1/platform/{platform}/songlist-tags";
    pub const SONGLIST: &str = "/v1/platform/{platform}/songlist";
    pub const ARTIST: &str = "/v1/platform/{platform}/artist";
    pub const ARTIST_ALBUMS: &str = "/v1/platform/{platform}/artist/albums";
    pub const ALBUM: &str = "/v1/platform/{platform}/album";
    pub const LYRIC: &str = "/v1/platform/{platform}/lyric";
    pub const PIC: &str = "/v1/platform/{platform}/pic";
}

pub mod host {
    pub const INFO: &str = "/v1/host/info";
    pub const SETTINGS: &str = "/v1/host/settings";
    pub const AUTH_VERIFY: &str = "/v1/host/auth/verify";
    pub const USERS_GET: &str = "/v1/host/users/get";
    pub const USERS_LIST: &str = "/v1/host/users/list";
    pub const CATALOG_TRACK: &str = "/v1/host/catalog/track";
    pub const CATALOG_TRACKS: &str = "/v1/host/catalog/tracks";
    pub const CATALOG_SEARCH_TRACKS: &str = "/v1/host/catalog/search/tracks";
    pub const CATALOG_SEARCH_ARTISTS: &str = "/v1/host/catalog/search/artists";
    pub const CATALOG_SEARCH_ALBUMS: &str = "/v1/host/catalog/search/albums";
    pub const CATALOG_ARTIST: &str = "/v1/host/catalog/artist";
    pub const CATALOG_ARTIST_ALBUMS: &str = "/v1/host/catalog/artist/albums";
    pub const CATALOG_ARTIST_TRACKS: &str = "/v1/host/catalog/artist/tracks";
    pub const CATALOG_ALBUM: &str = "/v1/host/catalog/album";
    pub const CATALOG_BOARDS: &str = "/v1/host/catalog/boards";
    pub const CATALOG_BOARD: &str = "/v1/host/catalog/board";
    pub const CATALOG_SONGLISTS: &str = "/v1/host/catalog/songlists";
    pub const CATALOG_SONGLIST_TAGS: &str = "/v1/host/catalog/songlist-tags";
    pub const CATALOG_SONGLIST: &str = "/v1/host/catalog/songlist";
    pub const CATALOG_LYRIC: &str = "/v1/host/catalog/lyric";
    pub const CATALOG_LYRIC_FIND: &str = "/v1/host/catalog/lyric/find";
    pub const LIBRARY_TRACKS: &str = "/v1/host/library/tracks";
    pub const LIBRARY_CONTAINS: &str = "/v1/host/library/contains";
    pub const LIBRARY_SEARCH: &str = "/v1/host/library/search";
    pub const PLAYLISTS_LIST: &str = "/v1/host/playlists/list";
    pub const PLAYLISTS_GET: &str = "/v1/host/playlists/get";
    pub const PLAYLISTS_CREATE: &str = "/v1/host/playlists/create";
    pub const PLAYLISTS_UPDATE: &str = "/v1/host/playlists/update";
    pub const PLAYLISTS_TRACKS_REPLACE: &str = "/v1/host/playlists/tracks/replace";
    pub const PLAYLISTS_TRACKS_ADD: &str = "/v1/host/playlists/tracks/add";
    pub const PLAYLISTS_TRACKS_REMOVE: &str = "/v1/host/playlists/tracks/remove";
    pub const PLAYLISTS_DELETE: &str = "/v1/host/playlists/delete";
    pub const PLAYLISTS_COVER_PUT: &str = "/v1/host/playlists/cover/put";
    pub const STARS_SET: &str = "/v1/host/stars/set";
    pub const STARS_LIST: &str = "/v1/host/stars/list";
    pub const RATINGS_SET: &str = "/v1/host/ratings/set";
    pub const RATINGS_LIST: &str = "/v1/host/ratings/list";
    pub const QUEUE_GET: &str = "/v1/host/queue/get";
    pub const QUEUE_PUT: &str = "/v1/host/queue/put";
    pub const PLAYBACK_REPORT: &str = "/v1/host/playback/report";
    pub const PLAYBACK_NOW_PLAYING: &str = "/v1/host/playback/now-playing";
    pub const HISTORY_RECENT: &str = "/v1/host/history/recent";
    pub const HISTORY_FREQUENT: &str = "/v1/host/history/frequent";
    pub const PLAYBACK_PREPARE: &str = "/v1/host/playback/prepare";
    pub const COVER_PREPARE: &str = "/v1/host/cover/prepare";
    pub const STORAGE_GET: &str = "/v1/host/storage/get";
    pub const STORAGE_PUT: &str = "/v1/host/storage/put";
    pub const STORAGE_DELETE: &str = "/v1/host/storage/delete";
    pub const STORAGE_LIST: &str = "/v1/host/storage/list";
}
