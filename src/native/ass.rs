//! Native authored ASS presentation. Only one actor owns these handles;
//! no libass pointer survives a render or crosses into the GUI.
use std::{ffi::{c_char, c_int, c_longlong, c_void}, ptr::NonNull, sync::atomic::{AtomicBool, AtomicU64, Ordering}, time::{Duration,Instant}};

const MAX_HEADER: usize = 256 * 1024;
pub(crate) const MAX_EVENTS_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_EVENT_COUNT: usize = 256;
const MAX_IMAGES: usize = 1024;
const MAX_BLEND_PIXELS: usize = 32 * 1024 * 1024;
const MAX_RGBA_BYTES: usize = 16 * 1024 * 1024;
const MAX_RENDER_WIDTH: f64 = 4096.0;
const MAX_RENDER_HEIGHT: f64 = 2160.0;

#[repr(C)]
struct AssImage {
    w: c_int,
    h: c_int,
    stride: c_int,
    bitmap: *const u8,
    color: u32,
    dst_x: c_int,
    dst_y: c_int,
    next: *const AssImage,
    image_type: c_int,
}

// Stable public libass C ABI; the opaque types are never dereferenced.
#[link(name = "ass")]
extern "C" {
    fn ass_library_init() -> *mut c_void;
    fn ass_library_done(library: *mut c_void);
    fn ass_set_extract_fonts(library: *mut c_void, extract: c_int);
    fn ass_add_font(library: *mut c_void, name: *const c_char, data: *const c_char, size: c_int);
    fn ass_renderer_init(library: *mut c_void) -> *mut c_void;
    fn ass_renderer_done(renderer: *mut c_void);
    fn ass_set_fonts(renderer: *mut c_void, font: *const c_char, family: *const c_char,
        provider: c_int, config: *const c_char, update: c_int);
    fn ass_set_cache_limits(renderer: *mut c_void, glyphs: c_int, bitmap_mb: c_int);
    fn ass_set_storage_size(renderer: *mut c_void, w: c_int, h: c_int);
    fn ass_set_frame_size(renderer: *mut c_void, w: c_int, h: c_int);
    fn ass_set_selective_style_override_enabled(renderer: *mut c_void, bits: c_int);
    fn ass_set_font_scale(renderer: *mut c_void, scale: f64);
    fn ass_new_track(library: *mut c_void) -> *mut c_void;
    fn ass_free_track(track: *mut c_void);
    fn ass_process_codec_private(track: *mut c_void, data: *const c_char, size: c_int);
    fn ass_process_chunk(track: *mut c_void, data: *const c_char, size: c_int,
        start: c_longlong, duration: c_longlong);
    fn ass_flush_events(track: *mut c_void);
    fn ass_render_frame(renderer: *mut c_void, track: *mut c_void,
        now: c_longlong, changed: *mut c_int) -> *const AssImage;
}

