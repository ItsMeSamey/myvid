#[path = "cuda_shared_probe.rs"]
mod shared;
use ffmpeg_next::{format::Pixel, frame::Video};
use std::ffi::c_void;
type Ptr = *mut c_void;
#[link(name = "EGL")]
extern "C" {
    fn eglGetProcAddress(name: *const i8) -> Ptr;
    fn eglInitialize(d: Ptr, major: *mut i32, minor: *mut i32) -> u32;
    fn eglBindAPI(api: u32) -> u32;
    fn eglChooseConfig(
        d: Ptr,
        attrs: *const i32,
        config: *mut Ptr,
        size: i32,
        count: *mut i32,
    ) -> u32;
    fn eglCreateContext(d: Ptr, c: Ptr, share: Ptr, attrs: *const i32) -> Ptr;
    fn eglMakeCurrent(d: Ptr, draw: Ptr, read: Ptr, ctx: Ptr) -> u32;
    fn eglDestroyContext(d: Ptr, ctx: Ptr) -> u32;
    fn eglTerminate(d: Ptr) -> u32;
}
#[link(name = "GL")]
extern "C" {
    fn glGenTextures(n: i32, t: *mut u32);
    fn glBindTexture(target: u32, t: u32);
    fn glTexImage2D(
        target: u32,
        level: i32,
        internal: i32,
        w: i32,
        h: i32,
        border: i32,
        format: u32,
        ty: u32,
        data: Ptr,
    );
    fn glDeleteTextures(n: i32, t: *const u32);
    fn glGetTexImage(target: u32, level: i32, format: u32, ty: u32, data: Ptr);
    fn glPixelStorei(name: u32, value: i32);
    fn glGetError() -> u32;
}
pub struct Egl {
    d: Ptr,
    c: Ptr,
}
impl Egl {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let q = eglGetProcAddress(c"eglQueryDevicesEXT".as_ptr());
            let g = eglGetProcAddress(c"eglGetPlatformDisplayEXT".as_ptr());
            if q.is_null() || g.is_null() {
                return Err("EGL device extensions missing".into());
            }
            let query: unsafe extern "C" fn(i32, *mut Ptr, *mut i32) -> u32 =
                std::mem::transmute(q);
            let display: unsafe extern "C" fn(u32, Ptr, *const i32) -> Ptr = std::mem::transmute(g);
            let mut devices = [std::ptr::null_mut(); 16];
            let mut n = 0;
            query(16, devices.as_mut_ptr(), &mut n);
            for dev in devices.into_iter().take(n as usize) {
                let d = display(0x313F, dev, std::ptr::null());
                if d.is_null() || eglInitialize(d, std::ptr::null_mut(), std::ptr::null_mut()) == 0
                {
                    continue;
                }
                eglBindAPI(0x30A2);
                let mut config = std::ptr::null_mut();
                let mut count = 0;
                let attrs = [0x3040, 8, 0x3033, 1, 0x3038];
                eglChooseConfig(d, attrs.as_ptr(), &mut config, 1, &mut count);
                let c = eglCreateContext(
                    d,
                    config,
                    std::ptr::null_mut(),
                    [0x3098, 3, 0x30FB, 3, 0x3038].as_ptr(),
                );
                if !c.is_null()
                    && eglMakeCurrent(d, std::ptr::null_mut(), std::ptr::null_mut(), c) != 0
                {
                    return Ok(Self { d, c });
                }
                if !c.is_null() {
                    eglDestroyContext(d, c);
                }
                eglTerminate(d);
            }
            Err("No EGL OpenGL device context".into())
        }
    }
    pub fn textures(&self, w: u32, h: u32, ten: bool) -> Result<Textures, String> {
        unsafe {
            let mut t = [0; 2];
            glGenTextures(2, t.as_mut_ptr());
            for i in 0..2 {
                glBindTexture(0x0DE1, t[i]);
                let (width, height, format, internal) = if i == 0 {
                    (w, h, 0x1903, if ten { 0x822A } else { 0x8229 })
                } else {
                    (
                        w.div_ceil(2),
                        h.div_ceil(2),
                        0x8227,
                        if ten { 0x822C } else { 0x822B },
                    )
                };
                glTexImage2D(
                    0x0DE1,
                    0,
                    internal,
                    width as i32,
                    height as i32,
                    0,
                    format,
                    if ten { 0x1403 } else { 0x1401 },
                    std::ptr::null_mut(),
                );
            }
            if glGetError() != 0 {
                glDeleteTextures(2, t.as_ptr());
                return Err("GL texture allocation failed".into());
            }
            Ok(Textures(t, w, h, ten))
        }
    }
}
impl Drop for Egl {
    fn drop(&mut self) {
        unsafe {
            eglMakeCurrent(
                self.d,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            eglDestroyContext(self.d, self.c);
            eglTerminate(self.d);
        }
    }
}
pub struct Textures(pub [u32; 2], u32, u32, bool);
impl Textures {
    pub fn matches(&self, w: u32, h: u32, ten: bool) -> bool {
        (self.1, self.2, self.3) == (w, h, ten)
    }

