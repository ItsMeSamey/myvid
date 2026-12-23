use serde_json::Value;
use std::{
    collections::HashMap,
    io::Write,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

static NEXT_LIST_REVISION: AtomicU64 = AtomicU64::new(1);
fn next_list_revision() -> u64 {
    NEXT_LIST_REVISION.fetch_add(1, Ordering::Relaxed)
}

/// Immutable generations shared by the controller, publisher and readers.
/// A consumer with no token sends 0, never a live playlist/track token.
pub struct List<T> {
    revision: u64,
    entries: Arc<Vec<T>>,
}
impl<T> Clone for List<T> {
    fn clone(&self) -> Self {
        Self {
            revision: self.revision,
            entries: Arc::clone(&self.entries),
        }
    }
}
impl<T> Default for List<T> {
    fn default() -> Self {
        Self::from(Vec::new())
    }
}
impl<T> From<Vec<T>> for List<T> {
    fn from(entries: Vec<T>) -> Self {
        Self {
            revision: next_list_revision(),
            entries: Arc::new(entries),
        }
    }
}
impl<T: Clone> List<T> {
    pub fn push(&mut self, item: T) {
        Arc::make_mut(&mut self.entries).push(item);
        self.revision = next_list_revision();
    }
    pub fn remove(&mut self, index: usize) {
        Arc::make_mut(&mut self.entries).remove(index);
        self.revision = next_list_revision();
    }
    pub fn replace_at(&mut self, index: usize, item: T) {
        Arc::make_mut(&mut self.entries)[index] = item;
        self.revision = next_list_revision();
    }
    pub fn replace_with(&mut self, item: T) {
        self.entries = Arc::new(vec![item]);
        self.revision = next_list_revision();
    }
}
impl<T> std::ops::Deref for List<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        self.entries.as_slice()
    }
}

/// These strings are also owned by the corresponding controller entry.
/// Even when old/new list generations overlap, the strings aren't copied.
#[derive(Clone)]
pub struct PlaylistRow {
    pub name: Arc<str>,
    pub path: Arc<str>,
    pub provisional: bool,
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub status: String,
    pub source: String,
    pub properties: HashMap<String, String>,
    pub tracks: List<Value>,
    pub playlist: List<PlaylistRow>,
    pub serial: u64,
    pub revision: u64,
}