// Size changes carry one bounded wake, with a monotonic receipt so an
// actor rendering an earlier size cannot publish it as the latest request.
// Physical dimensions above libass's own limits do not affect the result.
#[derive(Default)]
pub(crate) struct ViewportDemand {
    receipt: AtomicU64,
    wake_pending: AtomicBool,
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct ViewportReceipt(u64);
impl ViewportReceipt {
    pub(crate) fn raw(self)->u64 { self.0 }
    pub(crate) fn limit(self) -> Option<(u32,u32)> {
        (self.0!=0).then_some((((self.0>>16)&0xffff) as u32,(self.0&0xffff) as u32))
    }
}
impl ViewportDemand {
    pub(crate) fn receipt(&self)->ViewportReceipt { ViewportReceipt(self.receipt.load(Ordering::Acquire)) }
    pub(crate) fn current(&self,receipt:ViewportReceipt)->bool { self.receipt()==receipt }
    pub(crate) fn update(&self,width:u32,height:u32)->bool {
        if width==0||height==0{return false}
        let size=(u64::from(width.min(MAX_RENDER_WIDTH as u32))<<16)
            |u64::from(height.min(MAX_RENDER_HEIGHT as u32));
        let mut old=self.receipt.load(Ordering::Acquire);
        loop {
            if old&0xffffffff==size{return false}
            let generation=((old>>32) as u32).wrapping_add(1).max(1);
            let next=(u64::from(generation)<<32)|size;
            match self.receipt.compare_exchange_weak(old,next,Ordering::AcqRel,Ordering::Acquire){
                Ok(_)=>return !self.wake_pending.swap(true,Ordering::AcqRel),
                Err(actual)=>old=actual,
            }
        }
    }
    // Clear before reading the latest receipt: a concurrent later update
    // either appears in this sample or enqueues its own follow-up wake.
    pub(crate) fn consume_wake(&self) { self.wake_pending.store(false,Ordering::Release); }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Geometry {
    storage: (i32, i32),
    frame: (i32, i32),
}

impl Geometry {
    fn new(width: u32, height: u32, sar: f64, limit:Option<(u32,u32)>) -> Option<Self> {
        if width == 0 || height == 0 { return None; }
        let storage = (i32::try_from(width).ok()?, i32::try_from(height).ok()?);
        let sar = if sar.is_finite() && (0.125..=8.0).contains(&sar) { sar } else { 1.0 };
        // Map authored coordinates to the actual display aspect, then use
        // normalized video-relative placement. Storage size stays unsqueezed.
        let w = f64::from(width) * sar;
        let h = f64::from(height);
        // Cap both axes with a common aspect-preserving scale. The two
        // dimension bounds also imply the 4096-by-2160 area bound.
        let (max_w,max_h)=limit.filter(|&(w,h)|w>0&&h>0).map_or(
            (MAX_RENDER_WIDTH,MAX_RENDER_HEIGHT),|(w,h)|
                (f64::from(w).min(MAX_RENDER_WIDTH),f64::from(h).min(MAX_RENDER_HEIGHT)));
        let factor = (max_w / w).min(max_h / h).min(1.0);
        let frame = ((w * factor).round().clamp(1.0, max_w) as i32,
            (h * factor).round().clamp(1.0, max_h) as i32);
        Some(Self { storage, frame })
    }
}

pub(crate) struct AssRaster {
    pub width: u32,
    pub height: u32,
    pub rect: [f32; 4],
    pub rgba: Vec<u8>,
}
pub(crate) enum AssChange { Unchanged, Empty, Raster(AssRaster), Failed }

pub(crate) struct AssRenderer {
    library: NonNull<c_void>,
    renderer: NonNull<c_void>,
    track: NonNull<c_void>,
    geometry: Option<Geometry>,
    scale: f64,
    revision: Option<u64>,
    last_sample: Option<i64>,
    last_render: Option<Instant>,
    had_picture: bool,
    failed: bool,
}

/// FFmpeg's native ASS records are Matroska chunks, not Dialogue lines.
/// libass's process API returns void, so reject malformed numeric fields
/// before suppressing the user-visible plain fallback. Text may be empty,
/// explicitly transparent, or a drawing: those remain legitimate ASS.
pub(crate) fn valid_chunk(event:&str)->bool {
    if event.is_empty()||event.len()>64*1024||event.as_bytes().contains(&0){return false;}
    let mut field=event.splitn(9,',');
    let integer=|value:Option<&str>,min:i32,max:i32| {
        value.and_then(|v|v.trim().parse::<i32>().ok()).is_some_and(|v|(min..=max).contains(&v))
    };
    // libass may use ReadOrder to size its duplicate-check bitmap.
    // One million authored events far exceeds ordinary feature-length tracks.
    if !integer(field.next(),0,1_000_000) || !integer(field.next(),-1_000_000,1_000_000) {
        return false;
    }
    if !field.next().is_some_and(|style|!style.trim().is_empty()&&style.len()<=1024){return false;}
    if !field.next().is_some_and(|name|name.len()<=1024){return false;}
    for _ in 0..3 { if !integer(field.next(),0,1_000_000){return false;} }
    field.next().is_some_and(|effect|effect.len()<=1024) && field.next().is_some()
}

fn millis(seconds: f64) -> Option<i64> {
    // Avoid negative/overflowed duration arithmetic in the C renderer.
    (seconds.is_finite() && seconds.abs() <= 31_536_000.0)
        .then(|| (seconds * 1000.0).round() as i64)
}

/// Only exact, bounded container font attachments; libass copies bytes
/// into its own library. Never open a path named by a subtitle.
pub(crate) struct AssFontSink {
    library: NonNull<c_void>,
    bytes: usize,
    count: usize,
}
impl AssFontSink {
    pub(crate) fn add(&mut self, name:&str, data:&[u8]) {
        const TOTAL:usize=16*1024*1024;
        if self.count>=16 || data.len()<12 || data.len()>8*1024*1024
            || self.bytes.checked_add(data.len()).is_none_or(|n| n>TOTAL)
            || !(data.starts_with(b"\0\x01\0\0")||data.starts_with(b"OTTO")||data.starts_with(b"ttcf")) {
            return;
        }
        let safe_name = if name.len()<=128 && !name.is_empty() && !name.contains(['/', '\\','\0']) {
            std::ffi::CString::new(name).ok()
        } else { None };
        let Some(name)=safe_name.or_else(||std::ffi::CString::new(format!("embedded-font-{}",self.count)).ok()) else {return};
        unsafe { ass_add_font(self.library.as_ptr(),name.as_ptr(),data.as_ptr().cast(),data.len() as c_int); }
        self.bytes+=data.len();self.count+=1;
    }
}

impl AssRenderer {
    pub(crate) fn new(header: &[u8], fonts: impl FnOnce(&mut AssFontSink)) -> Option<Self> {
        if header.is_empty() || header.len() > MAX_HEADER || header.contains(&0) {
            return None;
        }
        unsafe {
            let library = NonNull::new(ass_library_init())?;
            // Inline script font extraction is deliberately disabled;
            // actual container attachments are bounded and admitted below.
            ass_set_extract_fonts(library.as_ptr(),0);
            fonts(&mut AssFontSink{library,bytes:0,count:0});
            let Some(renderer) = NonNull::new(ass_renderer_init(library.as_ptr())) else {
                ass_library_done(library.as_ptr());
                return None;
            };
            let Some(track) = NonNull::new(ass_new_track(library.as_ptr())) else {
                ass_renderer_done(renderer.as_ptr()); ass_library_done(library.as_ptr());
                return None;
            };
            // Fontconfig/system fonts; no network/fonts file supplied by a script.
            ass_set_fonts(renderer.as_ptr(), std::ptr::null(), c"sans-serif".as_ptr(),
                1, std::ptr::null(), 0);
            // Explicit ASS_OVERRIDE_DEFAULT (0): apply font scale to all authored
            // styles, including positioned events, without replacing script styles.
            // libass defaults may otherwise limit scaling to dialogue events.
            ass_set_selective_style_override_enabled(renderer.as_ptr(), 0);
            ass_set_cache_limits(renderer.as_ptr(), 2048, 16);
            ass_process_codec_private(track.as_ptr(), header.as_ptr().cast(), header.len() as c_int);
            Some(Self { library, renderer, track, geometry: None, scale: 1.0,
                revision: None, last_sample: None, last_render: None, had_picture: false, failed: false })
        }
    }

