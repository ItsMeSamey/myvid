//! GUI-only snapshot transfer. Keep diagnostic JSON stable; hot UI properties
//! use a reusable flat UTF-8 arena + offsets, with rare list revisions in JSON.
//! FFI safety: the GUI thread exclusively owns a Reader; player remains live.
//! Returned immutable byte/record slices are valid until the next successful
//! read or drop. A failed read does not modify the reader. Copy data before
//! any possible re-entrant Qt event. Null is handled,
//! but the caller must not reuse/dereference a retired or foreign pointer.
use crate::{frontend, snapshot::Snapshot, Ordering};
use std::ffi::c_void;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Property {
    key_offset: usize,
    key_len: usize,
    value_offset: usize,
    value_len: usize,
}
#[derive(Default)]
struct Reader {
    text: Vec<u8>,
    properties: Vec<Property>,
    lists: Vec<u8>,
    serial: u64,
    status: [usize; 2],
}
#[repr(C)]
pub struct PropertyView {
    serial: u64,
    valid: u8,
    reserved: [u8; 7],
    text: *const u8,
    properties: *const Property,
    count: usize,
    lists: *const u8,
    list_len: usize,
    status_offset: usize,
    status_len: usize,
}
impl Default for PropertyView {
    fn default() -> Self {
        Self {
            serial: 0,
            valid: 0,
            reserved: [0; 7],
            text: std::ptr::null(),
            properties: std::ptr::null(),
            count: 0,
            lists: std::ptr::null(),
            list_len: 0,
            status_offset: 0,
            status_len: 0,
        }
    }
}
impl Reader {
    fn clear(&mut self) {
        self.text.clear();
        self.properties.clear();
        self.lists.clear();
        self.status = [0; 2];
    }
    fn add(&mut self, key: &str, value: &str) {
        let key_offset = self.text.len();
        self.text.extend_from_slice(key.as_bytes());
        let value_offset = self.text.len();
        self.text.extend_from_slice(value.as_bytes());
        self.properties.push(Property {
            key_offset,
            key_len: key.len(),
            value_offset,
            value_len: value.len(),
        });
    }
    fn copy_properties(&mut self, s: &Snapshot) -> f64 {
        for (key, value) in s.properties.iter() {
            self.add(key, value);
        }
        let offset = self.text.len();
        self.text.extend(s.status.bytes().filter(|v| *v != 0));
        self.status = [offset, self.text.len() - offset];
        s.properties
            .get("duration")
            .and_then(|n| n.parse().ok())
            .unwrap_or(0.)
    }
    fn override_value(&mut self, key: &str, value: &str) {
        // Only the six projected seek fields can override. They never alter
        // the underlying immutable backend snapshot.
        if let Some(p) = self
            .properties
            .iter_mut()
            .find(|p| self.text[p.key_offset..p.key_offset + p.key_len] == *key.as_bytes())
        {
            p.value_offset = self.text.len();
            p.value_len = value.len();
            self.text.extend_from_slice(value.as_bytes());
        } else {
            self.add(key, value)
        }
    }
    fn view(&self, serial: u64) -> PropertyView {
        PropertyView {
            serial,
            valid: 1,
            reserved: [0; 7],
            text: self.text.as_ptr(),
            properties: self.properties.as_ptr(),
            count: self.properties.len(),
            lists: self.lists.as_ptr(),
            list_len: self.lists.len(),
            status_offset: self.status[0],
            status_len: self.status[1],
        }
    }
}
// Tests of the actual player actor must read the same separate status
// slice as Qt; diagnostic JSON intentionally omits it.
#[cfg(test)]
pub(crate) unsafe fn status_slice_for_test(player:*mut c_void, reader:*mut c_void)->Option<String>{
    let view=unsafe{my_ui_snapshot_read(player,reader,0,0)};
    if view.valid==0{return None}
    if view.status_len==0{return Some(String::new())}
    let bytes=unsafe{std::slice::from_raw_parts(view.text.add(view.status_offset),view.status_len)};
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}
#[no_mangle]
pub extern "C" fn my_ui_snapshot_new() -> *mut c_void {
    Box::into_raw(Box::new(Reader::default())).cast()
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_snapshot_drop(p: *mut c_void) {
    if !p.is_null() {
        unsafe { drop(Box::from_raw(p.cast::<Reader>())) }
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_snapshot_read(
    player: *mut c_void,
    reader: *mut c_void,
    known_tracks: u64,
    known_playlist: u64,
) -> PropertyView {
    let Some(p) = frontend(player) else {
        return PropertyView::default();
    };
    let Some(reader) = (unsafe { reader.cast::<Reader>().as_mut() }) else {
        return PropertyView::default();
    };
    let known = [known_tracks, known_playlist];
    let (serial, revision, duration, changed) = {
        let Ok(s) = p.snapshot.lock() else {
            return PropertyView::default();
        };
        reader.clear();
        let duration = reader.copy_properties(&s);
        // Clone only immutable Arc generations, not properties. List JSON
        // encoding stays outside the actor's snapshot lock.
        let changed = (s.list_revisions() != known).then(|| Snapshot {
            tracks: s.tracks.clone(),
            playlist: s.playlist.clone(),
            status: String::new(),
            source: String::new(),
            properties: Default::default(),
            serial: s.serial,
            revision: s.revision,
            #[cfg(any(test, feature = "qa"))]
            video_memory: Default::default(),
        });
        (s.serial, s.revision, duration, changed)
    };
    // The property/list generation belongs to the copied snapshot, not
    // the independently advancing command admission epoch.
    if p.revision.load(Ordering::Acquire) == revision {
        p.seeks.project_fields(revision, serial, duration, |key, value| {
            reader.override_value(key, value)
        });
    }
    if let Some(s) = changed {
        s.encode_lists(known, &mut reader.lists);
    } else if reader.lists.capacity() > 64 * 1024 {
        // List bytes are transient and no longer borrowed on this call.
        // Reuse during bursts of queue changes, free a large arena once stable.
        reader.lists = Vec::new();
    }
    if serial != reader.serial {
        reader.serial = serial;
        // A rare giant property (e.g. a caption) must not retain its arena
        // for the lifetime of unrelated sources. No trim during playback.
        if reader.text.capacity() > 256 * 1024 && reader.text.len() < reader.text.capacity() / 4 {
            reader.text.shrink_to(reader.text.len().max(64 * 1024));
        }
    }
    reader.view(serial)
}
#[cfg(test)]
#[derive(Default)]
pub(crate) struct ProducerReader {
    inner: Reader,
    known: [u64; 2],
}
#[cfg(test)]
impl ProducerReader {
    // Mirrors the GUI cadence/ABI without Qt or GPU; caller owns both this
    // reader and the live player throughout. No references leave read.
    pub(crate) fn sample(&mut self, player: *mut c_void) -> (f64, u64, u64, bool, bool) {
        let view = unsafe {
            my_ui_snapshot_read(player, (&mut self.inner as *mut Reader).cast(), self.known[0], self.known[1])
        };
        assert_ne!(view.valid, 0);
        if !self.inner.lists.is_empty() {
            let lists: serde_json::Value = serde_json::from_slice(&self.inner.lists).unwrap();
            self.known = [lists["tracks_revision"].as_u64().unwrap(), lists["playlist_revision"].as_u64().unwrap()];
        }
        let get = |key: &str| self.inner.properties.iter()
            .find(|p| self.inner.text[p.key_offset..p.key_offset+p.key_len] == *key.as_bytes())
            .map(|p| std::str::from_utf8(&self.inner.text[p.value_offset..p.value_offset+p.value_len]).unwrap())
            .unwrap_or("");
        (
            get("time-pos").parse().unwrap_or(0.),
            get("decoded-video-frames").parse().unwrap_or(0),
            get("played-audio-frames").parse().unwrap_or(0),
            get("playback-eof") == "yes",
            get("cache-kind") == "ram",
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ffi::CString,
        hint::black_box,
    };
    use crate::test_alloc::measure;
    #[test]
    fn steady_packed_projection_allocations_vs_legacy_json() {
        let mut snapshot = Snapshot::default();
        snapshot.serial = 1;
        snapshot.revision = 1;
        snapshot.status = "Opening…".into();
        snapshot.properties.insert("duration".into(), "120".into());
        for n in 0..100 {
            snapshot
                .properties
                .insert(format!("scalar-{n}"), format!("value {n}"));
        }
        let seek = crate::seek_control::SeekControl::default();
        let (r, _) = seek
            .offer(1, 1, 21.25, "absolute+exact", 0., 120., || {})
            .unwrap();
        seek.settle(r, Ok((Some(21.2501), 42)));
        let known = snapshot.list_revisions();
        let mut packed = Reader::default();
        let update = |p: &mut Reader| {
            p.clear();
            let duration = p.copy_properties(&snapshot);
            seek.project_fields(1, 1, duration, |key, value| p.override_value(key, value));
            black_box(p.view(1));
        };
        update(&mut packed); // allocate only warm reusable arena
        let new = measure(|| {
            for _ in 0..1000 {
                update(&mut packed)
            }
        });
        let old = measure(|| {
            for _ in 0..1000 {
                let mut snapshot = snapshot.clone();
                seek.project(1, 1, &mut snapshot.properties);
                black_box(CString::new(snapshot.encode(Some(known))).unwrap());
            }
        });
        eprintln!("SNAPSHOT_ALLOCATIONS 1000 settled-seek updates old alloc/realloc/free={old:?} packed={new:?}");
        assert_eq!(new, [0, 0, 0]);
        assert!(old[0] > 100_000);
        let mut expected = snapshot.clone();
        seek.project(1, 1, &mut expected.properties);
        for p in packed.properties {
            let key =
                std::str::from_utf8(&packed.text[p.key_offset..p.key_offset + p.key_len]).unwrap();
            let value =
                std::str::from_utf8(&packed.text[p.value_offset..p.value_offset + p.value_len])
                    .unwrap();
            assert_eq!(expected.properties.remove(key).as_deref(), Some(value));
        }
        assert!(expected.properties.is_empty());
    }
    #[test]
    fn packed_properties_preserve_unicode_nul_and_override() {
        let mut r = Reader::default();
        r.add("x", "a\0文");
        r.add("seek-target", "12");
        r.override_value("seek-target", "18");
        r.override_value("seek-pending", "yes");
        let read = |p: Property| {
            (
                &r.text[p.key_offset..p.key_offset + p.key_len],
                &r.text[p.value_offset..p.value_offset + p.value_len],
            )
        };
        assert_eq!(read(r.properties[0]), ("x".as_bytes(), "a\0文".as_bytes()));
        assert_eq!(
            read(r.properties[1]),
            ("seek-target".as_bytes(), "18".as_bytes())
        );
        assert_eq!(
            read(r.properties[2]),
            ("seek-pending".as_bytes(), "yes".as_bytes())
        );
        let old = r.text.capacity();
        r.clear();
        r.add("x", "x");
        assert_eq!(r.text.capacity(), old);
        assert_eq!(r.properties.len(), 1);
    }
}

#[cfg(test)]
#[test]
fn new_seek_is_not_projected_into_old_published_source() {
    use crate::{my_free, my_open, my_prop, my_seek, my_snapshot_delta, Frontend, Work};
    use serde_json::json;
    use std::{
        ffi::{CStr, CString},
        sync::{
            atomic::{AtomicBool, AtomicU64},
            mpsc, Arc, Mutex,
        },
    };
    fn snapshot(epoch: u64, serial: u64, name: &str, duration: &str) -> Snapshot {
        let mut s = Snapshot::default();
        s.revision = epoch;
        s.serial = serial;
        s.properties.insert("path".into(), name.into());
        s.properties.insert("duration".into(), duration.into());
        s.tracks = vec![json!({"id":serial,"title":name})].into();
        s.playlist = vec![crate::snapshot::PlaylistRow {
            name: Arc::from(name),
            path: Arc::from(name),
            provisional: false,
        }]
        .into();
        s
    }
    fn unpack(view: &PropertyView) -> std::collections::HashMap<String, String> {
        let mut out = std::collections::HashMap::new();
        if view.valid != 0 {
            for item in unsafe { std::slice::from_raw_parts(view.properties, view.count) } {
                let key = unsafe {
                    std::slice::from_raw_parts(view.text.add(item.key_offset), item.key_len)
                };
                let value = unsafe {
                    std::slice::from_raw_parts(view.text.add(item.value_offset), item.value_len)
                };
                out.insert(
                    std::str::from_utf8(key).unwrap().into(),
                    std::str::from_utf8(value).unwrap().into(),
                );
            }
        }
        out
    }
    fn take(raw: *mut std::ffi::c_char) -> String {
        let s = unsafe { CStr::from_ptr(raw) }
            .to_string_lossy()
            .into_owned();
        my_free(raw);
        s
    }
    let (tx, rx) = mpsc::channel();
    let front = Box::new(Frontend {
        frames: Default::default(),
        bitmaps: Default::default(),
        present_revision: Arc::new(AtomicU64::new(1)),
        presented_revision: Arc::new(AtomicU64::new(1)),
        visible_renderer: Arc::new(AtomicBool::new(false)),subtitle_viewport:Default::default(),
        revision: Arc::new(AtomicU64::new(1)),
        shutdown: Arc::new(AtomicBool::new(false)),
        seeks: Default::default(),
        force_rgba: Default::default(),
        tx,
        snapshot: Arc::new(Mutex::new(snapshot(1, 41, "old.mp4", "120"))),
        worker: None,
        display_events: None,
        idle_ui_events: None,
    });
    let raw = (&*front as *const Frontend).cast_mut().cast::<c_void>();
    let name = CString::new("new.mp4").unwrap();
    let amount = CString::new("50").unwrap();
    let mode = CString::new("absolute-percent+exact").unwrap();
    // Real public UI entry points, but deliberately no actor consuming the
    // queue: source cancellation is immediate, next snapshot is not.
    my_open(raw, name.as_ptr(), false);
    assert!(matches!(rx.recv().unwrap(), Work::Open(_, _, 2)));
    assert_eq!(my_seek(raw, amount.as_ptr(), mode.as_ptr()),0);
    front.seeks.begin_row(2,42);
    let (request,_)=front.seeks.offer(2,42,50.,"absolute-percent+exact",0.,0.,||{}).unwrap();
    let ticket=request.ticket;
    let reader = my_ui_snapshot_new();
    let view = unsafe { my_ui_snapshot_read(raw, reader, 0, 0) };
    let props = unpack(&view);
    let lists: serde_json::Value =
        serde_json::from_slice(unsafe { std::slice::from_raw_parts(view.lists, view.list_len) })
            .unwrap();
    assert_eq!(view.serial, 41);
    assert_eq!(props["path"], "old.mp4");
    assert_eq!(lists["playlist"][0]["title"], "old.mp4");
    assert!(!props.contains_key("seek-ticket"));
    assert!(!props.contains_key("seek-target"));
    let legacy: serde_json::Value =
        serde_json::from_str(&take(my_snapshot_delta(raw, 0, 0))).unwrap();
    assert_eq!(legacy["serial"], 41);
    assert!(legacy["properties"]["seek-target"].is_null());
    assert_eq!(
        take(my_prop(raw, CString::new("seek-target").unwrap().as_ptr())),
        ""
    );
    eprintln!("FIXED: old serial41/duration120/old list suppressed new epoch2 ticket {ticket}");
    *front.snapshot.lock().unwrap() = snapshot(2, 42, "new.mp4", "10");
    let view = unsafe { my_ui_snapshot_read(raw, reader, 0, 0) };
    assert_eq!(view.serial, 42);
    assert_eq!(unpack(&view)["seek-target"], "5");
    // A failed read must not invalidate the prior immutable arena. The GUI
    // temporarily detaches this view and restores it on failure.
    let prior = unpack(&view);
    let prior_lengths = unsafe {
        let r = &*reader.cast::<Reader>();
        (r.text.len(), r.properties.len(), r.lists.len())
    };
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = front.snapshot.lock().unwrap();
        panic!("deliberate snapshot poison");
    })).is_err());
    let failed = unsafe { my_ui_snapshot_read(raw, reader, 0, 0) };
    assert_eq!(failed.valid, 0);
    assert_eq!(unsafe {
        let r = &*reader.cast::<Reader>();
        (r.text.len(), r.properties.len(), r.lists.len())
    }, prior_lengths);
    assert_eq!(unpack(&view), prior);

    eprintln!("COHERENT after next snapshot: new serial42/duration10 target5");
    unsafe {
        my_ui_snapshot_drop(reader);
    }
}


