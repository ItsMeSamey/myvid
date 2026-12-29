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
    pub(crate) fn splice_at(&mut self, index: usize, rows: impl IntoIterator<Item = T>) {
        Arc::make_mut(&mut self.entries).splice(index..index + 1, rows);
        self.revision = next_list_revision();
    }
    pub(crate) fn insert_many(&mut self, index: usize, rows: impl IntoIterator<Item = T>) {
        Arc::make_mut(&mut self.entries).splice(index..index, rows);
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

/// Both the normal producer and the fresh-map diagnostic oracle emit the
/// same exact property names and Display representations.
pub(crate) trait PropertySink {
    fn put(&mut self, key: &str, value: impl std::fmt::Display);
}
impl PropertySink for HashMap<String, String> {
    fn put(&mut self, key: &str, value: impl std::fmt::Display) {
        self.insert(key.to_owned(), value.to_string());
    }
}

/// Internal snapshot map; the C ABI and diagnostic JSON still expose
/// ordinary key/value strings. A single generation bit per entry permits
/// exact in-place reuse without a spare map or third hash lookup.
#[derive(Clone, Default)]
pub struct PropertyMap {
    entries: HashMap<String, PropertyEntry>,
    mark: bool,
}
#[derive(Clone)]
struct PropertyEntry { value: String, mark: bool }
impl PropertyMap {
    pub fn get(&self,key:&str)->Option<&String>{self.entries.get(key).map(|e|&e.value)}
    pub fn iter(&self)->impl Iterator<Item=(&String,&String)>{self.entries.iter().map(|(k,e)|(k,&e.value))}
    pub fn len(&self)->usize{self.entries.len()}
    pub fn insert(&mut self,key:String,value:String)->Option<String>{
        self.entries.insert(key,PropertyEntry{value,mark:self.mark}).map(|e|e.value)
    }
    #[cfg(test)]
    pub fn remove(&mut self,key:&str)->Option<String>{self.entries.remove(key).map(|e|e.value)}
    #[cfg(test)]
    pub fn is_empty(&self)->bool{self.entries.is_empty()}
    #[cfg(test)]
    fn contains_key(&self,key:&str)->bool{self.entries.contains_key(key)}
    fn put(&mut self,key:&str,value:impl std::fmt::Display){
        use std::fmt::Write;
        if let Some(entry)=self.entries.get_mut(key){
            entry.mark=self.mark;
            entry.value.clear();
            write!(&mut entry.value,"{value}").unwrap();
        }else{
            self.insert(key.to_owned(),value.to_string());
        }
    }
}
#[cfg(test)]
impl std::ops::Index<&str> for PropertyMap{
    type Output=String;
    fn index(&self,key:&str)->&Self::Output{self.get(key).unwrap()}
}
/// The actor owns a retired snapshot while rebuilding it. Flip its
/// generation; each write marks exactly that key, then sweep unmentioned
/// optional fields. Publication only occurs after finish, under the
/// existing snapshot mutex. Readers never observe a partial generation.
pub(crate) struct PropertyWriter<'a>{
    map:&'a mut PropertyMap,
    #[cfg(test)]
    oracle:Option<HashMap<String,String>>,
}
impl<'a> PropertyWriter<'a>{
    pub(crate) fn new(map:&'a mut PropertyMap)->Self{
        map.mark=!map.mark;
        Self{map,#[cfg(test)] oracle:None}
    }
    #[cfg(test)]
    pub(crate) fn verify_with_fresh_map(&mut self){self.oracle=Some(HashMap::new());}
    pub(crate) fn finish(self,source_changed:bool){
        let mark=self.map.mark;
        self.map.entries.retain(|_,entry|entry.mark==mark);
        if source_changed {
            let limit=self.map.len().saturating_mul(4).max(256);
            if self.map.entries.capacity()>limit{self.map.entries.shrink_to(self.map.len().max(128));}
            for entry in self.map.entries.values_mut(){trim_text(&mut entry.value);}
        }
        #[cfg(test)]
        if let Some(expected)=self.oracle{
            assert_eq!(self.map.len(),expected.len());
            for (key,value) in expected{assert_eq!(self.map.get(&key),Some(&value));}
        }
    }
}
impl PropertySink for PropertyWriter<'_>{
    fn put(&mut self,key:&str,value:impl std::fmt::Display){
        #[cfg(test)]
        if let Some(expected)=&mut self.oracle{expected.put(key,&value);}
        self.map.put(key,value);
    }
}
pub(crate) fn trim_text(text: &mut String) {
    if text.capacity() > 256 * 1024 && text.len() < text.capacity() / 4 {
        text.shrink_to(text.len().max(4096));
    }
}
pub(crate) fn replace_text(text: &mut String, value: &str, source_changed: bool) {
    text.clear();
    text.push_str(value);
    if source_changed { trim_text(text); }
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub status: String,
    pub source: String,
    pub properties: PropertyMap,
    pub tracks: List<Value>,
    pub playlist: List<PlaylistRow>,
    pub serial: u64,
    pub revision: u64,
    #[cfg(any(test, feature = "qa"))]
    pub(crate) video_memory: crate::video_memory::CoreMemory,
}