impl Snapshot {
    pub(crate) fn list_revisions(&self)->[u64;2]{[self.tracks.revision,self.playlist.revision]}
    pub(crate) fn encode_lists(&self,known:[u64;2],out:&mut Vec<u8>){
        let [tr,pl]=self.list_revisions();
        out.clear();
        if known==[tr,pl]{return}
        write!(out,"{{\"tracks_revision\":{},\"playlist_revision\":{}",tr,pl).unwrap();
        self.append_lists(Some(known),out);
        out.push(b'}');
    }
    pub fn encode(&self, known: Option<[u64; 2]>) -> Vec<u8> {
        let mut out = Vec::with_capacity(4096);
        write!(out, "{{\"serial\":{},\"properties\":", self.serial).unwrap();
        serde_json::to_writer(&mut out, &self.properties).unwrap();
        if known.is_some() {
            write!(
                out,
                ",\"tracks_revision\":{},\"playlist_revision\":{}",
                self.tracks.revision, self.playlist.revision
            )
            .unwrap();
        }
        self.append_lists(known,&mut out);
        out.push(b'}');
        out
    }
    fn append_lists(&self,known:Option<[u64;2]>,out:&mut Vec<u8>){
        if known.is_none_or(|v| v[0] != self.tracks.revision) {
            out.extend_from_slice(b",\"tracks\":");
            serde_json::to_writer(&mut *out, &*self.tracks).unwrap();
        }
        if known.is_none_or(|v| v[1] != self.playlist.revision) {
            out.extend_from_slice(b",\"playlist\":[");
            for (i, item) in self.playlist.iter().enumerate() {
                if i != 0 {
                    out.push(b',');
                }
                out.extend_from_slice(b"{\"filename\":");
                serde_json::to_writer(&mut *out, &*item.path).unwrap();
                out.extend_from_slice(b",\"title\":");
                serde_json::to_writer(&mut *out, &*item.name).unwrap();
                if item.provisional {
                    out.extend_from_slice(b",\"provisional\":true");
                }
                out.push(b'}');
            }
            out.push(b']');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(s: &Snapshot, known: Option<[u64; 2]>) -> Value {
        serde_json::from_slice(&s.encode(known)).unwrap()
    }

    #[test]
    fn large_playlist_is_not_reencoded_in_steady_state() {
        let mut s = Snapshot::default();
        let name: Arc<str> = "Unicode 中\r\n\u{0000}".into();
        s.playlist = List::from(
            (0..25_000)
                .map(|i| PlaylistRow {
                    name: Arc::clone(&name),
                    path: format!("file-{i:05}.mp4").into(),
                    provisional: false,
                })
                .collect::<Vec<_>>(),
        );
        let full = parsed(&s, None);
        assert_eq!(full["playlist"].as_array().unwrap().len(), 25_000);
        assert_eq!(full["playlist"][24_999]["title"], &*name);
        assert!(full.get("playlist_revision").is_none());
        let first = parsed(&s, Some([0, 0]));
        assert_eq!(first["playlist"], full["playlist"]);
        let known = [
            first["tracks_revision"].as_u64().unwrap(),
            first["playlist_revision"].as_u64().unwrap(),
        ];
        let initial = s.clone();
        for n in 0..50 {
            s.properties.insert("time-pos".into(), n.to_string());
            let delta = s.encode(Some(known));
            assert!(delta.len() < 256);
            let d: Value = serde_json::from_slice(&delta).unwrap();
            assert!(d.get("tracks").is_none() && d.get("playlist").is_none());
            assert_eq!(d["properties"]["time-pos"], n.to_string());
        }
        assert!(Arc::ptr_eq(&s.playlist.entries, &initial.playlist.entries));
        s.playlist.push(PlaylistRow {
            name: Arc::clone(&name),
            path: "new.mp4".into(),
            provisional: false,
        });
        assert_eq!(initial.playlist.len(), 25_000);
        assert_eq!(s.playlist.len(), 25_001);
        assert!(Arc::ptr_eq(&s.playlist[0].name, &initial.playlist[0].name));
        let second = parsed(&s, Some(known));
        assert_eq!(second["playlist"][25_000]["filename"], "new.mp4");
        assert!(second.get("tracks").is_none());
    }

    #[test]
    fn tracks_clear_and_reopen_are_distinct_independent_updates() {
        let mut s = Snapshot::default();
        let initial = [s.tracks.revision, s.playlist.revision];
        let empty = parsed(&s, Some([0, 0]));
        assert_eq!(empty["tracks"], serde_json::json!([]));
        assert_eq!(empty["playlist"], serde_json::json!([]));
        let mut tracks = List::default();
        tracks.push(serde_json::json!({"id":1, "type":"sub"}));
        s.tracks = tracks.clone();
        let loaded = parsed(&s, Some(initial));
        assert_eq!(loaded["tracks"][0]["id"], 1);
        assert!(loaded.get("playlist").is_none());
        let loaded_tokens = [s.tracks.revision, s.playlist.revision];
        tracks.push(serde_json::json!({"id":2, "type":"audio"}));
        s.tracks = tracks;
        let added = parsed(&s, Some(loaded_tokens));
        assert_eq!(added["tracks"][1]["id"], 2);
        let added_token = s.tracks.revision;
        s.tracks = List::default();
        assert_eq!(
            parsed(&s, Some([added_token, initial[1]]))["tracks"],
            serde_json::json!([])
        );
        let stopped_tokens = [s.tracks.revision, s.playlist.revision];
        s.tracks = List::from(vec![serde_json::json!({"id":1, "type":"sub"})]);
        s.playlist.replace_with(PlaylistRow {
            name: "other".into(),
            path: "other.mp4".into(),
            provisional: false,
        });
        let reopened = parsed(&s, Some(stopped_tokens));
        assert_eq!(reopened["tracks"][0]["id"], 1);
        assert_eq!(reopened["playlist"][0]["filename"], "other.mp4");
        let new_player = Snapshot::default();
        let both = parsed(&new_player, Some(stopped_tokens));
        assert_eq!(both["tracks"], serde_json::json!([]));
        assert_eq!(both["playlist"], serde_json::json!([]));
    }
}
