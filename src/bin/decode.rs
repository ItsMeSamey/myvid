use ffmpeg_next as ffmpeg;
use std::time::Instant;
#[path = "../cuda_gl.rs"]
mod cuda_gl;
#[path = "../egl_test.rs"]
mod egl_test;
#[path = "../native.rs"]
mod native;
#[cfg(test)]
#[path = "../test_alloc.rs"]
mod test_alloc;
mod decode_audio;
use decode_audio::AudioSink;
use native::{open_decoder, AudioPcm, CudaPlanes, HwMemoryProfile, PlaybackClock};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    ffmpeg::init()?;
    if std::env::var_os("MYVID_TEST_CUDA_DRIVER").is_some() {
        cuda_gl::CudaGl::new().map_err(|e| format!("CUDA driver error {e}"))?;
    }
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
    let mut audio = input
        .streams()
        .best(ffmpeg::media::Type::Audio)
        .map(|stream| -> Result<_, ffmpeg::Error> {
            Ok((
                stream.index(),
                ffmpeg::codec::context::Context::from_parameters(stream.parameters())?
                    .decoder()
                    .audio()?,
            ))
        })
        .transpose()?;
    let mut pcm = audio.as_ref().map(|(_, d)| AudioPcm::new(d)).transpose()?;
    // Explicit test sink only; default decoder validation never produces sound.
    let mut sink = std::env::var("MYVID_NATIVE_AUDIO_SINK")
        .ok()
        .map(|name| -> Result<AudioSink, Box<dyn std::error::Error>> {
            let name = std::ffi::CString::new(name)?;
            AudioSink::new(Some(&name)).map_err(|e| format!("audio open error {e}").into())
        })
        .transpose()?;
    let mut clock = PlaybackClock::default();
    clock.reset();
    let mut pcm_bytes = 0usize;
    let mut audio_frame = ffmpeg::util::frame::Audio::empty();
    let mut audio_samples = 0usize;
    let mut audio_rate = 0u32;
    let mut receive_audio = |decoder: &mut ffmpeg::decoder::Audio| -> Result<(), ffmpeg::Error> {
        loop {
            match decoder.receive_frame(&mut audio_frame) {
                Ok(()) => {
                    audio_samples += audio_frame.samples();
                    audio_rate = audio_frame.rate();
                    if let Some(pcm) = pcm.as_mut() {
                        let bytes = pcm.convert(&audio_frame)?;
                        pcm_bytes += bytes.len();
                        if let Some(sink) = sink.as_mut() {
                            sink.write(bytes).map_err(|_| ffmpeg::Error::External)?;
                        }
                    }
                    unsafe {
                        ffmpeg::ffi::av_frame_unref(audio_frame.as_mut_ptr());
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
    let start = Instant::now();
    let mut frame = ffmpeg::util::frame::Video::empty();
    let mut hw_memory = HwMemoryProfile::from_env();
    let mut count = 0;
    let mut gpu_frames = 0;
    let mut cuda_planes = 0;
    let egl = if std::env::var_os("MYVID_TEST_CUDA_GL").is_some() {
        Some(egl_test::Egl::new()?)
    } else {
        None
    };
    let api = if egl.is_some() {
        Some(std::rc::Rc::new(
            cuda_gl::CudaGl::new().map_err(|e| format!("CUDA {e}"))?,
        ))
    } else {
        None
    };
    let mut textures = None;
    let mut registered = None;
    let mut gl_frames = 0;
    let mut readback = Vec::new();
    let exact = std::env::var_os("MYVID_TEST_CUDA_EXACT").is_some();
    if exact && (mode != "cuda" || egl.is_none()) {
        return Err("exact comparison requires --cuda and MYVID_TEST_CUDA_GL".into());
    }
    let shared = std::env::var_os("MYVID_TEST_CUDA_SHARED").is_some();
    if shared && (!exact || std::env::var("MYVID_ISOLATED_TEST").as_deref() != Ok("1")) {
        return Err("shared probe requires isolated CUDA exact readback".into());
    }
    let mut first = None;
    let mut last = None;
    let mut receive = |decoder: &mut ffmpeg::decoder::Video| -> Result<(), ffmpeg::Error> {
        loop {
            match decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    count += 1;
                    if let Some(profile) = &mut hw_memory {
                        profile.observe(decoder, &frame);
                    }
                    if let Some(p) = CudaPlanes::from_frame(&frame) {
                        let bytes = if p.ten_bit { 2 } else { 1 };
                        if p.y == 0
                            || p.uv == 0
                            || p.y_pitch < p.width as usize * bytes
                            || p.uv_pitch < p.width.div_ceil(2) as usize * 2 * bytes
                            || p.height == 0
                        {
                            return Err(ffmpeg::Error::InvalidData);
                        }
                        cuda_planes += 1;
                        if let (Some(egl), Some(api)) = (&egl, &api) {
                            // Reference downloads are diagnostic only. The direct branch
                            // never allocates a GL destination or registers a copy route.
                            let download = || -> Result<_,ffmpeg::Error> {
                                let mut reference = ffmpeg::frame::Video::empty();
                                let rc = unsafe {
                                    ffmpeg::ffi::av_hwframe_transfer_data(
                                        reference.as_mut_ptr(), frame.as_ptr(), 0,
                                    )
                                };
                                if rc < 0 {
                                    return Err(ffmpeg::Error::from(rc));
                                }
                                Ok(reference)
                            };
                            if shared {
                                egl.compare_shared(api, &p, &download()?, &mut readback).map_err(|e| {
                                    eprintln!("shared frame {gl_frames}: {e}");
                                    ffmpeg::Error::External
                                })?;
                            } else {
                                if textures.is_none() {
                                    textures = Some(
                                        egl.textures(p.width, p.height, p.ten_bit).map_err(|e| {
                                            eprintln!("{e}");
                                            ffmpeg::Error::External
                                        })?,
                                    );
                                    registered = Some(
                                        api.register_planes(&p, textures.as_ref().unwrap().0)
                                            .map_err(|e| {
                                                eprintln!("CUDA GL register {e}");
                                                ffmpeg::Error::External
                                            })?,
                                    );
                                }
                                let target = textures.as_ref().unwrap();
                                if !target.matches(p.width, p.height, p.ten_bit) {
                                    return Err(ffmpeg::Error::InvalidData);
                                }
                                registered.as_mut().unwrap().upload(&p).map_err(|e| {
                                    eprintln!("CUDA GL upload {e}");
                                    ffmpeg::Error::External
                                })?;
                                if exact {
                                    target.compare(&download()?, &mut readback).map_err(|e| {
                                        eprintln!("frame {gl_frames}: {e}");
                                        ffmpeg::Error::InvalidData
                                    })?;
                                } else if gl_frames == 0 && !target.verify() {
                                    return Err(ffmpeg::Error::InvalidData);
                                }
                            }
                            gl_frames += 1;
                        }
                    }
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
        } else if let Some((audio_index, audio_decoder)) = audio.as_mut() {
            if stream.index() == *audio_index {
                audio_decoder.send_packet(&packet)?;
                receive_audio(audio_decoder)?;
            }
        }
    }
    decoder.send_eof()?;
    receive(&mut decoder)?;
    if let Some((_, audio_decoder)) = audio.as_mut() {
        audio_decoder.send_eof()?;
        receive_audio(audio_decoder)?;
    }
    if let Some(pcm) = pcm.as_mut() {
        loop {
            let bytes = pcm.drain()?;
            if bytes.is_empty() {
                break;
            }
            pcm_bytes += bytes.len();
            if let Some(sink) = sink.as_mut() {
                sink.write(bytes).map_err(|_| ffmpeg::Error::External)?;
            }
        }
    }
    if let Some(sink) = sink.as_mut() {
        clock.audio_written(pcm_bytes as f64 / (48000.0 * 8.0));
        let latency = sink
            .latency_us()
            .map_err(|e| format!("audio latency error {e}"))?;
        if let Some(pts) = last {
            println!(
                "last_video_delta_ms={:.2}",
                clock.delay(pts as f64 * f64::from(time_base), Some(latency)) * 1000.0
            );
        }
        println!(
            "audio_latency_us={}",
            sink.latency_us()
                .map_err(|e| format!("audio latency error {e}"))?
        );
        sink.drain().map_err(|e| format!("audio drain error {e}"))?;
    }
    println!("audio_samples={audio_samples} audio_rate={audio_rate} pcm_bytes={pcm_bytes}");
    println!("backend={backend} elapsed_ms={} frames={count} gpu_frames={gpu_frames} cuda_planes={cuda_planes} gl_frames={gl_frames} width={} height={} first_pts={first:?} last_pts={last:?} time_base={time_base}", start.elapsed().as_millis(), decoder.width(), decoder.height());
    if backend != "software" && gpu_frames != count {
        return Err("hardware decode did not produce GPU frames".into());
    }
    if count == 0 {
        return Err("no decoded frames".into());
    }
    if exact {
        if gl_frames != count {
            return Err("incomplete CUDA GL verification".into());
        }
        if shared {
            println!("shared_dmabuf_frames={gl_frames}");
        } else {
            println!("exact_gl_frames={gl_frames}");
        }
    }
    Ok(())
}
