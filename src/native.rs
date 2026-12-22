use ffmpeg_next as ffmpeg;

use ffmpeg::ffi::*;

unsafe extern "C" fn choose_hardware(
    ctx: *mut AVCodecContext,
    mut formats: *const AVPixelFormat,
) -> AVPixelFormat {
    let device = (*(*ctx).hw_device_ctx).data.cast::<AVHWDeviceContext>();
    let wanted = match (*device).type_ {
        AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA => AVPixelFormat::AV_PIX_FMT_CUDA,
        AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI => AVPixelFormat::AV_PIX_FMT_VAAPI,
        _ => return AVPixelFormat::AV_PIX_FMT_NONE,
    };
    while *formats != AVPixelFormat::AV_PIX_FMT_NONE {
        if *formats == wanted {
            return wanted;
        }
        formats = formats.add(1);
    }
    AVPixelFormat::AV_PIX_FMT_NONE
}

pub fn open_decoder(
    params: ffmpeg::codec::Parameters,
    mode: &str,
) -> Result<(ffmpeg::decoder::Video, &'static str), ffmpeg::Error> {
    let codec = ffmpeg::decoder::find(params.id()).ok_or(ffmpeg::Error::DecoderNotFound)?;
    for (kind, name) in [
        (AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA, "cuda"),
        (AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, "vaapi"),
    ] {
        if mode != "auto" && mode != name {
            continue;
        }
        unsafe {
            let mut i = 0;
            let supported = loop {
                let config = avcodec_get_hw_config(codec.as_ptr(), i);
                if config.is_null() {
                    break false;
                }
                if (*config).device_type == kind
                    && (*config).methods & AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32 != 0
                {
                    break true;
                }
                i += 1;
            };
            if !supported {
                continue;
            }
            let mut device = std::ptr::null_mut();
            if av_hwdevice_ctx_create(&mut device, kind, std::ptr::null(), std::ptr::null_mut(), 0)
                < 0
            {
                continue;
            }
            let mut context = ffmpeg::codec::context::Context::from_parameters(params.clone())?;
            (*context.as_mut_ptr()).hw_device_ctx = device;
            (*context.as_mut_ptr()).get_format = Some(choose_hardware);
            (*context.as_mut_ptr()).extra_hw_frames = 0;
            if let Ok(decoder) = context.decoder().open_as(codec).and_then(|d| d.video()) {
                return Ok((decoder, name));
            }
        }
    }
    if mode != "auto" && mode != "software" {
        return Err(ffmpeg::Error::DecoderNotFound);
    }
    Ok((
        ffmpeg::codec::context::Context::from_parameters(params)?
            .decoder()
            .video()?,
        "software",
    ))
}
