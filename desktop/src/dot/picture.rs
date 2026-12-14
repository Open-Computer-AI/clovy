//! Dot's pictures: what kind of image a download is, and the character picture ChatGPT's
//! editor saves, scaled up to the 512 pixels ChatGPT requires.
//!
//! Ports `image_kind`, `check_snapshot`, `snapshot_png`, `decode_png`, `premultiply`,
//! `scale`, `round_half_away` and `encode_png` from the removed `agent-hub/dot_chatgpt.py`; those are the
//! reference (they follow the bridge's own scaler, so a picture comes out the same).

use std::io::{Read, Write};

pub const SNAPSHOT_LIMIT: usize = 2 << 20;
pub const SNAPSHOT_MINIMUM: usize = 512;
pub const BAD_SNAPSHOT: &str = "The character picture must be a square PNG under 2 MiB";
const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

fn be16(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_be_bytes(
        data.get(at..at + 2)?.try_into().ok()?,
    )))
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

/// `image_kind`: the type and size of a PNG, JPEG or GIF.
pub fn image_kind(data: &[u8]) -> Option<(&'static str, u32, u32)> {
    if data.len() >= 24 && data.starts_with(SIGNATURE) && &data[12..16] == b"IHDR" {
        return Some(("image/png", be32(data, 16)?, be32(data, 20)?));
    }
    if data.len() >= 10 && (data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) {
        let width = u16::from_le_bytes([data[6], data[7]]);
        let height = u16::from_le_bytes([data[8], data[9]]);
        return Some(("image/gif", width.into(), height.into()));
    }
    if data.starts_with(b"\xff\xd8") {
        let mut at = 2;
        while at + 1 < data.len() {
            while at < data.len() && data[at] != 0xFF {
                at += 1;
            }
            while at < data.len() && data[at] == 0xFF {
                at += 1;
            }
            if at >= data.len() {
                break;
            }
            let marker = data[at];
            at += 1;
            if matches!(marker, 0xD8 | 0xD9 | 0x01 | 0xD0..=0xD7) {
                continue;
            }
            if at + 2 > data.len() {
                break;
            }
            let length = be16(data, at)? as usize;
            if length < 2 || at + length > data.len() {
                break;
            }
            if (0xC0..=0xCF).contains(&marker)
                && !matches!(marker, 0xC4 | 0xC8 | 0xCC)
                && at + 7 <= data.len()
            {
                return Some(("image/jpeg", be16(data, at + 5)?, be16(data, at + 3)?));
            }
            at += length;
        }
    }
    None
}

/// `check_snapshot`: a square PNG of 64 to 2048 pixels, under 2 MiB.
pub fn check_snapshot(data: &[u8]) -> Result<(), &'static str> {
    if data.is_empty() || data.len() > SNAPSHOT_LIMIT {
        return Err(BAD_SNAPSHOT);
    }
    match image_kind(data) {
        Some(("image/png", width, height)) if width == height && (64..=2048).contains(&width) => {
            Ok(())
        }
        _ => Err(BAD_SNAPSHOT),
    }
}

/// `snapshot_png`: a smaller picture scaled up to 512 pixels; one that large already as it is.
pub fn snapshot_png(data: &[u8]) -> Result<Vec<u8>, &'static str> {
    check_snapshot(data)?;
    if image_kind(data).is_some_and(|(_, width, _)| width as usize >= SNAPSHOT_MINIMUM) {
        return Ok(data.to_vec());
    }
    let (width, _, pixels) = decode_png(data)?;
    Ok(encode_png(
        SNAPSHOT_MINIMUM,
        &scale(&premultiply(&pixels), width, SNAPSHOT_MINIMUM),
    ))
}

/// `decode_png`: an 8-bit, non-interlaced PNG as straight-alpha RGBA rows.
pub fn decode_png(data: &[u8]) -> Result<(usize, usize, Vec<u8>), &'static str> {
    decode(data).ok_or(BAD_SNAPSHOT)
}

