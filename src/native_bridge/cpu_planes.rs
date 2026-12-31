//! Describe a decoder-owned CPU image to GL without copying or repacking it.
use ffmpeg::format::Pixel;
use ffmpeg_next as ffmpeg;

const RED: u32 = 0x1903;
const RG: u32 = 0x8227;
const RGB: u32 = 0x1907;
const BGR: u32 = 0x80e0;
const RGBA: u32 = 0x1908;
const BGRA: u32 = 0x80e1;
const U8: u32 = 0x1401;
const U16: u32 = 0x1403;

#[derive(Clone, Copy)]
pub(super) struct Plane {
    pub(super) data: *const u8,
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) row_pixels: i32,
    pub(super) alignment: i32,
    pub(super) format: u32,
    pub(super) kind: u32,
}

pub(super) struct Upload {
    pub(super) layout: u32,
    pub(super) ten_bit: bool,
    pub(super) shift: u32,
    pub(super) jpeg_range: bool,
    pub(super) planes: [Option<Plane>; 3],
}

impl Upload {
    pub(super) fn yuv(frame: &ffmpeg::frame::Video, norm16: bool) -> Option<Self> {
        let (layout, ten_bit, shift, jpeg_range) = match frame.format() {
            Pixel::NV12 => (1, false, 0, false),
            Pixel::P010LE => (1, true, 6, false),
            Pixel::YUV420P => (2, false, 0, false),
            Pixel::YUVJ420P => (2, false, 0, true),
            Pixel::YUV420P10LE => (2, true, 0, false),
            _ => return None,
        };
        if ten_bit && (!norm16 || !cfg!(target_endian = "little")) {
            return None;
        }
        let sample_bytes = if ten_bit { 2 } else { 1 };
        let kind = if ten_bit { U16 } else { U8 };
        let extent = (frame.width(), frame.height());
        let chroma = (extent.0.div_ceil(2), extent.1.div_ceil(2));
        let planes = if layout == 1 {
            [
                Some(plane(frame, 0, extent, sample_bytes, RED, kind)?),
                Some(plane(frame, 1, chroma, sample_bytes * 2, RG, kind)?),
                None,
            ]
        } else {
            [
                Some(plane(frame, 0, extent, sample_bytes, RED, kind)?),
                Some(plane(frame, 1, chroma, sample_bytes, RED, kind)?),
                Some(plane(frame, 2, chroma, sample_bytes, RED, kind)?),
            ]
        };
        Some(Self {
            layout,
            ten_bit,
            shift,
            jpeg_range,
            planes,
        })
    }

    // Desktop GL accepts this external byte order directly into the
    // same RGBA8 texture. BGR0's unused alpha is not sampled by the RGB
    // scene shader; BGRA's actual alpha remains in the texture.
    pub(super) fn bgra(frame: &ffmpeg::frame::Video) -> Option<Self> {
        if !matches!(frame.format(),Pixel::BGRZ|Pixel::BGRA) { return None; }
        Some(Self {
            layout:0,ten_bit:false,shift:0,jpeg_range:true,
            planes:[Some(plane(frame,0,(frame.width(),frame.height()),4,BGRA,U8)?),None,None],
        })
    }

    // Desktop GL allows three-component external input into the existing
    // RGBA8 storage, filling alpha with one. GLES requires the matching
    // four-component input and is gated by the renderer.
    pub(super) fn rgb24(frame: &ffmpeg::frame::Video) -> Option<Self> {
        let format=match frame.format() { Pixel::RGB24=>RGB,Pixel::BGR24=>BGR,_=>return None };
        Some(Self {
            layout:0,ten_bit:false,shift:0,jpeg_range:true,
            planes:[Some(plane(frame,0,(frame.width(),frame.height()),3,format,U8)?),None,None],
        })
    }