    /// Replace only when the admitted cue window changes. The libass event
    /// list never grows beyond the separately bounded Rust cue window.
    pub(crate) fn sync_events<'a>(&mut self, revision: u64,
        events: impl Iterator<Item=(f64, f64, &'a str)>) {
        if self.revision == Some(revision) { return; }
        unsafe { ass_flush_events(self.track.as_ptr()); }
        let mut bytes = 0usize;
        for (start, end, event) in events.take(MAX_EVENT_COUNT) {
            let Some(start) = millis(start) else { continue };
            let Some(end) = millis(end) else { continue };
            let Some(duration) = end.checked_sub(start).filter(|d| *d > 0) else {continue};
            let Some(total) = bytes.checked_add(event.len()).filter(|v| *v <= MAX_EVENTS_BYTES)
                else { break };
            if !valid_chunk(event) {
                continue;
            }
            bytes = total;
            unsafe { ass_process_chunk(self.track.as_ptr(), event.as_ptr().cast(),
                event.len() as c_int, start, duration); }
        }
        self.revision = Some(revision);
        self.last_sample = None; self.last_render=None;
        self.had_picture = false;
        self.failed = false;
    }

    /// No timer/worker is added. Sample an animated subtitle at most every
    /// 16 wall-ms even at accelerated playback; a seek, settings change or active-cue transition forces
    /// immediate projection, including on a paused video.
    pub(crate) fn render(&mut self, at: f64, viewport: (u32, u32, f64), limit:Option<(u32,u32)>, scale: f64,
        active: bool, force: bool, animated: bool) -> AssChange {
        let Some(now) = millis(at) else { return AssChange::Failed };
        if !active {
            self.last_sample = None; self.last_render=None;
            self.had_picture = false;
            self.failed = false;
            return AssChange::Empty;
        }
        let Some(geometry) = Geometry::new(viewport.0, viewport.1, viewport.2,limit) else {
            return AssChange::Failed;
        };
        let scale = if scale.is_finite() { scale.clamp(0.25, 4.0) } else { 1.0 };
        let changed_geometry = self.geometry != Some(geometry);
        let changed_scale = self.scale != scale;
        if changed_geometry {
            unsafe {
                ass_set_storage_size(self.renderer.as_ptr(), geometry.storage.0, geometry.storage.1);
                ass_set_frame_size(self.renderer.as_ptr(), geometry.frame.0, geometry.frame.1);
            }
            self.geometry = Some(geometry);
        }
        if changed_scale {
            // ASS_OVERRIDE_DEFAULT applies font scale to authored styles.
            // Relative sizes, explicit coordinates and script styling remain.
            unsafe { ass_set_font_scale(self.renderer.as_ptr(), scale); }
            self.scale = scale;
        }
        let forced = force || changed_geometry || changed_scale || self.last_sample.is_none();
        if !forced && self.failed { return AssChange::Failed; }
        if !forced && (!animated || (self.last_sample.is_some_and(|last|now>=last)
            && self.last_render.is_some_and(|last|last.elapsed()<Duration::from_millis(16)))) {
            return AssChange::Unchanged;
        }
        let mut change = 0;
        let images = unsafe { ass_render_frame(self.renderer.as_ptr(), self.track.as_ptr(), now, &mut change) };
        self.last_sample = Some(now); self.last_render=Some(Instant::now());
        if images.is_null() {
            self.had_picture = false; self.failed = false;
            return AssChange::Empty;
        }
        if change == 0 && !forced && self.had_picture { return AssChange::Unchanged; }
        match unsafe { compose(images, geometry.frame) } {
            Some(Some(raster)) => { self.had_picture = true; self.failed=false; AssChange::Raster(raster) }
            Some(None) => { self.had_picture = false; self.failed=false; AssChange::Empty }
            None => { self.had_picture = false; self.failed=true; AssChange::Failed }
        }
    }

