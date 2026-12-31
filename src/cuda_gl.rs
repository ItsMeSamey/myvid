// CUDA driver ABI, loaded only on NVIDIA systems. No CUDA toolkit dependency.
use std::ffi::{c_char, c_void};
type Ptr = *mut c_void;
type ResultCode = i32;
#[link(name = "dl")]
extern "C" {
    fn dlopen(name: *const c_char, flags: i32) -> Ptr;
    fn dlsym(handle: Ptr, name: *const c_char) -> Ptr;
    fn dlclose(handle: Ptr) -> i32;
}
#[repr(C)]
struct Copy2D {
    sx: usize,
    sy: usize,
    st: i32,
    sh: Ptr,
    sd: u64,
    sa: Ptr,
    sp: usize,
    dx: usize,
    dy: usize,
    dt: i32,
    dh: Ptr,
    dd: u64,
    da: Ptr,
    dp: usize,
    width: usize,
    height: usize,
}
pub struct CudaGl {
    lib: Ptr,
    push: unsafe extern "C" fn(Ptr) -> ResultCode,
    pop: unsafe extern "C" fn(*mut Ptr) -> ResultCode,
    register: unsafe extern "C" fn(*mut Ptr, u32, u32, u32) -> ResultCode,
    unregister: unsafe extern "C" fn(Ptr) -> ResultCode,
    map: unsafe extern "C" fn(u32, *mut Ptr, Ptr) -> ResultCode,
    unmap: unsafe extern "C" fn(u32, *mut Ptr, Ptr) -> ResultCode,
    array: unsafe extern "C" fn(*mut Ptr, Ptr, u32, u32) -> ResultCode,
    copy: unsafe extern "C" fn(*const Copy2D) -> ResultCode,
}
fn check(code: i32) -> Result<(), i32> {
    if code == 0 {
        Ok(())
    } else {
        Err(code)
    }
}
struct DevicePin(*mut ffmpeg_next::ffi::AVBufferRef);
impl Drop for DevicePin {
    fn drop(&mut self) {
        unsafe { ffmpeg_next::ffi::av_buffer_unref(&mut self.0) }
    }
}