#[cfg(test)]
#[test]
fn old_row_seek_cannot_override_upcoming_row_restore_or_compose_on_other_row() {
    use crate::{Frontend,Work,my_seek,my_seek_for_serial};
    use std::{ffi::CString,sync::{Arc,Mutex,mpsc,atomic::{AtomicBool,AtomicU64,Ordering}}};
    let (tx,rx)=mpsc::channel();
    let make=|serial:u64,duration:&str| {
        let mut s=Snapshot::default();s.serial=serial;s.revision=1;
        // Distinct selections can have exactly the same source path.
        s.properties.insert("path".into(),"repeated.mp4".into());
        s.properties.insert("idle-active".into(),"no".into());
        s.properties.insert("duration".into(),duration.into());
        s.properties.insert("time-pos".into(),"1".into());
        s
    };
    let front=Box::new(Frontend{
        frames:Default::default(),bitmaps:Default::default(),present_revision:Arc::new(AtomicU64::new(1)),
        presented_revision:Arc::new(AtomicU64::new(1)),visible_renderer:Arc::new(AtomicBool::new(false)),subtitle_viewport:Default::default(),
        revision:Arc::new(AtomicU64::new(1)),shutdown:Arc::new(AtomicBool::new(false)),seeks:Default::default(),
        force_rgba:Default::default(),tx,snapshot:Arc::new(Mutex::new(make(41,"120"))),worker:None,
        display_events:None,idle_ui_events:None,
    });
    let raw=(&*front as *const Frontend).cast_mut().cast::<c_void>();
    let seek=|n:&str,m:&str|my_seek(raw,CString::new(n).unwrap().as_ptr(),CString::new(m).unwrap().as_ptr());
    let scoped=|serial:u64,n:&str|my_seek_for_serial(raw,CString::new(n).unwrap().as_ptr(),c"absolute+exact".as_ptr(),serial);
    front.seeks.begin_row(1,41);
    assert_eq!(scoped(0,"20"),0);
    assert_eq!(scoped(40,"20"),0);
    let prior=scoped(41,"20");
    assert!(prior>0);assert!(matches!(rx.recv().unwrap(),Work::SeekWake));
    let prior=front.seeks.take(1,41).unwrap();
    // Exact actor boundary before row open blocks. Preserve its own restore
    // despite a user seek issued from the still-published previous row.
    front.seeks.begin_row(1,42);
    let (restore,_)=front.seeks.offer(1,42,3.,"absolute+exact",0.,0.,||{}).unwrap();
    assert!(front.seeks.take_row_restore(restore));
    assert_eq!(seek("50","absolute-percent+exact"),0);
    assert_eq!(seek("5","relative"),0);
    assert_eq!(scoped(41,"5"),0);
    assert!(!front.seeks.newer_than(restore));
    assert!(!front.seeks.waiting(1));
    assert!(rx.try_recv().is_err());
    let mut props=crate::snapshot::PropertyMap::default();
    front.seeks.project(1,41,&mut props);assert!(props.is_empty());
    front.seeks.settle(prior,Ok((Some(20.),1))); // cannot publish old receipt
    *front.snapshot.lock().unwrap()=make(42,"10");
    // A delayed MPRIS client may still present the previous serial even
    // after the new snapshot is visible to the Rust frontend.
    assert_eq!(scoped(41,"5"),0);
    assert!(rx.try_recv().is_err());
    assert!(!front.seeks.newer_than(restore));
    front.seeks.project(1,42,&mut props);
    assert_eq!(props["seek-ticket"],restore.ticket.to_string());
    front.seeks.settle(restore,Ok((Some(3.),2)));
    let next=seek("2","relative");assert!(next>restore.ticket);
    let latest=seek("2","relative");assert!(latest>next);
    assert!(matches!(rx.recv().unwrap(),Work::SeekWake));
    let request=front.seeks.take(1,42).unwrap();assert_eq!(request.ticket,latest);assert_eq!(request.at(10.),Some(5.));
    // Two rapidly selected rows, neither old published serial is accepted.
    front.seeks.begin_row(1,43);front.seeks.begin_row(1,44);
    assert_eq!(seek("50","absolute-percent+exact"),0);
    front.seeks.settle(request,Ok((Some(5.),3)));
    *front.snapshot.lock().unwrap()=make(44,"8");
    let previous_epoch=front.present_revision.load(Ordering::Acquire);
    assert_eq!(scoped(42,"4"),0);
    for invalid in ["-1","8.000001","NaN","Infinity"] { assert_eq!(scoped(44,invalid),0); }
    assert_eq!(front.present_revision.load(Ordering::Acquire),previous_epoch);
    assert!(rx.try_recv().is_err());
    let ticket=scoped(44,"4");assert!(ticket>latest);
    assert!(matches!(rx.recv().unwrap(),Work::SeekWake));
    let request=front.seeks.take(1,44).unwrap();
    assert_eq!(request.at(8.),Some(4.));assert_eq!(request.serial,44);
    front.snapshot.lock().unwrap().properties.insert("idle-active".into(),"yes".into());
    assert_eq!(scoped(44,"3"),0);
}