/// Keep the retired generation only while the actor is active. On an
/// idle park drop it outside the publication lock, including its optional
/// text and uniquely-owned previous track/playlist lists. Recreate lazily
/// on the next admitted publication, never allocate a spare just to sleep.
#[derive(Default)]
pub(crate) struct RetiredSnapshot(Option<Snapshot>);
impl RetiredSnapshot {
    pub(crate) fn take(&mut self)->Snapshot{self.0.take().unwrap_or_default()}
    pub(crate) fn recycle(&mut self,retired:Snapshot,dormant:bool){
        debug_assert!(self.0.is_none());
        if !dormant { self.0=Some(retired); }
    }
}
/// Swap a complete writer-owned generation with the published one.
/// If the lock is poisoned, neither generation is mutated and the reader
/// continues to reject that lock as before. No destruction under the lock.
#[inline]
pub(crate) fn publish_snapshot(output:&std::sync::Mutex<Snapshot>,next:&mut Snapshot)->bool{
    let Ok(mut current)=output.lock() else{return false};
    std::mem::swap(&mut *current,next);
    true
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
        out.push(b'{');
        for (index,(key,value)) in self.properties.iter().enumerate(){
            if index!=0{out.push(b',');}
            serde_json::to_writer(&mut out,key).unwrap();
            out.push(b':');
            serde_json::to_writer(&mut out,value).unwrap();
        }
        out.push(b'}');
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

#[cfg(test)]
#[test]
fn retired_properties_keep_exact_keys_and_trim_rare_text() {
    use crate::test_alloc::measure;
    let mut current=PropertyMap::default();
    let huge="x".repeat(512*1024);
    {
        let mut w=PropertyWriter::new(&mut current);
        w.verify_with_fresh_map();
        w.put("sub-text", &huge);
        w.put("arbitrary-control", "a\0文");
        w.put("duration", 12.5);
        w.put("duration", -0.0);
        w.put("cache-kind", "ram");
        w.finish(false);
    }
    assert_eq!(current["duration"],"-0");
    assert_eq!(current["arbitrary-control"],"a\0文");
    let oversized=current["sub-text"].capacity();
    {
        let mut w=PropertyWriter::new(&mut current);
        w.verify_with_fresh_map();
        w.put("sub-text", "short");
        w.put("arbitrary-control", "a\0文");
        w.put("duration", 12.5);
        w.finish(true);
    }
    assert!(current["sub-text"].capacity() < oversized/4);
    assert!(!current.contains_key("cache-kind"));
    let cycle=|current: &mut PropertyMap| {
        let mut w=PropertyWriter::new(current);
        w.put("sub-text","short");
        w.put("arbitrary-control","a\0文");
        w.put("duration",12.5);
        w.finish(false);
    };
    for _ in 0..3 { cycle(&mut current); }
    assert_eq!(measure(|| for _ in 0..1000 {cycle(&mut current);}),[0,0,0]);
    let snapshot=Snapshot{properties:current,..Default::default()};
    let json:Value=serde_json::from_slice(&snapshot.encode(None)).unwrap();
    assert_eq!(json["properties"],serde_json::json!({"sub-text":"short","arbitrary-control":"a\0文","duration":"12.5"}));
}

#[cfg(test)]
#[test]
fn poisoned_publication_preserves_both_generations() {
    let mut old=Snapshot{serial:1,revision:1,..Default::default()};
    old.properties.insert("path".into(),"old.mp4".into());
    let output=std::sync::Mutex::new(old);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(||{
        let _guard=output.lock().unwrap();
        panic!("deliberately poison snapshot publication");
    })).is_err());
    let mut next=Snapshot{serial:2,revision:2,..Default::default()};
    {
        let mut writer=PropertyWriter::new(&mut next.properties);
        writer.put("path","new.mp4");
        writer.put("cache-kind","ram");
        writer.finish(false);
    }
    assert!(!publish_snapshot(&output,&mut next));
    assert_eq!(next.serial,2);
    assert_eq!(next.properties["path"],"new.mp4");
    // Actor may continue rebuilding its own spare generation. Optional
    // keys disappear even after a failed publication; old remains intact.
    next.serial=3;
    {
        let mut writer=PropertyWriter::new(&mut next.properties);
        writer.put("path","third.mp4");
        writer.finish(true);
    }
    assert!(!publish_snapshot(&output,&mut next));
    assert!(!next.properties.contains_key("cache-kind"));
    let old=match output.lock(){Ok(_)=>panic!("expected poison"),Err(e)=>e.into_inner()};
    assert_eq!(old.serial,1);
    assert_eq!(old.properties["path"],"old.mp4");
}

#[cfg(test)]
#[test]
fn dormant_retirement_frees_large_text_and_unique_playlist_without_allocating() {
    use crate::test_alloc::measure;
    let mut prior=Snapshot{serial:1,..Default::default()};
    prior.properties.insert("sub-text".into(),"x".repeat(512*1024));
    prior.status="z".repeat(512*1024);
    prior.playlist=List::from((0..25_000).map(|i|PlaylistRow{
        name:Arc::from(format!("item {i}")),path:Arc::from(format!("/file/{i}")),
        provisional:false,
    }).collect::<Vec<_>>());
    let weak=Arc::downgrade(&prior.playlist.entries);
    let output=std::sync::Mutex::new(prior);
    let mut pool=RetiredSnapshot::default();
    let mut stopped=pool.take();
    stopped.serial=2;
    stopped.properties.insert("idle-active".into(),"yes".into());
    assert!(publish_snapshot(&output,&mut stopped));
    assert!(weak.upgrade().is_some());
    let counts=measure(||pool.recycle(stopped,true));
    assert_eq!([counts[0],counts[1]],[0,0]);
    assert!(counts[2]>25_000);
    assert!(pool.0.is_none()&&weak.upgrade().is_none());
    assert_eq!(output.lock().unwrap().serial,2);
    // No spare generation is created until a new publication is admitted.
    // Confirm a non-dormant recycle retains precisely the already owned map.
    let next=pool.take();
    let counts=measure(||pool.recycle(next,false));
    assert_eq!(counts,[0,0,0]);
    assert!(pool.0.is_some());
}