    pub(crate) fn reset(&mut self) {
        unsafe { ass_flush_events(self.track.as_ptr()); }
        self.revision = None; self.last_sample = None; self.last_render=None; self.had_picture = false; self.failed=false;
    }
}

impl Drop for AssRenderer {
    fn drop(&mut self) {
        unsafe {
            ass_free_track(self.track.as_ptr());
            ass_renderer_done(self.renderer.as_ptr());
            ass_library_done(self.library.as_ptr());
        }
    }
}

/// A single cropped straight-alpha raster, no display-sized intermediate
/// or per-glyph RGBA allocation. libass guarantees each image's bitmap
/// through its final unpadded row and clips it to the frame.
unsafe fn compose(mut image: *const AssImage, (fw, fh): (i32, i32)) -> Option<Option<AssRaster>> {
    let original = image;
    let (mut left, mut top, mut right, mut bottom) = (fw, fh, 0, 0);
    let (mut x0, mut y0, mut x1, mut y1) = (fw, fh, 0, 0);
    let mut count = 0usize;
    let mut blend_pixels = 0usize;
    while let Some(i) = image.as_ref() {
        count += 1;
        if count > MAX_IMAGES { return None; }
        if i.w > 0 && i.h > 0 {
            if i.bitmap.is_null() || i.stride < i.w || i.dst_x < 0 || i.dst_y < 0
                || i.dst_x.checked_add(i.w)? > fw || i.dst_y.checked_add(i.h)? > fh { return None; }
            blend_pixels = blend_pixels.checked_add((i.w as usize).checked_mul(i.h as usize)?)?;
            if blend_pixels > MAX_BLEND_PIXELS { return None; }
            x0 = x0.min(i.dst_x);
            y0 = y0.min(i.dst_y);
            x1 = x1.max(i.dst_x + i.w);
            y1 = y1.max(i.dst_y + i.h);
            // libass can pad masks to SIMD tile boundaries. Only the
            // outermost visible samples and one filtering texel matter.
            let opacity = 255 - (i.color & 255);
            if opacity != 0 {
                let threshold = (127 / opacity) as u8;
                for y in 0..i.h {
                    let offset = (y as usize).checked_mul(i.stride as usize)?;
                    let mask = std::slice::from_raw_parts(i.bitmap.add(offset), i.w as usize);
                    if left <= i.dst_x && i.dst_x + i.w <= right
                        && top <= i.dst_y + y && i.dst_y + y < bottom { continue; }
                    let Some(first) = mask.iter().position(|&v| v > threshold) else { continue };
                    let last = mask.iter().rposition(|&v| v > threshold)?;
                    left = left.min(i.dst_x + first as i32);
                    right = right.max(i.dst_x + last as i32 + 1);
                    top = top.min(i.dst_y + y);
                    bottom = bottom.max(i.dst_y + y + 1);
                }
            }
        }
        image=i.next;
    }
    if right <= left || bottom <= top { return Some(None); }
    left = (left - 1).max(x0);
    top = (top - 1).max(y0);
    right = (right + 1).min(x1);
    bottom = (bottom + 1).min(y1);
    let (w,h)=((right-left) as usize,(bottom-top) as usize);
    let bytes=w.checked_mul(h)?.checked_mul(4)?;
    if bytes > MAX_RGBA_BYTES { return None; }
    let mut rgba=Vec::new();
    rgba.try_reserve_exact(bytes).ok()?;
    rgba.resize(bytes,0u8);
    image=original;
    while let Some(i)=image.as_ref() {
        if i.w>0 && i.h>0 {
            let color=i.color.to_be_bytes();
            let opacity=255-u32::from(color[3]); // ASS stores inverted alpha.
            let x = left.max(i.dst_x);
            let end = right.min(i.dst_x + i.w);
            if opacity == 0 || end <= x { image = i.next; continue; }
            for y in top.max(i.dst_y)..bottom.min(i.dst_y + i.h) {
                let offset = ((y - i.dst_y) as usize).checked_mul(i.stride as usize)?
                    .checked_add((x - i.dst_x) as usize)?;
                let mask = std::slice::from_raw_parts(i.bitmap.add(offset), (end - x) as usize);
                let start = ((y - top) as usize).checked_mul(w)?
                    .checked_add((x - left) as usize)?.checked_mul(4)?;
                let dst=rgba.get_mut(start..start.checked_add(mask.len().checked_mul(4)?)?)?;
                for (&coverage,pixel) in mask.iter().zip(dst.chunks_exact_mut(4)) {
                    let alpha=(u32::from(coverage)*opacity+127)/255;
                    if alpha==0 {continue;}
                    let da=u32::from(pixel[3])*(255-alpha);
                    let a=alpha*255+da;
                    for c in 0..3 {
                        pixel[c]=((u32::from(color[c])*alpha*255+u32::from(pixel[c])*da+a/2)/a) as u8;
                    }
                    pixel[3]=((a+127)/255) as u8;
                }
            }
        }
        image=i.next;
    }
    Some(Some(AssRaster{width:w as u32,height:h as u32,
        rect:[left as f32/fw as f32,top as f32/fh as f32,w as f32/fw as f32,h as f32/fh as f32],rgba}))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const HEADER:&str=r#"[Script Info]
ScriptType: v4.00+
PlayResX: 640
PlayResY: 360
ScaledBorderAndShadow: yes

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,sans-serif,24,&H00FFFFFF,&H00FFFFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1,0,5,10,10,10,1
Style: Larger,sans-serif,40,&H0000FF00,&H00FFFFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1,0,5,10,10,10,1

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
"#;

    const DEFAULT:&str=r"0,0,Default,,0,0,0,,{\an5\pos(320,180)}Sample";
    const LARGER:&str=r"1,0,Larger,,0,0,0,,{\an5\pos(320,180)}Sample";

    fn raster(change:AssChange)->AssRaster {
        match change {AssChange::Raster(r)=>r,_=>panic!("expected authored raster")}
    }
    fn central(r:&AssRaster) {
        assert!((r.rect[0]+r.rect[2]/2.0-0.5).abs()<0.03);
        assert!((r.rect[1]+r.rect[3]/2.0-0.5).abs()<0.05);
        assert_eq!(r.rgba.len(),r.width as usize*r.height as usize*4);
        assert!(r.rgba.chunks_exact(4).any(|p|p[3]>0));
    }

    #[test]
    fn malformed_chunk_fields_do_not_claim_authored_receipts() {
        assert!(valid_chunk(DEFAULT));assert!(valid_chunk(LARGER));
        assert!(valid_chunk(r"2,-1,Default,N,0,3,12,,{\alpha&HFF&}transparent"));
        assert!(valid_chunk(r"3,0,Default,,0,0,0,,{\p1}m 0 0 l 10 10"));
        for bad in ["garbage,0,Default,,0,0,0,,lost", "0,no,Default,,0,0,0,,lost",
            "0,0,Default,,bad,0,0,,lost","0,0,Default,,0,,0,,lost",
            "0,0,Default,,0,0,-1,,lost","-1,0,Default,,0,0,0,,lost",
            "1000001,0,Default,,0,0,0,,lost","2147483648,0,Default,,0,0,0,,lost","0,2147483648,Default,,0,0,0,,lost",
            "0,0,,,0,0,0,,lost","0,0,Default,,0,0,0,", "Dialogue: 0,0,Default,,0,0,0,,lost"] {
            assert!(!valid_chunk(bad),"{bad}");
        }
    }

    #[test]
    fn authored_default_and_relative_style_scale_at_same_paused_timestamp() {
        let mut ass=AssRenderer::new(HEADER.as_bytes(),|_|{}).expect("native libass");
        ass.sync_events(1,[(0.,2.,DEFAULT),(2.,4.,LARGER)].into_iter());
        let viewport=(640,360,1.);
        let default=raster(ass.render(1.,viewport,None,1.,true,true,false));
        let scaled=raster(ass.render(1.,viewport,None,1.5,true,false,false));
        central(&default);central(&scaled);
        assert!(scaled.width>default.width*13/10 && scaled.height>default.height*12/10);
        assert!(matches!(ass.render(1.,viewport,None,1.5,true,false,false),AssChange::Unchanged));
        let larger=raster(ass.render(3.,viewport,None,1.,true,true,false));
        let larger_scaled=raster(ass.render(3.,viewport,None,1.5,true,false,false));
        central(&larger);central(&larger_scaled);
        assert!(larger.width>default.width*14/10);
        assert!(larger_scaled.width>scaled.width*14/10);
        assert!(larger_scaled.width>larger.width*13/10);
        assert!(larger.rgba.chunks_exact(4).any(|p|p[1]>200&&p[0]<30&&p[2]<30&&p[3]>200));
        assert!(matches!(ass.render(5.,viewport,None,1.5,false,true,false),AssChange::Empty));
        // Re-enable same paused position with the retained authored event window.
        assert!(matches!(ass.render(3.,viewport,None,1.5,true,true,false),AssChange::Raster(_)));
        ass.reset();
        ass.sync_events(2,[(0.,2.,DEFAULT)].into_iter());
        assert!(matches!(ass.render(3.,viewport,None,1.,true,true,false),AssChange::Empty));
    }

    #[test]
    fn bounds_and_straight_alpha_respect_clipped_unpadded_rows() {
        assert!(AssRenderer::new(&vec![b'x';MAX_HEADER+1],|_|{}).is_none());
        assert!(Geometry::new(0,360,1.,None).is_none());
        let g=Geometry::new(720,480,1.5,None).unwrap();
        assert_eq!(g.storage,(720,480));assert_eq!(g.frame,(1080,480));
        let hi=Geometry::new(7680,4320,1.,None).unwrap();
        assert!(hi.frame.0<=4096&&hi.frame.1<=2160);
        assert_eq!(hi.storage,(7680,4320));assert_eq!(hi.frame,(3840,2160));
        let portrait=Geometry::new(4320,7680,1.,None).unwrap();
        assert_eq!(portrait.storage,(4320,7680));assert_eq!(portrait.frame,(1215,2160));
        let wide=Geometry::new(7680,2160,2.,None).unwrap();
        assert_eq!(wide.storage,(7680,2160));assert_eq!(wide.frame,(4096,576));
        let narrow=Geometry::new(1,1_000_000,0.125,None).unwrap();
        assert_eq!(narrow.storage,(1,1_000_000));assert_eq!(narrow.frame,(1,2160));
        assert_eq!(Geometry::new(640,360,1.,None).unwrap().frame,(640,360));
        let mask=[255u8,0,17,128,255]; // stride=3, last row has only w=2 bytes.
        let image=AssImage{w:2,h:2,stride:3,bitmap:mask.as_ptr(),color:0xff000000,
            dst_x:1,dst_y:2,next:std::ptr::null(),image_type:0};
        let r=unsafe{compose(&image,(10,10))}.unwrap().unwrap();
        assert_eq!((r.width,r.height),(2,2));
        assert_eq!(r.rgba,[255,0,0,255,0,0,0,0,255,0,0,128,255,0,0,255]);
        let bad=AssImage{dst_x:-1,..image};
        assert!(unsafe{compose(&bad,(10,10))}.is_none());
    }
    #[test]
    fn padded_masks_keep_filtered_edges_and_exact_blended_alpha() {
        // Two 32×16 tiles with stride padding and a short final row.
        let mut mask = [0u8; 35 * 15 + 32];
        mask[35 * 8 + 14..35 * 8 + 17].copy_from_slice(&[127, 128, 255]);
        let blue = AssImage { w:32, h:16, stride:35, bitmap:mask.as_ptr(), color:0x0000fffe,
            dst_x:8, dst_y:4, next:std::ptr::null(), image_type:0 };
        let faint = unsafe { compose(&blue, (64, 32)) }.unwrap().unwrap();
        assert_eq!((faint.width, faint.height), (4, 3));
        assert_eq!(&faint.rgba[20..28], &[0,0,255,1, 0,0,255,1]);
        let red = AssImage { color:0xff000000, next:&blue, ..blue };
        let raster = unsafe { compose(&red, (64, 32)) }.unwrap().unwrap();
        assert_eq!(raster.rect, [21./64., 11./32., 5./64., 3./32.]);
        let mut expected = [0u8; 5 * 3 * 4];
        expected[24..36].copy_from_slice(&[255,0,0,127, 253,0,2,128, 254,0,1,255]);
        assert_eq!(raster.rgba, expected);
        let invisible = AssImage { color:0xffffffff, ..blue };
        assert!(unsafe { compose(&invisible, (64, 32)) }.unwrap().is_none());
    }

    #[test]
    fn fitted_physical_viewport_limits_native_ass_crop_without_changing_storage(){
        let mut ass=AssRenderer::new(HEADER.as_bytes(),|_|{}).unwrap();
        ass.sync_events(1,[(0.,2.,DEFAULT),(2.,4.,LARGER)].into_iter());
        let source=(3840,2160,1.);
        let full=raster(ass.render(1.,source,None,1.,true,true,false));
        let small=raster(ass.render(1.,source,Some((640,360)),1.,true,false,false));
        central(&full);central(&small);
        assert_eq!(ass.geometry.unwrap().storage,(3840,2160));
        assert_eq!(ass.geometry.unwrap().frame,(640,360));
        assert!(small.rgba.len()*20<full.rgba.len(),"{} vs {}",small.rgba.len(),full.rgba.len());
        for i in 0..4 {assert!((small.rect[i]-full.rect[i]).abs()<0.012);}
        assert!(matches!(ass.render(1.,source,Some((640,360)),1.,true,false,false),AssChange::Unchanged));
        // Upsizing re-renders the same paused cue, bounded by source.
        let middle=raster(ass.render(1.,source,Some((1280,721)),1.,true,false,false));
        assert_eq!(ass.geometry.unwrap().frame,(1280,720));
        assert!(middle.rgba.len()>small.rgba.len()*3);
        let no_upscale=raster(ass.render(1.,source,Some((7680,4320)),1.,true,false,false));
        assert_eq!(no_upscale.rgba,full.rgba);
        // Non-square pixels, odd bounds, portrait aspect and font scaling
        // preserve authored position while storage stays source-original.
        let anamorphic=(1440,1080,4./3.);
        let a=raster(ass.render(3.,anamorphic,Some((641,359)),1.,true,true,false));
        let b=raster(ass.render(3.,anamorphic,Some((641,359)),1.5,true,false,false));
        central(&a);central(&b);
        assert_eq!(ass.geometry.unwrap().storage,(1440,1080));
        assert_eq!(ass.geometry.unwrap().frame,(638,359));
        assert!(b.width>a.width*13/10&&b.height>a.height*12/10);
        assert!(b.rgba.chunks_exact(4).any(|p|p[1]>200&&p[0]<30&&p[2]<30&&p[3]>200));
        assert_eq!(Geometry::new(2160,3840,1.,Some((640,359))).unwrap().frame,(202,359));
        assert_eq!(Geometry::new(320,180,1.,Some((640,360))).unwrap().frame,(320,180));
        eprintln!("ASS_VIEWPORT_CROPS full={}x{} {}B small={}x{} {}B middle={}x{} {}B",
            full.width,full.height,full.rgba.len(),small.width,small.height,small.rgba.len(),
            middle.width,middle.height,middle.rgba.len());
    }

    #[test]
    fn viewport_resize_wake_coalesces_and_rejects_superseded_receipts(){
        let demand=ViewportDemand::default();
        assert!(demand.receipt().limit().is_none());
        assert!(!demand.update(0,360));
        assert!(demand.update(640,360));
        let first=demand.receipt();assert_eq!(first.limit(),Some((640,360)));
        assert!(!demand.update(800,450)); // same pending wake owns latest
        let second=demand.receipt();
        assert!(!demand.current(first));assert_eq!(second.limit(),Some((800,450)));
        demand.consume_wake();
        assert!(!demand.update(800,450));
        assert!(demand.update(640,360));
        let third=demand.receipt();
        assert_eq!(third.limit(),first.limit());assert_ne!(third,first);
        assert!(!demand.current(second)&&demand.current(third));
        demand.consume_wake();
        assert!(demand.update(8192,4320));
        assert_eq!(demand.receipt().limit(),Some((4096,2160)));
        assert!(!demand.update(8200,4500));
    }
}
