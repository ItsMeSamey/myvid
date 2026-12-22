//! Optional EGL import of the exact FFmpeg VA surface, with one fenced owner.
use ffmpeg::ffi::*;
use ffmpeg_next as ffmpeg;
use std::ffi::{c_char, c_void, CStr};
use std::ptr::null_mut;

type Ptr = *mut c_void;
const NONE: i32 = 0x3038;
const GL_TEXTURE_2D: u32 = 0x0de1;
const DRM_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
const WAIT_OK: i32 = 0x30f6;
const WAIT_TIMEOUT: i32 = 0x30f5;
const R8: u32 = u32::from_le_bytes(*b"R8  ");
const GR88: u32 = u32::from_le_bytes(*b"GR88");
const R16: u32 = u32::from_le_bytes(*b"R16 ");
const GR1616: u32 = u32::from_le_bytes(*b"GR32");

#[link(name = "dl")]
extern "C" {
    fn dlopen(name: *const c_char, flags: i32) -> Ptr;
    fn dlsym(handle: Ptr, name: *const c_char) -> Ptr;
    fn dlclose(handle: Ptr) -> i32;
}
#[link(name = "GL")]
extern "C" {
    fn glBindTexture(target: u32, texture: u32);
    fn glGetIntegerv(name: u32, value: *mut i32);
    fn glGetError() -> u32;
    fn glFlush();
    fn glFinish();
}

struct Library(Ptr);
impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            dlclose(self.0);
        }
    }
}

struct Egl {
    _lib: Library,
    display: Ptr,
    context: Ptr,
    current_display: unsafe extern "C" fn() -> Ptr,
    current_context: unsafe extern "C" fn() -> Ptr,
    modifiers: unsafe extern "C" fn(Ptr, i32, i32, *mut u64, *mut u32, *mut i32) -> u32,
    create_image: unsafe extern "C" fn(Ptr, Ptr, u32, Ptr, *const i32) -> Ptr,
    destroy_image: unsafe extern "C" fn(Ptr, Ptr) -> u32,
    image_texture: unsafe extern "C" fn(u32, Ptr),
    create_fence: unsafe extern "C" fn(Ptr, u32, *const i32) -> Ptr,
    destroy_fence: unsafe extern "C" fn(Ptr, Ptr) -> u32,
    wait_fence: unsafe extern "C" fn(Ptr, Ptr, i32, u64) -> i32,
}
impl Egl {
    fn probe() -> Option<Self> {
        unsafe {
            let lib = Library(dlopen(c"libEGL.so.1".as_ptr(), 2));
            if lib.0.is_null() {
                std::mem::forget(lib);
                return None;
            }
            macro_rules! symbol {
                ($name:literal, $kind:ty) => {{
                    let raw = dlsym(lib.0, concat!($name, "\0").as_ptr().cast());
                    if raw.is_null() {
                        return None;
                    }
                    std::mem::transmute::<Ptr, $kind>(raw)
                }};
            }
            let current_display = symbol!("eglGetCurrentDisplay", unsafe extern "C" fn() -> Ptr);
            let current_context = symbol!("eglGetCurrentContext", unsafe extern "C" fn() -> Ptr);
            let query = symbol!(
                "eglQueryString",
                unsafe extern "C" fn(Ptr, i32) -> *const c_char
            );
            let proc = symbol!(
                "eglGetProcAddress",
                unsafe extern "C" fn(*const c_char) -> Ptr
            );
            let display = current_display();
            let context = current_context();
            if display.is_null() || context.is_null() {
                return None;
            }
            let extensions = query(display, 0x3055);
            if extensions.is_null() {
                return None;
            }
            let extensions = CStr::from_ptr(extensions).to_str().ok()?;
            for wanted in [
                "EGL_KHR_image_base",
                "EGL_EXT_image_dma_buf_import",
                "EGL_EXT_image_dma_buf_import_modifiers",
                "EGL_KHR_fence_sync",
            ] {
                if !extensions
                    .split_ascii_whitespace()
                    .any(|value| value == wanted)
                {
                    return None;
                }
            }
            macro_rules! extension {
                ($name:literal, $kind:ty) => {{
                    let raw = proc(concat!($name, "\0").as_ptr().cast());
                    if raw.is_null() {
                        return None;
                    }
                    std::mem::transmute::<Ptr, $kind>(raw)
                }};
            }
            let device = (|| {
                type DisplayAttr = unsafe extern "C" fn(Ptr, i32, *mut isize) -> u32;
                type DeviceString = unsafe extern "C" fn(Ptr, i32) -> *const c_char;
                let display_attr = extension!("eglQueryDisplayAttribEXT", DisplayAttr);
                let device_string = extension!("eglQueryDeviceStringEXT", DeviceString);
                let mut handle = 0isize;
                if display_attr(display, 0x322c, &mut handle) == 0 || handle == 0 {
                    return None;
                }
                let extensions = device_string(handle as Ptr, 0x3055);
                if extensions.is_null() {
                    return None;
                }
                let extensions = CStr::from_ptr(extensions).to_str().ok()?;
                let vaapi = extensions
                    .split_ascii_whitespace()
                    .any(|ext| ext == "EGL_EXT_device_drm_render_node")
                    .then(|| {
                        use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
                        let node = device_string(handle as Ptr, 0x3377);
                        let intended = crate::native::vaapi_render_node()?;
                        if node.is_null() {
                            return None;
                        }
                        let identity = |path: &CStr| {
                            std::fs::metadata(std::path::Path::new(std::ffi::OsStr::from_bytes(
                                path.to_bytes(),
                            )))
                            .ok()
                            .map(|m| m.rdev())
                        };
                        identity(CStr::from_ptr(node))
                            .zip(identity(&intended))
                            .map(|(a, b)| a == b && a != 0)
                    })
                    .flatten()
                    .unwrap_or(false);
                Some(vaapi)
            })();
            if device != Some(true) {
                return None;
            }
            eprintln!("MYVID_DMABUF exact_vaapi_render_node=true");
            Some(Self {
                _lib: lib,
                display,
                context,
                current_display,
                current_context,
                modifiers: extension!(
                    "eglQueryDmaBufModifiersEXT",
                    unsafe extern "C" fn(Ptr, i32, i32, *mut u64, *mut u32, *mut i32) -> u32
                ),
                create_image: extension!(
                    "eglCreateImageKHR",
                    unsafe extern "C" fn(Ptr, Ptr, u32, Ptr, *const i32) -> Ptr
                ),
                destroy_image: extension!(
                    "eglDestroyImageKHR",
                    unsafe extern "C" fn(Ptr, Ptr) -> u32
                ),
                image_texture: extension!(
                    "glEGLImageTargetTexture2DOES",
                    unsafe extern "C" fn(u32, Ptr)
                ),
                create_fence: extension!(
                    "eglCreateSyncKHR",
                    unsafe extern "C" fn(Ptr, u32, *const i32) -> Ptr
                ),
                destroy_fence: extension!(
                    "eglDestroySyncKHR",
                    unsafe extern "C" fn(Ptr, Ptr) -> u32
                ),
                wait_fence: extension!(
                    "eglClientWaitSyncKHR",
                    unsafe extern "C" fn(Ptr, Ptr, i32, u64) -> i32
                ),
            })
        }
    }

