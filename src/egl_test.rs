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
            Ok(Textures(t))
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
pub struct Textures(pub [u32; 2]);
impl Textures {
    pub fn verify(&self, w: u32, h: u32) -> bool {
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
