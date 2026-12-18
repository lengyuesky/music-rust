use std::{collections::HashMap, hash::Hash, sync::Mutex, time::Instant};

use lxsc_plugin_sdk::HostClient;
use lxsc_proto::Track;
use tokio::sync::OnceCell;

use crate::{auth::Session, ids::Resource, media::Resume};

pub type TokenKey = [u8; 32];

/// 小型有界热点缓存；驱逐只影响性能，持久 GUID 仍从宿主私有存储反解。
pub struct Cache<K, V> {
    pub entries: HashMap<K, (V, u64)>,
    clock: u64,
    capacity: usize,
}

impl<K: Clone + Eq + Hash, V: Clone> Cache<K, V> {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            clock: 0,
            capacity,
        }
    }
    pub fn get(&mut self, key: &K) -> Option<V> {
        let (value, stamp) = self.entries.get_mut(key)?;
        self.clock = self.clock.wrapping_add(1);
        *stamp = self.clock;
        Some(value.clone())
    }
    pub fn insert(&mut self, key: K, value: V) {
        if !self.entries.contains_key(&key)
            && self.entries.len() >= self.capacity
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, stamp))| *stamp)
                .map(|(key, _)| key.clone())
        {
            self.entries.remove(&oldest);
        }
        self.clock = self.clock.wrapping_add(1);
        self.entries.insert(key, (value, self.clock));
    }
    pub fn remove(&mut self, key: &K) {
        self.entries.remove(key);
    }
}

#[derive(Clone)]
pub struct Grant {
    pub resource: Resource,
    pub track: Option<Track>,
    pub expires: Instant,
}

pub struct App {
    pub host: HostClient,
    pub server_id: OnceCell<String>,
    pub mappings: Mutex<Cache<String, Resource>>,
    pub sessions: Mutex<Cache<TokenKey, Session>>,
    pub grants: Mutex<Cache<(TokenKey, String), Grant>>,
    pub downloads: Mutex<Cache<(TokenKey, String), Resume>>,
}

impl App {
    pub fn new(host: HostClient) -> Self {
        Self {
            host,
            server_id: OnceCell::new(),
            mappings: Mutex::new(Cache::new(4096)),
            sessions: Mutex::new(Cache::new(4096)),
            grants: Mutex::new(Cache::new(8192)),
            downloads: Mutex::new(Cache::new(4096)),
        }
    }
    pub fn grant(&self, session: TokenKey, resource: Resource, track: Option<Track>) {
        let key = (session, resource.guid());
        let mut cache = self.grants.lock().unwrap();
        cache
            .entries
            .retain(|_, (grant, _)| grant.expires > Instant::now());
        if !cache.entries.contains_key(&key)
            && cache
                .entries
                .keys()
                .filter(|(owner, _)| *owner == session)
                .count()
                >= 2048
            && let Some(oldest) = cache
                .entries
                .iter()
                .filter(|((owner, _), _)| *owner == session)
                .min_by_key(|(_, (_, stamp))| *stamp)
                .map(|(key, _)| key.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(
            key,
            Grant {
                resource,
                track,
                expires: Instant::now() + std::time::Duration::from_secs(1800),
            },
        );
    }
    pub fn granted(&self, session: TokenKey, guid: &str) -> Option<Grant> {
        let key = (session, guid.into());
        let mut cache = self.grants.lock().unwrap();
        let grant = cache.get(&key)?;
        if grant.expires <= Instant::now() {
            cache.remove(&key);
            None
        } else {
            Some(grant)
        }
    }
    pub fn revoke(&self, session: TokenKey) {
        self.sessions.lock().unwrap().remove(&session);
        self.grants
            .lock()
            .unwrap()
            .entries
            .retain(|(owner, _), _| *owner != session);
        self.downloads
            .lock()
            .unwrap()
            .entries
            .retain(|(owner, _), _| *owner != session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{path::Path, time::Duration};

    fn app() -> App {
        App::new(
            HostClient::new(
                Path::new("/tmp/fnmusic-unused-host.sock"),
                "unit-test-token",
            )
            .unwrap(),
        )
    }

    #[test]
    fn 热点缓存按最近使用驱逐但更新不增加容量() {
        let mut cache = Cache::new(2);
        cache.insert("a", 1);
        cache.insert("b", 2);
        assert_eq!(cache.get(&"a"), Some(1));
        cache.insert("c", 3);
        assert!(cache.get(&"b").is_none());
        cache.insert("a", 4);
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.get(&"a"), Some(4));
    }

    #[tokio::test]
    async fn 临时授权隔离会话且读取不续期过期后立即删除() {
        let app = app();
        let resource = Resource::Track {
            id: "tr-fa-test".into(),
        };
        let guid = resource.guid();
        app.grant([1; 32], resource, None);
        let first = app.granted([1; 32], &guid).unwrap();
        assert!(app.granted([2; 32], &guid).is_none());
        assert_eq!(app.granted([1; 32], &guid).unwrap().expires, first.expires);
        app.grants
            .lock()
            .unwrap()
            .entries
            .get_mut(&([1; 32], guid.clone()))
            .unwrap()
            .0
            .expires = Instant::now() - Duration::from_millis(1);
        assert!(app.granted([1; 32], &guid).is_none());
        assert!(app.grants.lock().unwrap().entries.is_empty());
    }

    #[tokio::test]
    async fn 每会话授权限额不会驱逐其他会话且撤销不删除持久映射热点() {
        let app = app();
        let retained = Resource::Track {
            id: "tr-fa-retained".into(),
        };
        let retained_guid = retained.guid();
        app.mappings
            .lock()
            .unwrap()
            .insert(retained_guid.clone(), retained.clone());
        app.grant([2; 32], retained.clone(), None);
        for number in 0..2050 {
            app.grant(
                [1; 32],
                Resource::Track {
                    id: format!("tr-fa-{number}"),
                },
                None,
            );
        }
        assert_eq!(
            app.grants
                .lock()
                .unwrap()
                .entries
                .keys()
                .filter(|(owner, _)| *owner == [1; 32])
                .count(),
            2048
        );
        assert!(app.granted([2; 32], &retained_guid).is_some());
        app.revoke([1; 32]);
        assert_eq!(app.grants.lock().unwrap().entries.len(), 1);
        assert_eq!(
            app.mappings.lock().unwrap().get(&retained_guid),
            Some(retained)
        );
        assert_eq!(app.grants.lock().unwrap().capacity, 8192);
        assert_eq!(app.sessions.lock().unwrap().capacity, 4096);
    }
}