fn decode(data: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    let mut at = 8;
    let mut idat = Vec::new();
    let mut palette: Option<Vec<&[u8]>> = None;
    let mut transparency: Option<&[u8]> = None;
    let mut header: Option<(usize, usize, u8, u8, u8)> = None;
    while at + 8 <= data.len() {
        let length = be32(data, at)? as usize;
        let kind = &data[at + 4..at + 8];
        let start = (at + 8).min(data.len());
        let body = &data[start..at.saturating_add(8).saturating_add(length).min(data.len())];
        at = at.saturating_add(12).saturating_add(length);
        match kind {
            b"IHDR" => {
                if body.len() != 13 {
                    return None;
                }
                header = Some((
                    be32(body, 0)? as usize,
                    be32(body, 4)? as usize,
                    body[8],
                    body[9],
                    body[12],
                ));
            }
            b"PLTE" => palette = Some(body.chunks(3).collect()),
            b"tRNS" => transparency = Some(body),
            b"IDAT" => idat.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
    }
    let (width, height, depth, color, interlace) = header?;
    let channels = match color {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    let empty_palette = palette.as_ref().is_none_or(Vec::is_empty);
    if depth != 8 || interlace != 0 || (color == 3 && empty_palette) {
        return None;
    }
    if !(1..=2048).contains(&width) || !(1..=2048).contains(&height) {
        return None;
    }
    let stride = width * channels;
    let wanted = height * (stride + 1);
    let mut raw = Vec::with_capacity(wanted);
    flate2::read::ZlibDecoder::new(idat.as_slice())
        .take(wanted as u64)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() < wanted {
        return None;
    }
    let mut previous = vec![0u8; stride];
    let mut pixels = vec![0u8; width * height * 4];
    for y in 0..height {
        let start = y * (stride + 1);
        let filter = raw[start];
        let mut line = raw[start + 1..start + 1 + stride].to_vec();
        for i in 0..stride {
            let left = if i >= channels {
                u32::from(line[i - channels])
            } else {
                0
            };
            let up = u32::from(previous[i]);
            let corner = if i >= channels {
                u32::from(previous[i - channels])
            } else {
                0
            };
            let add = match filter {
                0 => 0,
                1 => left,
                2 => up,
                3 => (left + up) >> 1,
                4 => {
                    let p = left as i64 + up as i64 - corner as i64;
                    let (pa, pb, pc) = (
                        (p - left as i64).abs(),
                        (p - up as i64).abs(),
                        (p - corner as i64).abs(),
                    );
                    if pa <= pb && pa <= pc {
                        left
                    } else if pb <= pc {
                        up
                    } else {
                        corner
                    }
                }
                _ => return None,
            };
            line[i] = ((u32::from(line[i]) + add) & 0xFF) as u8;
        }
        let mut out = y * width * 4;
        for x in 0..width {
            let p = x * channels;
            let pixel: [u8; 4] = match color {
                6 => [line[p], line[p + 1], line[p + 2], line[p + 3]],
                2 => {
                    let (r, g, b) = (line[p], line[p + 1], line[p + 2]);
                    let clear = transparency.is_some_and(|t| {
                        t.len() >= 6
                            && be16(t, 0) == Some(r.into())
                            && be16(t, 2) == Some(g.into())
                            && be16(t, 4) == Some(b.into())
                    });
                    [r, g, b, if clear { 0 } else { 255 }]
                }
                0 => {
                    let v = line[p];
                    let clear =
                        transparency.is_some_and(|t| t.len() >= 2 && be16(t, 0) == Some(v.into()));
                    [v, v, v, if clear { 0 } else { 255 }]
                }
                4 => [line[p], line[p], line[p], line[p + 1]],
                _ => {
                    let index = usize::from(line[p]);
                    let entries = palette.as_ref()?;
                    let (r, g, b) = match entries.get(index) {
                        Some([r, g, b]) => (*r, *g, *b),
                        Some(_) => return None,
                        None => (0, 0, 0),
                    };
                    let alpha = transparency
                        .and_then(|t| t.get(index).copied())
                        .unwrap_or(255);
                    [r, g, b, alpha]
                }
            };
            pixels[out..out + 4].copy_from_slice(&pixel);
            out += 4;
        }
        previous = line;
    }
    Some((width, height, pixels))
}

/// `premultiply`: straight alpha to Go's premultiplied RGBA, as `draw.Draw` converts it.
pub fn premultiply(pixels: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; pixels.len()];
    for (at, pixel) in pixels.chunks_exact(4).enumerate() {
        let alpha = u64::from(pixel[3]) * 0x101;
        for c in 0..3 {
            out[at * 4 + c] = ((u64::from(pixel[c]) * 0x101 * alpha / 0xFFFF) >> 8) as u8;
        }
        out[at * 4 + 3] = pixel[3];
    }
    out
}

/// `round_half_away`: Go's `math.Round`, halves away from zero.
fn round_half_away(value: f64) -> f64 {
    let mut whole = value.abs().floor();
    if value.abs() - whole >= 0.5 {
        whole += 1.0;
    }
    if value >= 0.0 {
        whole
    } else {
        -whole
    }
}

/// `scale`: a square premultiplied image of `n` pixels resized bilinearly to `size` (the
/// bridge's `clovyScale`).
pub fn scale(source: &[u8], n: usize, size: usize) -> Vec<u8> {
    let mut out = vec![0u8; size * size * 4];
    let ratio = n as f64 / size as f64;
    let clamp: Vec<usize> = (-1..=n as i64)
        .map(|v| v.clamp(0, n as i64 - 1) as usize)
        .collect();
    let index = |v: i64| clamp[(v + 1) as usize];
    let columns: Vec<(usize, usize, f64)> = (0..size)
        .map(|x| {
            let sx = (x as f64 + 0.5) * ratio - 0.5;
            let x0 = sx.floor();
            (index(x0 as i64) * 4, index(x0 as i64 + 1) * 4, sx - x0)
        })
        .collect();
    for y in 0..size {
        let sy = (y as f64 + 0.5) * ratio - 0.5;
        let y0 = sy.floor();
        let fy = sy - y0;
        let top_row = index(y0 as i64) * n * 4;
        let bottom_row = index(y0 as i64 + 1) * n * 4;
        let mut at = y * size * 4;
        for (left, right, fx) in &columns {
            for c in 0..4 {
                let value = |row: usize| {
                    f64::from(source[row + left + c]) * (1.0 - fx)
                        + f64::from(source[row + right + c]) * fx
                };
                let (top, bottom) = (value(top_row), value(bottom_row));
                out[at + c] = round_half_away(top * (1.0 - fy) + bottom * fy) as u8;
            }
            at += 4;
        }
    }
    out
}

fn chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = (body.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    let mut crc = flate2::Crc::new();
    crc.update(kind);
    crc.update(body);
    out.extend_from_slice(&crc.sum().to_be_bytes());
    out
}

/// `encode_png`: a premultiplied RGBA image of `size` pixels as Go's `png.Encode` writes an
/// `*image.RGBA`: RGB when every pixel is opaque, else straight-alpha RGBA.
pub fn encode_png(size: usize, premultiplied: &[u8]) -> Vec<u8> {
    let opaque = premultiplied.chunks_exact(4).all(|pixel| pixel[3] == 255);
    let mut rows = Vec::with_capacity(size * (size * 4 + 1));
    for y in 0..size {
        rows.push(0);
        let start = y * size * 4;
        for pixel in premultiplied[start..start + size * 4].chunks_exact(4) {
            let (r, g, b, a) = (pixel[0], pixel[1], pixel[2], pixel[3]);
            if opaque {
                rows.extend_from_slice(&[r, g, b]);
            } else if a == 0 {
                rows.extend_from_slice(&[0, 0, 0, 0]);
            } else if a == 255 {
                rows.extend_from_slice(&[r, g, b, a]);
            } else {
                let straight = |v: u8| ((u32::from(v) * 0xFFFF / u32::from(a)) >> 8).min(255) as u8;
                rows.extend_from_slice(&[straight(r), straight(g), straight(b), a]);
            }
        }
    }
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&(size as u32).to_be_bytes());
    header.extend_from_slice(&(size as u32).to_be_bytes());
    header.extend_from_slice(&[8, if opaque { 2 } else { 6 }, 0, 0, 0]);
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    let _ = encoder.write_all(&rows);
    let compressed = encoder.finish().unwrap_or_default();
    let mut out = SIGNATURE.to_vec();
    out.extend(chunk(b"IHDR", &header));
    out.extend(chunk(b"IDAT", &compressed));
    out.extend(chunk(b"IEND", b""));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scaling_matches_the_bridge() {
        // A 2 pixel image doubled: bilinear on premultiplied colors with clamped edges.
        let source = premultiply(&[255, 0, 0, 255, 0, 0, 255, 128].repeat(2));
        let out = scale(&source, 2, 4);
        assert_eq!(out[0..4], [255, 0, 0, 255]);
        assert_eq!(out[4..8], [191, 0, 32, 223]);
        assert_eq!(out[12..16], source[4..8]);
        let (width, height, pixels) = decode_png(&encode_png(4, &out)).unwrap();
        assert_eq!((width, height, pixels.len()), (4, 4, 64));
        let big = snapshot_png(&encode_png(512, &vec![0u8; 512 * 512 * 4])).unwrap();
        assert_eq!(&big[..8], SIGNATURE);
    }

    #[test]
    fn a_small_character_picture_is_scaled_to_512_and_read_back() {
        let picture = encode_png(64, &[200, 100, 50, 255].repeat(64 * 64));
        assert_eq!(image_kind(&picture), Some(("image/png", 64, 64)));
        let scaled = snapshot_png(&picture).unwrap();
        assert_eq!(image_kind(&scaled), Some(("image/png", 512, 512)));
        let (_, _, pixels) = decode_png(&scaled).unwrap();
        assert_eq!(pixels[..4], [200, 100, 50, 255]);
        // Translucent pixels keep their straight colours through an RGBA round trip.
        let mut translucent = [10u8, 20, 30, 255].repeat(64 * 64);
        translucent[3] = 128;
        let encoded = encode_png(64, &premultiply(&translucent));
        let (_, _, back) = decode_png(&encoded).unwrap();
        assert_eq!(back[3], 128);
        assert_eq!(back[4..8], [10, 20, 30, 255]);
    }

    #[test]
    fn pictures_that_are_not_what_they_claim_are_refused() {
        // Not square, too small, not a PNG, a truncated stream.
        assert_eq!(
            check_snapshot(&encode_png(32, &[0; 32 * 32 * 4])),
            Err(BAD_SNAPSHOT)
        );
        assert_eq!(check_snapshot(b""), Err(BAD_SNAPSHOT));
        assert_eq!(check_snapshot(b"GIF89a\x40\x00\x40\x00"), Err(BAD_SNAPSHOT));
        let mut cut = encode_png(64, &[1; 64 * 64 * 4]);
        cut.truncate(60);
        cut.extend_from_slice(b"\0\0\0\0IEND\xaeB`\x82");
        assert_eq!(decode_png(&cut), Err(BAD_SNAPSHOT));
        // A stream that claims more than it holds (a decompression bomb is capped too).
        let mut header = SIGNATURE.to_vec();
        let mut ihdr = 2048u32.to_be_bytes().to_vec();
        ihdr.extend(2048u32.to_be_bytes());
        ihdr.extend([8, 6, 0, 0, 0]);
        header.extend(chunk(b"IHDR", &ihdr));
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&vec![0u8; 20 << 20]).unwrap();
        header.extend(chunk(b"IDAT", &encoder.finish().unwrap()));
        assert!(decode_png(&header).is_ok());
        // 16-bit and interlaced pictures are not read.
        let mut deep = encode_png(64, &[1; 64 * 64 * 4]);
        deep[24] = 16;
        assert_eq!(decode_png(&deep), Err(BAD_SNAPSHOT));
    }

    #[test]
    fn kinds_and_sizes_of_png_gif_and_jpeg() {
        assert_eq!(
            image_kind(b"GIF87a\x02\x00\x03\x00rest"),
            Some(("image/gif", 2, 3))
        );
        // SOI, an APP0 segment, then SOF0 with height 0x0102 and width 0x0304.
        let jpeg =
            b"\xff\xd8\xff\xe0\x00\x04ab\xff\xc0\x00\x0b\x08\x01\x02\x03\x04\x01\x01\x11\x00";
        assert_eq!(image_kind(jpeg), Some(("image/jpeg", 0x0304, 0x0102)));
        assert_eq!(image_kind(b"\xff\xd8\xff"), None);
        assert_eq!(image_kind(b"<svg/>"), None);
    }
}
