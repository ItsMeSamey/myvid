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

/// Convert decoded audio to packed stereo float PCM at the output sample rate.
/// The resampler is retained across frames and the output allocation is reused.
pub struct AudioPcm {
    resampler: ffmpeg::software::resampling::Context,
    output: Vec<u8>,
}

impl AudioPcm {
    pub fn new(decoder: &ffmpeg::decoder::Audio) -> Result<Self, ffmpeg::Error> {
        let mut layout = decoder.channel_layout();
        if layout.is_empty() {
            layout = ffmpeg::ChannelLayout::default(i32::from(decoder.channels()));
        }
        Ok(Self {
            resampler: ffmpeg::software::resampling::Context::get(
                decoder.format(),
                layout,
                decoder.rate(),
                ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed),
                ffmpeg::ChannelLayout::STEREO,
                48000,
            )?,
            output: Vec::new(),
        })
    }

    pub fn convert(&mut self, frame: &ffmpeg::frame::Audio) -> Result<&[u8], ffmpeg::Error> {
        unsafe {
            self.convert_raw(
                (*frame.as_ptr()).extended_data.cast(),
                frame.samples() as i32,
            )
        }
    }

    pub fn drain(&mut self) -> Result<&[u8], ffmpeg::Error> {
        unsafe { self.convert_raw(std::ptr::null_mut(), 0) }
    }

    unsafe fn convert_raw(
        &mut self,
        input: *mut *const u8,
        samples: i32,
    ) -> Result<&[u8], ffmpeg::Error> {
        let context = self.resampler.as_mut_ptr();
        let required = ffmpeg::ffi::swr_get_out_samples(context, samples);
        if required < 0 {
            return Err(ffmpeg::Error::from(required));
        }
        self.output.resize(required as usize * 8, 0);
        let mut output = self.output.as_mut_ptr();
        let count = ffmpeg::ffi::swr_convert(context, &mut output, required, input, samples);
        if count < 0 {
            return Err(ffmpeg::Error::from(count));
        }
        Ok(&self.output[..count as usize * 8])
    }
}
