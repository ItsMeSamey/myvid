//! Pure subtitle search presentation state. The existing provider owns
//! credentials/network and Qt owns the asynchronous widget lifetime.
//! FFI safety: a session handle is GUI-thread exclusive, obtained from new
//! and used until drop. Borrowed text arguments are valid NUL-terminated
//! strings for the call. The provider worker never touches the session.
use crate::{cs, input};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    ffi::{c_char, c_void},
};
#[derive(Default, PartialEq)]
enum Busy {
    #[default]
    Idle,
    Search,
    Download,
}
struct Session {
    source: String,
    serial: u64,
    page: i32,
    max_page: i32,
    busy: Busy,
    ids: HashSet<i64>,
}
impl Session {
    fn new(source: String, serial: u64) -> Self {
        Self {
            source,
            serial,
            page: 1,
            max_page: 1,
            busy: Busy::Idle,
            ids: HashSet::new(),
        }
    }
    fn search(&mut self, offset: i32) -> i32 {
        if self.busy != Busy::Idle {
            return 0;
        }
        self.page = if offset == 0 {
            1
        } else {
            self.page.saturating_add(offset).clamp(1, 100)
        };
        self.busy = Busy::Search;
        self.ids.clear();
        self.page
    }
    fn finished(&mut self, v: &Value) -> Value {
        if self.busy != Busy::Search {
            return json!({});
        }
        self.busy = Busy::Idle;
        self.max_page = v["total_pages"].as_i64().unwrap_or(1).clamp(1, 100) as i32;
        let mut rows = Vec::new();
        for entry in v["data"].as_array().into_iter().flatten() {
            let a = &entry["attributes"];
            for f in a["files"].as_array().into_iter().flatten() {
                let id = f["file_id"].as_i64().unwrap_or(0);
                if id <= 0 || !self.ids.insert(id) {
                    continue;
                }
                rows.push(json!({"id":id,"language":a["language"],"exact":a["moviehash_match"],"impaired":a["hearing_impaired"],"name":f["file_name"],"count":a["download_count"],"release":a["release"]}));
            }
        }
        json!({"page":self.page,"max_page":self.max_page,"previous":self.page>1,"next":v.get("error").is_none()&&self.page<self.max_page,
            "error":v["error"],"total_count":v["total_count"].as_i64().unwrap_or(rows.len() as i64),"rows":rows})
    }
    fn begin_download(&mut self, id: i64) -> bool {
        if self.busy != Busy::Idle || !self.ids.contains(&id) {
            return false;
        }
        self.busy = Busy::Download;
        true
    }
    fn finish_download(&mut self, source: &str, serial: u64) -> u8 {
        if self.busy != Busy::Download {
            return 0;
        }
        self.busy = Busy::Idle;
        1 | ((self.page > 1) as u8) << 1
            | ((self.page < self.max_page) as u8) << 2
            | ((self.serial == serial && self.source == source) as u8) << 3
    }
}
unsafe fn session<'a>(p: *mut c_void) -> Option<&'a mut Session> {
    unsafe { p.cast::<Session>().as_mut() }
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_sub_new(source: *const c_char, serial: u64) -> *mut c_void {
    Box::into_raw(Box::new(Session::new(input(source), serial))).cast()
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_sub_drop(p: *mut c_void) {
    if !p.is_null() {
        unsafe { drop(Box::from_raw(p.cast::<Session>())) }
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_sub_search(p: *mut c_void, offset: i32) -> i32 {
    (unsafe { session(p) }).map_or(0, |s| s.search(offset))
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_sub_results(p: *mut c_void, raw: *const c_char) -> *mut c_char {
    let v = serde_json::from_str(&input(raw)).unwrap_or(Value::Null);
    let out = (unsafe { session(p) }).map_or(Value::Null, |s| s.finished(&v));
    cs(&out.to_string()).into_raw()
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_sub_download(p: *mut c_void, id: i64) -> u8 {
    (unsafe { session(p) }).is_some_and(|s| s.begin_download(id)) as u8
}
#[no_mangle]
pub unsafe extern "C" fn my_ui_sub_downloaded(
    p: *mut c_void,
    source: *const c_char,
    serial: u64,
) -> u8 {
    (unsafe { session(p) }).map_or(0, |s| s.finish_download(&input(source), serial))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pages_dedup_and_never_attach_to_changed_media() {
        let mut s = Session::new("a".into(), 42);
        assert_eq!(s.search(0), 1);
        assert_eq!(s.search(1), 0);
        let result=s.finished(&json!({"total_pages":3,"data":[{"attributes":{"files":[{"file_id":5},{"file_id":5},{"file_id":0}]}}]}));
        assert_eq!(result["rows"].as_array().unwrap().len(), 1);
        assert_eq!(result["next"], true);
        assert!(!s.begin_download(999));
        assert!(s.begin_download(5));
        assert_eq!(s.search(1), 0);
        assert_eq!(s.finish_download("a", 43), 5);
        assert_eq!(s.search(1), 2);
        let result = s.finished(&json!({"error":"offline","total_pages":3}));
        assert_eq!(result["previous"], true);
        assert_eq!(result["next"], false);
        assert!(!s.begin_download(5));
    }
}