    fn current(&self) -> bool {
        unsafe {
            (self.current_display)() == self.display && (self.current_context)() == self.context
        }
    }

    fn supports(&self, fourcc: u32, modifier: u64) -> bool {
        let mut count = 0;
        unsafe {
            if (self.modifiers)(
                self.display,
                fourcc as i32,
                0,
                null_mut(),
                null_mut(),
                &mut count,
            ) == 0
                || !(1..=64).contains(&count)
            {
                return false;
            }
            let mut values = [0; 64];
            let mut external = [1; 64];
            if (self.modifiers)(
                self.display,
                fourcc as i32,
                count,
                values.as_mut_ptr(),
                external.as_mut_ptr(),
                &mut count,
            ) == 0
                || !(1..=64).contains(&count)
            {
                return false;
            }
            values[..count as usize]
                .iter()
                .zip(&external)
                .any(|(&m, &ext)| m == modifier && ext == 0)
        }
    }
}

#[derive(Clone, Copy)]
struct Plane {
    width: i32,
    height: i32,
    fourcc: u32,
    fd: i32,
    offset: i32,
    pitch: i32,
    modifier: u64,
}
impl Plane {
    fn attributes(self) -> [i32; 17] {
        [
            0x3057,
            self.width,
            0x3056,
            self.height,
            0x3271,
            self.fourcc as i32,
            0x3272,
            self.fd,
            0x3273,
            self.offset,
            0x3274,
            self.pitch,
            0x3443,
            self.modifier as u32 as i32,
            0x3444,
            (self.modifier >> 32) as u32 as i32,
            NONE,
        ]
    }
}

