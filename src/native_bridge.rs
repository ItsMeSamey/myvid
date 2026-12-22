use crate::cuda_gl::CudaGl;
use crate::native::{open_decoder, CudaPlanes};
use ffmpeg_next as ffmpeg;
use std::ffi::{c_char, c_void, CStr};
pub struct NativeVideo {
    input: ffmpeg::format::context::Input,
    decoder: ffmpeg::decoder::Video,
    frame: ffmpeg::frame::Video,
    stream: usize,
    time_base: ffmpeg::Rational,
    eof: bool,
    registered: Option<crate::cuda_gl::Registered>,
    textures: [u32; 2],
    context: *mut c_void,
}
#[repr(C)]
pub struct NativeFrameInfo {
    pub width: u32,
    pub height: u32,
    pub ten_bit: u32,
    pub pts: f64,
    pub context: *mut c_void,
}
#[no_mangle]
pub unsafe extern "C" fn my_native_open(path: *const c_char) -> *mut NativeVideo {
    let open = || -> Result<NativeVideo, ffmpeg::Error> {
        ffmpeg::init()?;
        let input = ffmpeg::format::input(
            CStr::from_ptr(path)
                .to_str()
                .map_err(|_| ffmpeg::Error::InvalidData)?,
        )?;
        let stream = input
            .streams()
            .best(ffmpeg::media::Type::Video)
            .ok_or(ffmpeg::Error::StreamNotFound)?;
        let index = stream.index();
        let time_base = stream.time_base();
        let (decoder, _) = open_decoder(stream.parameters(), "cuda")?;
        Ok(NativeVideo {
            input,
            decoder,
            frame: ffmpeg::frame::Video::empty(),
            stream: index,
            time_base,
            eof: false,
            registered: None,
            textures: [0; 2],
            context: std::ptr::null_mut(),
        })
    };
    match open() {
        Ok(v) => Box::into_raw(Box::new(v)),
        Err(e) => {
            eprintln!("native open: {e}");
            std::ptr::null_mut()
        }
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_native_next(v: *mut NativeVideo, info: *mut NativeFrameInfo) -> i32 {
    let v = &mut *v;
    loop {
        match v.decoder.receive_frame(&mut v.frame) {
            Ok(()) => {
                let Some(p) = CudaPlanes::from_frame(&v.frame) else {
                    return -1;
                };
                *info = NativeFrameInfo {
                    width: p.width,
                    height: p.height,
                    ten_bit: p.ten_bit as u32,
                    pts: v.frame.timestamp().unwrap_or(0) as f64 * f64::from(v.time_base),
                    context: p.context,
                };
                return 1;
            }
            Err(ffmpeg::Error::Eof) => return 0,
            Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => {}
            Err(_) => return -1,
        }
        if v.eof {
            return 0;
        }
        if let Some((_, packet)) = v.input.packets().find(|(s, _)| s.index() == v.stream) {
            if v.decoder.send_packet(&packet).is_err() {
                return -1;
            }
        } else {
            v.eof = true;
            if v.decoder.send_eof().is_err() {
                return -1;
            }
        }
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_native_seek(v: *mut NativeVideo, seconds: f64) -> i32 {
    let v = &mut *v;
    if !seconds.is_finite() || seconds < 0.0 {
        return -1;
    }
    if v.input.seek((seconds * 1_000_000.0) as i64, ..).is_err() {
        return -1;
    }
    v.decoder.flush();
    ffmpeg::ffi::av_frame_unref(v.frame.as_mut_ptr());
    v.eof = false;
    0
}
#[no_mangle]
pub unsafe extern "C" fn my_native_close(v: *mut NativeVideo) {
    if !v.is_null() {
        let mut v = Box::from_raw(v);
        v.registered = None;
        drop(v);
    }
}
#[no_mangle]
pub unsafe extern "C" fn my_native_upload(v: *mut NativeVideo, y: u32, uv: u32) -> i32 {
    let v = &mut *v;
    let Some(p) = CudaPlanes::from_frame(&v.frame) else {
        return -1;
    };
    if v.textures != [y, uv] || v.context != p.context || v.registered.is_none() {
        v.registered = None;
        let Ok(api) = CudaGl::new() else { return -2 };
        let Ok(registered) = std::rc::Rc::new(api).register_planes(p.context, [y, uv]) else {
            return -3;
        };
        v.registered = Some(registered);
        v.textures = [y, uv];
        v.context = p.context;
    }
    v.registered.as_mut().unwrap().upload(&p).err().unwrap_or(0)
}

/// Release registration before the caller reallocates or deletes GL textures.
#[no_mangle]
pub unsafe extern "C" fn my_native_release_textures(v: *mut NativeVideo) {
    if let Some(v) = v.as_mut() {
        v.registered = None;
        v.textures = [0; 2];
        v.context = std::ptr::null_mut();
    }
}