    pub(super) fn rgba(frame: &ffmpeg::frame::Video) -> Option<Self> {
        // RGB0 has identical RGB offsets. Layout 0 samples only .rgb, so
        // the unused fourth byte never participates in compositing.
        if !matches!(frame.format(), Pixel::RGBA | Pixel::RGBZ) {
            return None;
        }
        Some(Self {
            layout: 0,
            ten_bit: false,
            shift: 0,
            jpeg_range: true,
            planes: [
                Some(plane(
                    frame,
                    0,
                    (frame.width(), frame.height()),
                    4,
                    RGBA,
                    U8,
                )?),
                None,
                None,
            ],
        })
    }
}

fn plane(
    frame: &ffmpeg::frame::Video,
    index: usize,
    extent: (u32, u32),
    element: usize,
    format: u32,
    kind: u32,
) -> Option<Plane> {
    let width = i32::try_from(extent.0).ok().filter(|&n| n > 0)?;
    let height = i32::try_from(extent.1).ok().filter(|&n| n > 0)?;
    // FFmpeg owns all pointers. Reject negative pitches and prove the last
    // active byte against the actual owning AVBufferRef, not padded height.
    unsafe {
        let frame = frame.as_ptr();
        let data = (*frame).data[index];
        let stride = usize::try_from((*frame).linesize[index]).ok()?;
        let row_bytes = (width as usize).checked_mul(element)?;
        if data.is_null() || stride < row_bytes { return None; }
        // GL's byte pitch is align_up(row_length * bytes_per_pixel,
        // unpack_alignment). Existing 1/2/4-byte planes retain alignment1;
        // packed24 can describe non-divisible padded rows exactly without
        // repacking, but never round an unrepresentable decoder pitch.
        let row_pixels=stride/element;
        let alignment=if stride%element==0 { 1 } else if element==3 {
            let bytes=row_pixels.checked_mul(element)?;
            [2usize,4,8].into_iter().find(|&a|bytes.div_ceil(a).checked_mul(a)==Some(stride))?
        } else { return None; };
        let owner =
            ffmpeg::ffi::av_frame_get_plane_buffer(frame.cast_mut(), index as i32).as_ref()?;
        if owner.data.is_null() {
            return None;
        }
        let offset = (data as usize).checked_sub(owner.data as usize)?;
        let tail = (height as usize - 1)
            .checked_mul(stride)?
            .checked_add(row_bytes)?;
        if offset.checked_add(tail)? > owner.size {
            return None;
        }
        Some(Plane {
            data,
            width,
            height,
            row_pixels: i32::try_from(row_pixels).ok()?,
            alignment: alignment as i32,
            format,
            kind,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planar_geometry_preserves_odd_chroma_and_native_bit_alignment() {
        let frame = ffmpeg::frame::Video::new(Pixel::YUV420P, 17, 9);
        let upload = Upload::yuv(&frame, false).unwrap();
        assert_eq!((upload.layout, upload.shift), (2, 0));
        let chroma = upload.planes[1].unwrap();
        assert_eq!((chroma.width, chroma.height, chroma.kind), (9, 5, U8));

        let low = ffmpeg::frame::Video::new(Pixel::YUV420P10LE, 18, 10);
        let high = ffmpeg::frame::Video::new(Pixel::P010LE, 18, 10);
        assert!(Upload::yuv(&low, false).is_none());
        if cfg!(target_endian = "little") {
            assert_eq!(Upload::yuv(&low, true).unwrap().shift, 0);
            let p010 = Upload::yuv(&high, true).unwrap();
            assert_eq!((p010.layout, p010.shift), (1, 6));
            assert_eq!(p010.planes[1].unwrap().format, RG);
            assert!(p010.planes[2].is_none());
        }
    }

    #[test]
    fn rejects_negative_short_and_out_of_buffer_rows() {
        let mut frame = ffmpeg::frame::Video::new(Pixel::YUV420P, 17, 9);
        unsafe {
            (*frame.as_mut_ptr()).linesize[0] = -32;
        }
        assert!(Upload::yuv(&frame, true).is_none());
        unsafe {
            (*frame.as_mut_ptr()).linesize[0] = 16;
        }
        assert!(Upload::yuv(&frame, true).is_none());
        unsafe {
            (*frame.as_mut_ptr()).linesize[0] = 99999;
        }
        assert!(Upload::yuv(&frame, true).is_none());
    }
}
