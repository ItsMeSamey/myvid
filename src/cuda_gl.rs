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
    /// Register two caller-owned GL textures once, then reuse for each decoded frame.
    pub fn register_planes(
        self: &std::rc::Rc<Self>,
        ctx: Ptr,
        textures: [u32; 2],
    ) -> Result<Registered, i32> {
        unsafe {
            check((self.push)(ctx))?;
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
            let mut previous = std::ptr::null_mut();
            (self.pop)(&mut previous);
            result?;
            Ok(Registered {
                api: self.clone(),
                ctx,
                resources,
            })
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
            check((a.push)(self.ctx))?;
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
            let mut previous = std::ptr::null_mut();
            (a.pop)(&mut previous);
            result
        }
    }
}
impl Drop for Registered {
    fn drop(&mut self) {
        unsafe {
            if (self.api.push)(self.ctx) == 0 {
                for r in self.resources {
                    (self.api.unregister)(r);
                }
                let mut p = std::ptr::null_mut();
                (self.api.pop)(&mut p);
            }
        }
    }
}