fn planes(desc: &AVDRMFrameDescriptor, width: u32, height: u32, ten: bool) -> Option<[Plane; 2]> {
    if desc.nb_layers != 2 || !(1..=4).contains(&desc.nb_objects) || width == 0 || height == 0 {
        return None;
    }
    let expected = if ten { [R16, GR1616] } else { [R8, GR88] };
    let make = |i: usize| {
        let layer = &desc.layers[i];
        if layer.format != expected[i] || layer.nb_planes != 1 {
            return None;
        }
        let p = &layer.planes[0];
        let object = usize::try_from(p.object_index)
            .ok()
            .filter(|&n| n < desc.nb_objects as usize)?;
        let object = &desc.objects[object];
        if object.fd < 0 || object.format_modifier == DRM_INVALID {
            return None;
        }
        let (w, h) = if i == 0 {
            (width, height)
        } else {
            (width.div_ceil(2), height.div_ceil(2))
        };
        let sample = (if ten { 2 } else { 1 }) * (if i == 0 { 1 } else { 2 });
        let row = (w as usize).checked_mul(sample)?;
        let pitch = usize::try_from(p.pitch).ok()?;
        let offset = usize::try_from(p.offset).ok()?;
        let used = (h as usize - 1)
            .checked_mul(pitch)?
            .checked_add(row)?
            .checked_add(offset)?;
        if pitch < row || used > object.size {
            return None;
        }
        Some(Plane {
            width: i32::try_from(w).ok()?,
            height: i32::try_from(h).ok()?,
            fourcc: layer.format,
            fd: object.fd,
            offset: i32::try_from(offset).ok()?,
            pitch: i32::try_from(pitch).ok()?,
            modifier: object.format_modifier,
        })
    };
    Some([make(0)?, make(1)?])
}

struct Imported {
    _frame: ffmpeg::frame::Video,
    images: [Ptr; 2],
    fence: Ptr,
}

#[derive(PartialEq, Eq)]
pub(super) enum Readiness {
    Ready,
    Pending,
    Fault,
}

pub(super) struct VaapiDma {
    egl: Egl,
    imported: Option<Imported>,
    known: Option<[(u32, u64); 2]>,
}
impl VaapiDma {
    pub(super) fn probe() -> Option<Self> {
        Some(Self {
            egl: Egl::probe()?,
            imported: None,
            known: None,
        })
    }

    pub(super) fn readiness(&self) -> Readiness {
        let Some(frame) = &self.imported else {
            return Readiness::Ready;
        };
        if !self.egl.current() {
            return Readiness::Fault;
        }
        if frame.fence.is_null() {
            return Readiness::Ready;
        }
        match unsafe { (self.egl.wait_fence)(self.egl.display, frame.fence, 0, 0) } {
            WAIT_OK => Readiness::Ready,
            WAIT_TIMEOUT => Readiness::Pending,
            _ => Readiness::Fault,
        }
    }

    pub(super) fn set_frame(
        &mut self,
        frame: &ffmpeg::frame::Video,
        ten: bool,
        textures: [u32; 2],
    ) -> Result<(), ()> {
        if !self.egl.current()
            || frame.format() != ffmpeg::format::Pixel::VAAPI
            || textures.contains(&0)
            || self.readiness() != Readiness::Ready
        {
            return Err(());
        }
        let mut mapped = ffmpeg::frame::Video::empty();
        unsafe {
            (*mapped.as_mut_ptr()).format = AVPixelFormat::AV_PIX_FMT_DRM_PRIME as i32;
            if av_hwframe_map(
                mapped.as_mut_ptr(),
                frame.as_ptr(),
                (AV_HWFRAME_MAP_READ as i32) | (AV_HWFRAME_MAP_DIRECT as i32),
            ) < 0
            {
                return Err(());
            }
            let desc = (*mapped.as_ptr()).data[0]
                .cast::<AVDRMFrameDescriptor>()
                .as_ref()
                .ok_or(())?;
            let planes = planes(desc, frame.width(), frame.height(), ten).ok_or(())?;
            self.bind_planes(planes, mapped, textures)
        }
    }

