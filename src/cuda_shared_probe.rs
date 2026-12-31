//! Standalone decoder QA only. Borrow a single linear CUDA allocation for
//! synchronous EGL readback. Never reinterpret a CUarray or a CUDA IPC token.
use super::*;
use crate::{cuda_gl::CudaGl, native::CudaPlanes};
use std::ffi::{c_char, CStr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr::null_mut;

extern "C" {
    fn dlsym(lib: Ptr, symbol: *const c_char) -> Ptr;
    fn getpagesize() -> i32;
    fn eglQueryString(display: Ptr, name: i32) -> *const c_char;
    fn glGetTexLevelParameteriv(target: u32, level: i32, name: u32, value: *mut i32);
    fn glFinish();
    fn glGetStringi(name: u32, index: u32) -> *const c_char;
    fn glGetIntegerv(name: u32, data: *mut i32);
    fn glTexParameteri(target: u32, name: u32, value: i32);
}

#[derive(Debug, PartialEq)]
struct Layout {
    length: usize,
    offset: i32,
}

// cuMemGetHandleForAddressRange requires page-aligned start and size.
// Round within the allocation only. The import must cover whole pitched rows.
fn layout(
    base: u64,
    size: usize,
    page: usize,
    y: u64,
    uv: u64,
    pitch: [usize; 2],
    width: u32,
    height: u32,
    ten: bool,
) -> Option<Layout> {
    if !page.is_power_of_two()
        || base == 0
        || base != y
        || base % page as u64 != 0
        || width == 0
        || height == 0
        || width > i32::MAX as u32
        || height > i32::MAX as u32
    {
        return None;
    }
    let bytes = if ten { 2 } else { 1 };
    let row = [
        width as usize * bytes,
        width.div_ceil(2) as usize * 2 * bytes,
    ];
    let offset = usize::try_from(uv.checked_sub(base)?).ok()?;
    if pitch
        .iter()
        .enumerate()
        .any(|(i, &p)| p < row[i] || p > i32::MAX as usize || p % (bytes * (i + 1)) != 0)
        || offset < pitch[0].checked_mul(height as usize)?
        || offset % (2 * bytes) != 0
    {
        return None;
    }
    let end = offset.checked_add(pitch[1].checked_mul(height.div_ceil(2) as usize)?)?;
    let length = end.checked_add(page - 1)? & !(page - 1);
    base.checked_add(length as u64)?;
    if length > size {
        return None;
    }
    Some(Layout {
        length,
        offset: i32::try_from(offset).ok()?,
    })
}

fn export(api: &CudaGl, p: &CudaPlanes<'_>) -> Result<(OwnedFd, Layout), String> {
    api.with_decoder_context(p, |lib| unsafe {
        macro_rules! function {
            ($name:literal, $ty:ty) => {{
                let addr = dlsym(lib, concat!($name, "\0").as_ptr().cast());
                if addr.is_null() {
                    return Err(format!("missing {}", $name));
                }
                std::mem::transmute::<Ptr, $ty>(addr)
            }};
        }
        let device = function!("cuCtxGetDevice", unsafe extern "C" fn(*mut i32) -> i32);
        let gl = function!(
            "cuGLGetDevices_v2",
            unsafe extern "C" fn(*mut u32, *mut i32, u32, u32) -> i32
        );
        let attr = function!(
            "cuDeviceGetAttribute",
            unsafe extern "C" fn(*mut i32, i32, i32) -> i32
        );
        let range = function!(
            "cuMemGetAddressRange_v2",
            unsafe extern "C" fn(*mut u64, *mut usize, u64) -> i32
        );
        let sync = function!("cuCtxSynchronize", unsafe extern "C" fn() -> i32);
        let handle = function!(
            "cuMemGetHandleForAddressRange",
            unsafe extern "C" fn(Ptr, u64, usize, u32, u64) -> i32
        );
        let (mut dev, mut count, mut devices, mut supported) = (-1, 0, [-1; 2], 0);
        if device(&mut dev) != 0
            || gl(&mut count, devices.as_mut_ptr(), 2, 1) != 0
            || count != 1
            || devices[0] != dev
        {
            return Err("CUDA and current OpenGL device do not uniquely match".into());
        }
        // CU_DEVICE_ATTRIBUTE_DMA_BUF_SUPPORTED
        if attr(&mut supported, 124, dev) != 0 || supported != 1 {
            return Err("CUDA DMA-BUF export unsupported".into());
        }
        let (mut base, mut size) = (0, 0);
        if range(&mut base, &mut size, p.y) != 0 {
            return Err("decoder allocation range unavailable".into());
        }
        let shape = layout(
            base,
            size,
            getpagesize() as usize,
            p.y,
            p.uv,
            [p.y_pitch, p.uv_pitch],
            p.width,
            p.height,
            p.ten_bit,
        )
        .ok_or("decoder planes outside a single page-exportable allocation")?;
        if sync() != 0 {
            return Err("decoder synchronization failed".into());
        }
        let mut fd: i32 = -1;
        // CU_MEM_RANGE_HANDLE_TYPE_DMA_BUF_FD, default mapping.
        let rc = handle((&mut fd as *mut i32).cast(), base, shape.length, 1, 0);
        if rc != 0 || fd < 0 {
            return Err(format!("CUDA range export failed {rc}"));
        }
        Ok((OwnedFd::from_raw_fd(fd), shape))
    })
}

macro_rules! proc {
    ($name:literal, $ty:ty) => {{
        let addr = eglGetProcAddress(concat!($name, "\0").as_ptr().cast());
        if addr.is_null() {
            return Err(format!("missing {}", $name));
        }
        std::mem::transmute::<Ptr, $ty>(addr)
    }};
}

enum Attach {
    Storage(unsafe extern "C" fn(u32, Ptr, *const i32)),
    Image(unsafe extern "C" fn(u32, Ptr)),
}
impl Attach {
    unsafe fn current() -> Result<Self, String> {
        let mut count = 0;
        glGetIntegerv(0x821d, &mut count);
        if !(1..=16384).contains(&count) {
            return Err("GL extension query failed".into());
        }
        let has = |name: &[u8]| {
            (0..count as u32).any(|i| {
                let raw = glGetStringi(0x1f03, i);
                !raw.is_null() && CStr::from_ptr(raw).to_bytes() == name
            })
        };
        if has(b"GL_EXT_EGL_image_storage") {
            Ok(Self::Storage(proc!(
                "glEGLImageTargetTexStorageEXT",
                unsafe extern "C" fn(u32, Ptr, *const i32)
            )))
        } else if has(b"GL_OES_EGL_image") {
            Ok(Self::Image(proc!(
                "glEGLImageTargetTexture2DOES",
                unsafe extern "C" fn(u32, Ptr)
            )))
        } else {
            Err("no EGL image texture extension".into())
        }
    }
    unsafe fn bind(&self, texture: u32, image: Ptr) {
        glBindTexture(0x0de1, texture);
        match self {
            Self::Storage(f) => f(0x0de1, image, std::ptr::null()),
            Self::Image(f) => f(0x0de1, image),
        }
        // A single-level 2D sibling must be complete for linear sampling.
        for (key, value) in [
            (0x2801, 0x2601),
            (0x2800, 0x2601),
            (0x2802, 0x812f),
            (0x2803, 0x812f),
        ] {
            glTexParameteri(0x0de1, key, value);
        }
    }
}

impl Egl {
    pub fn compare_shared(
        &self,
        api: &CudaGl,
        p: &CudaPlanes<'_>,
        frame: &Video,
        scratch: &mut Vec<u8>,
    ) -> Result<(), String> {
        // Never allocate a destination texture store. The two names refer
        // only to imported views and are deleted before releasing the FD.
        let (fd, shape) = export(api, p)?;
        unsafe {
            let ext = eglQueryString(self.d, 0x3055);
            if ext.is_null() {
                return Err("missing EGL extensions".into());
            }
            let ext = CStr::from_ptr(ext).to_string_lossy();
            for name in [
                "EGL_KHR_image_base",
                "EGL_EXT_image_dma_buf_import",
                "EGL_EXT_image_dma_buf_import_modifiers",
            ] {
                if !ext.split_ascii_whitespace().any(|s| s == name) {
                    return Err(format!("missing {name}"));
                }
            }
            let query = proc!(
                "eglQueryDmaBufModifiersEXT",
                unsafe extern "C" fn(Ptr, i32, i32, *mut u64, *mut u32, *mut i32) -> u32
            );
            let create = proc!(
                "eglCreateImageKHR",
                unsafe extern "C" fn(Ptr, Ptr, u32, Ptr, *const i32) -> Ptr
            );
            let destroy = proc!("eglDestroyImageKHR", unsafe extern "C" fn(Ptr, Ptr) -> u32);
            let attach = Attach::current()?;
            let mut textures = Textures([0; 2], p.width, p.height, p.ten_bit);
            glGenTextures(2, textures.0.as_mut_ptr());
            if textures.0.contains(&0) || glGetError() != 0 {
                return Err("GL names unavailable".into());
            }
            for i in 0..2 {
                let code = match (i, p.ten_bit) {
                    (0, false) => *b"R8  ",
                    (0, true) => *b"R16 ",
                    (_, false) => *b"GR88",
                    (_, true) => *b"GR32",
                };
                let format = i32::from_le_bytes(code);
                let (mut mods, mut external, mut n) = ([u64::MAX; 64], [1u32; 64], 0);
                if query(
                    self.d,
                    format,
                    64,
                    mods.as_mut_ptr(),
                    external.as_mut_ptr(),
                    &mut n,
                ) == 0
                    || !(1..=64).contains(&n)
                    || !(0..n as usize).any(|j| mods[j] == 0 && external[j] == 0)
                {
                    return Err(format!("no linear 2D import for plane {i}"));
                }
                let (w, h, offset, pitch) = if i == 0 {
                    (p.width, p.height, 0, p.y_pitch)
                } else {
                    (
                        p.width.div_ceil(2),
                        p.height.div_ceil(2),
                        shape.offset,
                        p.uv_pitch,
                    )
                };
                let attrs = [
                    0x3057,
                    w as i32,
                    0x3056,
                    h as i32,
                    0x3271,
                    format,
                    0x3272,
                    fd.as_raw_fd(),
                    0x3273,
                    offset,
                    0x3274,
                    pitch as i32,
                    0x3443,
                    0,
                    0x3444,
                    0,
                    0x3038,
                ];
                let image = create(self.d, null_mut(), 0x3270, null_mut(), attrs.as_ptr());
                if image.is_null() {
                    return Err(format!("EGL import rejected plane {i}"));
                }
                attach.bind(textures.0[i], image);
                let destroyed = destroy(self.d, image);
                let (mut width, mut height) = (0, 0);
                glGetTexLevelParameteriv(0x0de1, 0, 0x1000, &mut width);
                glGetTexLevelParameteriv(0x0de1, 0, 0x1001, &mut height);
                if destroyed == 0 || glGetError() != 0 || (width, height) != (w as i32, h as i32) {
                    return Err(format!("invalid imported texture {i}"));
                }
            }
            let result = textures.compare(frame, scratch);
            glFinish();
            result
        }
    }
}

#[test]
fn export_requires_one_aligned_owned_range() {
    let base = 0x10000;
    for ten in [false, true] {
        let pitch = if ten { 1280 } else { 640 };
        let y_size = pitch * 358;
        let uv = base + y_size as u64;
        let len = (y_size + pitch * 179 + 4095) & !4095;
        let check = |size, page, y, uv, stride| {
            layout(base, size, page, y, uv, [stride, stride], 638, 358, ten)
        };
        assert_eq!(
            check(len, 4096, base, uv, pitch),
            Some(Layout {
                length: len,
                offset: y_size as i32
            })
        );
        assert!(check(len - 1, 4096, base, uv, pitch).is_none());
        assert!(check(len, 4096, base, uv - 1, pitch).is_none());
        assert!(check(len, 4096, base + 1, uv, pitch).is_none());
        assert!(check(len, 4096, base, uv, 1).is_none());
        assert!(check(len, 0, base, uv, pitch).is_none());
        assert!(check(len, 4096, base, u64::MAX, pitch).is_none());
    }
}

#[cfg(test)]
pub(super) fn verify_siblings(
    egl: &Egl,
    source: &Textures,
    frame: &Video,
    scratch: &mut Vec<u8>,
) -> Result<(), String> {
    // A software EGL image exercises the same attachment and lifetime,
    // independently of the driver's ability to export a CUDA allocation.
    unsafe {
        let attach = Attach::current()?;
        let create = proc!(
            "eglCreateImageKHR",
            unsafe extern "C" fn(Ptr, Ptr, u32, Ptr, *const i32) -> Ptr
        );
        let destroy = proc!("eglDestroyImageKHR", unsafe extern "C" fn(Ptr, Ptr) -> u32);
        let mut views = Textures([0; 2], source.1, source.2, source.3);
        glGenTextures(2, views.0.as_mut_ptr());
        for (name, texture) in source.0.into_iter().zip(views.0) {
            let image = create(
                egl.d,
                egl.c,
                0x30b1,
                name as usize as Ptr,
                [0x30d2, 1, 0x3038].as_ptr(),
            );
            if image.is_null() {
                return Err("EGL texture sibling creation failed".into());
            }
            attach.bind(texture, image);
            if destroy(egl.d, image) == 0 || glGetError() != 0 {
                return Err("EGL sibling bind failed".into());
            }
        }
        views.compare(frame, scratch)
    }
}
