use ffmpeg_next as ffmpeg;

use ffmpeg::ffi::*;
use std::time::Instant;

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

fn open_decoder(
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    ffmpeg::init()?;
    let path = std::env::args().nth(1).ok_or("usage: myvid-decode MEDIA")?;
    let mut input = ffmpeg::format::input(&path)?;
    let stream = input
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or("no video stream")?;
    let index = stream.index();
    let time_base = stream.time_base();
    let mode = std::env::args().nth(2).unwrap_or_else(|| "--auto".into());
    let mode = mode.strip_prefix("--").ok_or("invalid mode")?;
    if !matches!(mode, "auto" | "cuda" | "vaapi" | "software") {
        return Err("invalid mode".into());
    }
    let (mut decoder, backend) = open_decoder(stream.parameters(), mode)?;
    let start = Instant::now();
    let mut frame = ffmpeg::util::frame::Video::empty();
    let mut count = 0;
    let mut gpu_frames = 0;
    let mut first = None;
    let mut last = None;
    let mut receive = |decoder: &mut ffmpeg::decoder::Video| -> Result<(), ffmpeg::Error> {
        loop {
            match decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    count += 1;
                    if matches!(
                        frame.format(),
                        ffmpeg::format::Pixel::CUDA | ffmpeg::format::Pixel::VAAPI
                    ) {
                        gpu_frames += 1;
                    }
                    // Consume one frame at a time; release the reference immediately.
                    if let Some(ts) = frame.timestamp() {
                        first.get_or_insert(ts);
                        last = Some(ts);
                    }
                    unsafe {
                        ffmpeg::ffi::av_frame_unref(frame.as_mut_ptr());
                    }
                }
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => {
                    return Ok(())
                }
                Err(ffmpeg::Error::Eof) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    };
    for (stream, packet) in input.packets() {
        if stream.index() == index {
            decoder.send_packet(&packet)?;
            receive(&mut decoder)?;
        }
    }
    decoder.send_eof()?;
    receive(&mut decoder)?;
    println!("backend={backend} elapsed_ms={} frames={count} gpu_frames={gpu_frames} width={} height={} first_pts={first:?} last_pts={last:?} time_base={time_base}", start.elapsed().as_millis(), decoder.width(), decoder.height());
    if backend != "software" && gpu_frames != count {
        return Err("hardware decode did not produce GPU frames".into());
    }
    if count == 0 {
        return Err("no decoded frames".into());
    }
    Ok(())
}