    unsafe fn bind_planes(
        &mut self,
        planes: [Plane; 2],
        pin: ffmpeg::frame::Video,
        textures: [u32; 2],
    ) -> Result<(), ()> {
        let formats = planes.map(|plane| (plane.fourcc, plane.modifier));
        if self.known != Some(formats) {
            if !formats
                .iter()
                .all(|&(format, modifier)| self.egl.supports(format, modifier))
            {
                return Err(());
            }
            self.known = Some(formats);
        }
        let mut images = [null_mut(); 2];
        for (image, plane) in images.iter_mut().zip(planes) {
            *image = (self.egl.create_image)(
                self.egl.display,
                null_mut(),
                0x3270,
                null_mut(),
                plane.attributes().as_ptr(),
            );
            if image.is_null() {
                for image in images.into_iter().filter(|p| !p.is_null()) {
                    (self.egl.destroy_image)(self.egl.display, image);
                }
                return Err(());
            }
        }
        let mut bound = 0;
        glGetIntegerv(0x8069, &mut bound);
        let mut okay = true;
        for _ in 0..8 {
            if glGetError() == 0 {
                break;
            }
        }
        for (texture, image) in textures.into_iter().zip(images) {
            glBindTexture(GL_TEXTURE_2D, texture);
            (self.egl.image_texture)(GL_TEXTURE_2D, image);
            if glGetError() != 0 {
                okay = false;
                break;
            }
        }
        glBindTexture(GL_TEXTURE_2D, bound as u32);
        if !okay {
            for image in images {
                (self.egl.destroy_image)(self.egl.display, image);
            }
            return Err(());
        }
        self.retire(false);
        self.imported = Some(Imported {
            _frame: pin,
            images,
            fence: null_mut(),
        });
        Ok(())
    }

    pub(super) fn sampled(&mut self) {
        let Some(frame) = self.imported.as_mut() else {
            return;
        };
        if !self.egl.current() {
            return;
        }
        unsafe {
            let fence = (self.egl.create_fence)(self.egl.display, 0x30f9, [NONE].as_ptr());
            if fence.is_null() {
                // Exceptional failure: never return a still-sampled frame.
                glFinish();
            } else {
                glFlush();
            }
            if !frame.fence.is_null() {
                (self.egl.destroy_fence)(self.egl.display, frame.fence);
            }
            frame.fence = fence;
        }
    }

    pub(super) fn retire(&mut self, may_wait: bool) {
        let Some(frame) = self.imported.take() else {
            return;
        };
        unsafe {
            if !frame.fence.is_null() {
                let wait = (self.egl.wait_fence)(
                    self.egl.display,
                    frame.fence,
                    0,
                    if may_wait { 500_000_000 } else { 0 },
                );
                if wait != WAIT_OK {
                    if self.egl.current() {
                        // Source change, teardown or a broken fence only.
                        glFinish();
                    } else {
                        // A failed/lost graphics context is not authority
                        // to recycle a surface whose GPU read may be live.
                        std::mem::forget(frame);
                        return;
                    }
                }
                (self.egl.destroy_fence)(self.egl.display, frame.fence);
            }
            for image in frame.images {
                (self.egl.destroy_image)(self.egl.display, image);
            }
        }
    }
}
impl Drop for VaapiDma {
    fn drop(&mut self) {
        self.retire(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn descriptor_requires_known_narrow_layout_and_bounded_objects() {
        let mut d: AVDRMFrameDescriptor = unsafe { std::mem::zeroed() };
        d.nb_objects = 1;
        d.nb_layers = 2;
        d.objects[0].fd = 3;
        d.objects[0].size = 4096;
        d.layers[0].format = R8;
        d.layers[1].format = GR88;
        d.layers[0].nb_planes = 1;
        d.layers[1].nb_planes = 1;
        d.layers[0].planes[0].pitch = 32;
        d.layers[1].planes[0].pitch = 32;
        d.layers[1].planes[0].offset = 32 * 17;
        let p = planes(&d, 31, 17, false).unwrap();
        assert_eq!((p[1].width, p[1].height, p[1].offset), (16, 9, 544));
        assert!(planes(&d, 31, 17, true).is_none());
        d.layers[1].planes[0].object_index = 1;
        assert!(planes(&d, 31, 17, false).is_none());
        d.layers[1].planes[0].object_index = 0;
        d.objects[0].size = 800;
        assert!(planes(&d, 31, 17, false).is_none());
        d.objects[0].size = 4096;
        d.objects[0].format_modifier = DRM_INVALID;
        assert!(planes(&d, 31, 17, false).is_none());
    }
}