/// CUDA stacks are thread-local. Enter only for this call and verify that
/// the corresponding pop still refers to the exact retained context.
struct Current<'a> {
    api: &'a CudaGl,
    context: Ptr,
    active: bool,
}
impl<'a> Current<'a> {
    unsafe fn enter(api: &'a CudaGl, context: Ptr) -> Result<Self, i32> {
        check((api.push)(context))?;
        Ok(Self {
            api,
            context,
            active: true,
        })
    }
    unsafe fn pop(&mut self) -> Result<(), i32> {
        self.active = false;
        let mut removed = std::ptr::null_mut();
        check((self.api.pop)(&mut removed))?;
        if removed == self.context {
            Ok(())
        } else {
            Err(-3)
        }
    }
    unsafe fn leave(mut self) -> Result<(), i32> {
        self.pop()
    }
}
impl Drop for Current<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = unsafe { self.pop() };
        }
    }
}
impl CudaGl {
    pub fn new() -> Result<Self, i32> {
        unsafe {
            let lib = dlopen(c"libcuda.so.1".as_ptr(), 2);
            if lib.is_null() {
                return Err(-1);
            }
            macro_rules! sym {
                ($name:literal) => {{
                    let p = dlsym(lib, concat!($name, "\0").as_ptr().cast());
                    if p.is_null() {
                        dlclose(lib);
                        return Err(-2);
                    }
                    std::mem::transmute(p)
                }};
            }
            Ok(Self {
                lib,
                push: sym!("cuCtxPushCurrent_v2"),
                pop: sym!("cuCtxPopCurrent_v2"),
                register: sym!("cuGraphicsGLRegisterImage"),
                unregister: sym!("cuGraphicsUnregisterResource"),
                map: sym!("cuGraphicsMapResources"),
                unmap: sym!("cuGraphicsUnmapResources"),
                array: sym!("cuGraphicsSubResourceGetMappedArray"),
                copy: sym!("cuMemcpy2D_v2"),
            })
        }
    }
    // The standalone QA probe resolves optional export functions only while
    // the borrowed decoder frame and its exact CUDA context are alive.
    #[cfg(feature = "qa")]
    pub(crate) fn with_decoder_context<T>(
        &self,
        planes: &crate::native::CudaPlanes<'_>,
        probe: impl FnOnce(Ptr) -> Result<T, String>,
    ) -> Result<T, String> {
        let current = unsafe { Current::enter(self, planes.context) }
            .map_err(|e| format!("CUDA context push {e}"))?;
        let result = probe(self.lib);
        unsafe { current.leave() }.map_err(|e| format!("CUDA context pop {e}"))?;
        result
    }
    /// Register two caller-owned GL textures once, then reuse for each decoded frame.
    pub fn register_planes(
        self: &std::rc::Rc<Self>,
        planes: &crate::native::CudaPlanes<'_>,
        textures: [u32; 2],
    ) -> Result<Registered, i32> {
        unsafe {
            let ctx = planes.context;
            let retained = ffmpeg_next::ffi::av_buffer_ref(planes.device_ref);
            if retained.is_null() {
                return Err(-4);
            }
            let device = DevicePin(retained);
            let current = Current::enter(self, ctx)?;
            let mut resources = [std::ptr::null_mut(); 2];
            let result: Result<(), i32> = (|| {
                for i in 0..2 {
                    check((self.register)(&mut resources[i], textures[i], 0x0DE1, 2))?;
                }
                Ok(())
            })();
            if result.is_err() {
                for r in resources {
                    if !r.is_null() {
                        (self.unregister)(r);
                    }
                }
            }
            if let Err(error) = result {
                let _ = current.leave();
                return Err(error);
            }
            let registered = Registered {
                _device: device,
                api: self.clone(),
                ctx,
                resources,
            };
            current.leave()?;
            Ok(registered)
        }
    }
}
impl Drop for CudaGl {
    fn drop(&mut self) {
        unsafe {
            dlclose(self.lib);
        }
    }
}
pub struct Registered {
    // Keep the AVHWDeviceContext alive independently of the last frame
    // or decoded file, until after the registrations have been retired.
    _device: DevicePin,
    api: std::rc::Rc<CudaGl>,
    ctx: Ptr,
    resources: [Ptr; 2],
}
impl Registered {
    pub fn upload(&mut self, p: &crate::native::CudaPlanes<'_>) -> Result<(), i32> {
        unsafe {
            if p.context != self.ctx {
                return Err(-3);
            }
            let a = &self.api;
            let current = Current::enter(a, self.ctx)?;
            let result: Result<(), i32> = (|| {
                check((a.map)(
                    2,
                    self.resources.as_mut_ptr(),
                    std::ptr::null_mut(),
                ))?;
                let copied: Result<(), i32> = (|| {
                    for i in 0..2 {
                        let mut array = std::ptr::null_mut();
                        check((a.array)(&mut array, self.resources[i], 0, 0))?;
                        let bytes = if p.ten_bit { 2 } else { 1 };
                        let mut c: Copy2D = std::mem::zeroed();
                        c.st = 2;
                        c.dt = 3;
                        c.sd = if i == 0 { p.y } else { p.uv };
                        c.sp = if i == 0 { p.y_pitch } else { p.uv_pitch };
                        c.da = array;
                        c.width = if i == 0 {
                            p.width as usize * bytes
                        } else {
                            p.width.div_ceil(2) as usize * 2 * bytes
                        };
                        c.height = if i == 0 {
                            p.height as usize
                        } else {
                            p.height.div_ceil(2) as usize
                        };
                        check((a.copy)(&c))?;
                    }
                    Ok(())
                })();
                let unmapped = check((a.unmap)(
                    2,
                    self.resources.as_mut_ptr(),
                    std::ptr::null_mut(),
                ));
                copied.and(unmapped)
            })();
            result.and(current.leave())
        }
    }
}
impl Drop for Registered {
    fn drop(&mut self) {
        unsafe {
            if let Ok(current) = Current::enter(&self.api, self.ctx) {
                for r in self.resources {
                    (self.api.unregister)(r);
                }
                let _ = current.leave();
            }
        }
    }
}
