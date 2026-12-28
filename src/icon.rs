//! The app's icon, drawn rather than shipped: a rounded gradient tile with bars
//! like lines of text. The Windows build script uses this file too.

use std::io::Write;

use flate2::{Compression, Crc, write::ZlibEncoder};

type Rgba = [u8; 4];

/// The geometry scales with the size. Small sizes get two bars, not three, so
/// they stay legible in the taskbar.
fn draw(size: u32) -> Vec<Rgba> {
    let s = f64::from(size);
    let radius = (s * 0.22).max(2.0);
    let bar_height = (s * 0.085).round_ties_even().max(1.0);
    let spec: &[[f64; 3]] = if size < 20 {
        &[[0.34, 0.22, 0.78], [0.58, 0.22, 0.62]]
    } else {
        &[[0.35, 0.23, 0.77], [0.52, 0.23, 0.69], [0.69, 0.23, 0.58]]
    };
    let bars: Vec<[f64; 3]> =
        spec.iter().map(|bar| bar.map(|v| (v * s).round_ties_even())).collect();
    let far = s - 1.0 - radius;

    let mut out = Vec::with_capacity((size * size) as usize);
    for y in (0..size).map(f64::from) {
        let t = y / (s - 1.0).max(1.0);
        let mix = |from: f64, to: f64| (from + (to - from) * t) as u8;
        let tile = [mix(37.0, 124.0), mix(99.0, 58.0), mix(235.0, 237.0)];
        for x in (0..size).map(f64::from) {
            let on_bar = bars.iter().any(|&[top, left, right]| {
                (top..top + bar_height).contains(&y) && (left..right).contains(&x)
            });
            let [r, g, b] = if on_bar { [255; 3] } else { tile };
            let dx = (radius - x).max(x - far).max(0.0);
            let dy = (radius - y).max(y - far).max(0.0);
            let cover = (radius - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0);
            out.push([r, g, b, (cover * 255.0) as u8]);
        }
    }
    out
}

pub fn png(size: u32) -> Vec<u8> {
    let mut raw = ZlibEncoder::new(Vec::new(), Compression::best());
    for row in draw(size).chunks(size as usize) {
        // Each row starts with its filter: none. Writing to memory cannot fail.
        let _ = raw.write_all(&[0]);
        let _ = raw.write_all(row.as_flattened());
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |tag: &[u8; 4], data: &[u8]| {
        let mut crc = Crc::new();
        crc.update(tag);
        crc.update(data);
        out.extend((data.len() as u32).to_be_bytes());
        out.extend(tag);
        out.extend(data);
        out.extend(crc.sum().to_be_bytes());
    };
    let [w, h] = [size.to_be_bytes(); 2];
    chunk(b"IHDR", &[&w[..], &h[..], &[8, 6, 0, 0, 0]].concat());
    chunk(b"IDAT", &raw.finish().unwrap_or_default());
    chunk(b"IEND", b"");
    out
}

/// A 32-bit bitmap for an icon entry: only the 256 px one may safely be a PNG.
fn bitmap(size: u32) -> Vec<u8> {
    let mask_len = (size.div_ceil(32) * 4 * size) as usize;
    let mut out = Vec::new();
    // The height counts twice: the image, then its 1-bit mask.
    let planes_and_depth = 1 | 32 << 16;
    for field in [40, size, size * 2, planes_and_depth, 0, size * size * 4, 0, 0, 0, 0] {
        out.extend(field.to_le_bytes());
    }
    for row in draw(size).chunks(size as usize).rev() {
        out.extend(row.iter().flat_map(|[r, g, b, a]| [b, g, r, a]));
    }
    out.resize(out.len() + mask_len, 0);
    out
}

pub fn ico() -> Vec<u8> {
    const SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];
    let images = SIZES.map(|s| if s >= 256 { png(s) } else { bitmap(s) });
    let mut out = vec![0, 0, 1, 0, SIZES.len() as u8, 0];
    let mut offset = 6 + 16 * SIZES.len();
    for (size, image) in SIZES.iter().zip(&images) {
        let side = *size as u8; // 256 wraps to 0, which is how the format says 256
        out.extend([side, side, 0, 0, 1, 0, 32, 0]);
        out.extend((image.len() as u32).to_le_bytes());
        out.extend((offset as u32).to_le_bytes());
        offset += image.len();
    }
    out.extend(images.concat());
    out
}