    // Synchronous QA only. Compare the GL copy against a direct FFmpeg
    // download of the same surface, excluding decoder pitch padding.
    pub fn compare(&self, frame: &Video, scratch: &mut Vec<u8>) -> Result<(), String> {
        let Self(ids, w, h, ten) = *self;
        let (pixel, ty, bytes) = if ten {
            (Pixel::P010LE, 0x1403, 2)
        } else {
            (Pixel::NV12, 0x1401, 1)
        };
        if frame.format() != pixel || (frame.width(), frame.height()) != (w, h) {
            return Err("unexpected reference format or dimensions".into());
        }
        for (i, id) in ids.into_iter().enumerate() {
            let (samples, rows, format) = if i == 0 {
                (w, h, 0x1903)
            } else {
                (2 * w.div_ceil(2), h.div_ceil(2), 0x8227)
            };
            let row = samples as usize * bytes;
            // Shared views are ephemeral. Keep CPU readback storage with the
            // caller across frames and compare only this plane's valid span.
            let len = row.checked_mul(rows as usize).ok_or("plane too large")?;
            if scratch.len() < len {
                scratch.try_reserve_exact(len - scratch.len()).map_err(|_| "plane too large")?;
                scratch.resize(len, 0);
            }
            let gl = &mut scratch[..len];
            unsafe {
                let f = &*frame.as_ptr();
                if f.data[i].is_null() || f.linesize[i] <= 0 || (f.linesize[i] as usize) < row {
                    return Err("invalid reference pitch".into());
                }
                // Private context, freshly allocated textures, no pack PBO.
                glPixelStorei(0x0D05, 1);
                glBindTexture(0x0DE1, id);
                glGetTexImage(0x0DE1, 0, format, ty, gl.as_mut_ptr().cast());
                if glGetError() != 0 {
                    return Err("GL readback failed".into());
                }
            }
            let data = frame.data(i);
            for (y, actual) in gl.chunks_exact(row).enumerate() {
                let start = y * frame.stride(i);
                if data.get(start..start + row) != Some(actual) {
                    return Err(format!("plane {i} row {y} differs"));
                }
            }
        }
        Ok(())
    }

    pub fn verify(&self) -> bool {
        let Self(_, w, h, _) = *self;
        unsafe {
            let mut pixels = vec![0u8; w.div_ceil(4) as usize * 4 * h as usize];
            glBindTexture(0x0DE1, self.0[0]);
            glGetTexImage(0x0DE1, 0, 0x1903, 0x1401, pixels.as_mut_ptr().cast());
            glGetError() == 0 && pixels.iter().any(|&p| p > 100) && pixels.iter().any(|&p| p < 60)
        }
    }
}
impl Drop for Textures {
    fn drop(&mut self) {
        unsafe {
            glDeleteTextures(2, self.0.as_ptr());
        }
    }
}

#[test]
#[ignore = "requires a private EGL OpenGL device context"]
fn exact_readback_detects_luma_and_chroma_errors() {
    let egl = Egl::new().unwrap();
    let mut scratch = Vec::new();
    let mut peak = 0;
    for (w, h, ten) in [(66, 38, false), (3840, 2160, false), (3840, 2160, true), (66, 38, true)] {
        let textures = egl.textures(w, h, ten).unwrap();
        assert!(!textures.matches(w, h, !ten));
        assert!(!textures.matches(w + 2, h, ten));
        let mut frame = Video::new(if ten { Pixel::P010LE } else { Pixel::NV12 }, w, h);
        let bytes = if ten { 2 } else { 1 };
        for i in 0..2 {
            let pitch = frame.stride(i);
            if w == 66 {
                assert!(pitch > w as usize * bytes);
            }
            for (n, sample) in frame.data_mut(i).chunks_exact_mut(bytes).enumerate() {
                let value = (n * 13 + i * 37) as u16;
                if ten {
                    sample.copy_from_slice(&(value << 6).to_le_bytes());
                } else {
                    sample[0] = value as u8;
                }
            }
            unsafe {
                glPixelStorei(0x0CF5, 1);
                glPixelStorei(0x0CF2, (pitch / (bytes * (i + 1))) as i32);
                glBindTexture(0x0DE1, textures.0[i]);
                glTexImage2D(
                    0x0DE1, 0,
                    [[0x8229, 0x822B], [0x822A, 0x822C]][ten as usize][i],
                    (w >> i) as i32, (h >> i) as i32, 0,
                    [0x1903, 0x8227][i], if ten { 0x1403 } else { 0x1401 },
                    frame.data_mut(i).as_mut_ptr().cast(),
                );
                assert_eq!(glGetError(), 0);
            }
        }
        textures.compare(&frame, &mut scratch).unwrap();
        peak = peak.max(w as usize * h as usize * bytes);
        assert_eq!(scratch.len(), peak);
        let calls = crate::test_alloc::measure(|| {
            for _ in 0..16 {
                textures.compare(&frame, &mut scratch).unwrap();
            }
        });
        assert_eq!(calls, [0; 3], "steady readbacks must reuse the plane buffer");
        if std::env::var_os("MYVID_TEST_EGL_SIBLINGS").is_some() {
            shared::verify_siblings(&egl, &textures, &frame, &mut scratch).unwrap();
        }
        for i in 0..2 {
            let row = (h as usize >> i) - 1;
            let offset = row * frame.stride(i) + (w as usize - 1) * bytes;
            let mask = if ten { 64 } else { 1 };
            frame.data_mut(i)[offset] ^= mask;
            assert_eq!(
                textures.compare(&frame, &mut scratch).unwrap_err(),
                format!("plane {i} row {row} differs")
            );
            frame.data_mut(i)[offset] ^= mask;
            textures.compare(&frame, &mut scratch).unwrap();
        }
    }
}
