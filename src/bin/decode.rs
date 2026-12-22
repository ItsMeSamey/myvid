use ffmpeg_next as ffmpeg;

// FFmpeg owns the device reference after assignment to the codec context.
unsafe extern "C" fn choose_cuda(
    _: *mut ffmpeg::ffi::AVCodecContext,
    mut formats: *const ffmpeg::ffi::AVPixelFormat,
) -> ffmpeg::ffi::AVPixelFormat {
    use ffmpeg::ffi::AVPixelFormat::*;
    while *formats != AV_PIX_FMT_NONE {
        if *formats == AV_PIX_FMT_CUDA {
            return *formats;
        }
        formats = formats.add(1);
    }
    AV_PIX_FMT_NONE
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
    let hardware = std::env::args().any(|a| a == "--cuda");
    let mut context = ffmpeg::codec::context::Context::from_parameters(stream.parameters())?;
    if hardware {
        use ffmpeg::ffi::*;
        unsafe {
            let mut device = std::ptr::null_mut();
            let result = av_hwdevice_ctx_create(
                &mut device,
                AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA,
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
            );
            if result < 0 {
                return Err(ffmpeg::Error::from(result).into());
            }
            (*context.as_mut_ptr()).hw_device_ctx = device;
            (*context.as_mut_ptr()).get_format = Some(choose_cuda);
            (*context.as_mut_ptr()).extra_hw_frames = 0;
        }
    }
    let mut decoder = context.decoder().video()?;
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
                    if frame.format() == ffmpeg::format::Pixel::CUDA {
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
    println!("frames={count} gpu_frames={gpu_frames} width={} height={} first_pts={first:?} last_pts={last:?} time_base={time_base}", decoder.width(), decoder.height());
    if hardware && gpu_frames != count {
        return Err("hardware decode did not produce GPU frames".into());
    }
    if count == 0 {
        return Err("no decoded frames".into());
    }
    Ok(())
}
