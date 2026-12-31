//! Bounded palette projection for FFmpeg indexed bitmap subtitles.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Crop {
    pub(super) x: usize,
    pub(super) y: usize,
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) rgba: Vec<u8>,
}

fn rgba(palette: &[u8], index: u8) -> [u8; 4] {
    let p = index as usize * 4;
    match palette.get(p..p + 4) {
        Some(c) => {
            let argb = u32::from_ne_bytes([c[0], c[1], c[2], c[3]]);
            [(argb >> 16) as u8, (argb >> 8) as u8, argb as u8, (argb >> 24) as u8]
        }
        None => [0; 4],
    }
}

pub(super) fn crop_indexed(
    indexed: &[u8], palette: &[u8], width: usize, height: usize, stride: usize, budget: usize,
) -> Option<Crop> {
    let colors = palette.len() / 4;
    if width == 0 || height == 0 || stride < width || !(1..=256).contains(&colors)
        || palette.len() % 4 != 0
        || (height - 1).checked_mul(stride)?.checked_add(width)? > indexed.len()
    {
        return None;
    }
    // For tiny rectangles avoid decoding unused palette entries. For normal
    // bitmap subtitles convert the bounded palette once, rather than once
    // for every pixel in both the crop scan and RGBA projection.
    if width.checked_mul(height)? < colors {
        return crop_with(indexed, width, height, stride, budget, |i| rgba(palette, i));
    }
    let mut table = [[0u8; 4]; 256];
    for (i, color) in table[..colors].iter_mut().enumerate() {
        *color = rgba(palette, i as u8);
    }
    crop_with(indexed, width, height, stride, budget, |i| table[i as usize])
}

fn crop_with(
    indexed: &[u8], width: usize, height: usize, stride: usize, budget: usize,
    mut pixel: impl FnMut(u8) -> [u8; 4],
) -> Option<Crop> {
    let (mut x0, mut y0, mut x1, mut y1) = (width, height, 0, 0);
    for y in 0..height {
        let row = &indexed[y * stride..y * stride + width];
        let Some(first) = row.iter().position(|&index| pixel(index)[3] != 0) else { continue };
        // Only the first and last opaque pixel affect the bounds. Never scan
        // the already-bounded interior or test the first pixel twice.
        let last = row[first + 1..].iter().rposition(|&index| pixel(index)[3] != 0)
            .map_or(first, |offset| first + 1 + offset);
        x0 = x0.min(first);
        y0 = y0.min(y);
        x1 = x1.max(last + 1);
        y1 = y1.max(y + 1);
    }
    if x1 <= x0 || y1 <= y0 { return None; }
    let bytes = (x1 - x0).checked_mul(y1 - y0)?.checked_mul(4)?;
    if bytes > budget { return None; }
    let mut rgba = Vec::with_capacity(bytes);
    for y in y0..y1 {
        for &index in &indexed[y * stride + x0..y * stride + x1] {
            rgba.extend_from_slice(&pixel(index));
        }
    }
    Some(Crop { x: x0, y: y0, width: x1 - x0, height: y1 - y0, rgba })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    // Verbatim original bounds scan and projection semantics, independent
    // of row endpoints and palette-table reuse.
    fn original(indexed: &[u8], palette: &[u8], width: usize, height: usize, stride: usize,
        budget: usize, visits: &Cell<usize>) -> Option<Crop> {
        let pixel = |index| { visits.set(visits.get() + 1); rgba(palette, index) };
        let (mut x0, mut y0, mut x1, mut y1) = (width, height, 0, 0);
        for y in 0..height {
            for (x, &index) in indexed[y * stride..y * stride + width].iter().enumerate() {
                if pixel(index)[3] != 0 {
                    x0 = x0.min(x); y0 = y0.min(y); x1 = x1.max(x+1); y1 = y1.max(y+1);
                }
            }
        }
        if x1 <= x0 || y1 <= y0 { return None; }
        let bytes = (x1-x0).checked_mul(y1-y0)?.checked_mul(4)?;
        if bytes > budget { return None; }
        let mut out = Vec::with_capacity(bytes);
        for y in y0..y1 {
            for &index in &indexed[y*stride+x0..y*stride+x1] { out.extend_from_slice(&pixel(index)); }
        }
        Some(Crop { x:x0,y:y0,width:x1-x0,height:y1-y0,rgba:out })
    }
    fn palette() -> Vec<u8> {
        // Alpha zero can still have nonzero RGB; included transparent pixels
        // must keep exact bytes, while out-of-range indices remain all zero.
        [0x00123456u32, 0x80402010, 0xff123456].into_iter().flat_map(u32::to_ne_bytes).collect()
    }

    #[test]
    fn row_bounds_and_indexed_projection_match_original() {
        let palette = palette();
        let old_visits = Cell::new(0);
        let mut seed = 40u32;
        for width in 1usize..=9 {
            for height in 1usize..=7 {
                for padding in 0..=3 {
                    let stride=width+padding;
                    for _ in 0..100 {
                        let mut indices=vec![0; stride*height];
                        for i in &mut indices {
                            seed=seed.wrapping_mul(1664525).wrapping_add(1013904223);
                            *i=(seed>>28) as u8;
                        }
                        for budget in [0, width*height*4-1, width*height*4] {
                            assert_eq!(crop_indexed(&indices,&palette,width,height,stride,budget),
                                original(&indices,&palette,width,height,stride,budget,&old_visits));
                        }
                    }
                }
            }
        }
        assert!(crop_indexed(&[0;6],&palette,2,3,2,24).is_none());
        assert!(crop_indexed(&[1;5],&palette,2,3,2,24).is_none());
        assert!(crop_indexed(&[1;6],&palette,2,3,1,24).is_none());
        assert!(crop_indexed(&[1;6],&palette[..7],2,3,2,24).is_none());
    }

    #[test]
    fn dense_rows_ignore_interior_for_bounds_and_preserve_every_pixel() {
        let (width,height)=(720,480);
        let indexed=vec![2; width*height];
        let palette=palette();
        let old_visits=Cell::new(0);
        let new_visits=Cell::new(0);
        let old=original(&indexed,&palette,width,height,width,usize::MAX,&old_visits).unwrap();
        let new=crop_with(&indexed,width,height,width,usize::MAX,|index| {
            new_visits.set(new_visits.get()+1); rgba(&palette,index)
        }).unwrap();
        assert_eq!(new,old);
        assert_eq!(old_visits.get(),2*width*height);
        assert_eq!(new_visits.get(),width*height+2*height);
        assert_eq!(crop_indexed(&indexed,&palette,width,height,width,usize::MAX),Some(old));
    }
}
