//! Software renderer for the tray icon (PureBattery replacement).
//!
//! No GDI fonts, no bitmaps on disk: the battery percentage is drawn straight
//! into an ARGB pixel buffer from a built-in 3×5 digit font, stretched to the
//! requested icon size with 4×4 supersampling for smooth edges.  Because the
//! renderer is pure Rust it is unit-testable (and previewable as a PNG) on any
//! OS; only the final `CreateIconIndirect` hand-off lives in `win.rs`.
//!
//! Colour rules (taskbar): charging → green, discharging above the low
//! threshold → white, discharging at/below it → red.  Defaults match the
//! PureBattery colours the user was running.

/// 3 columns × 5 rows, row-major, 1 = ink.
const GLYPHS: [[u8; 15]; 10] = [
    [1,1,1, 1,0,1, 1,0,1, 1,0,1, 1,1,1], // 0
    [0,1,0, 1,1,0, 0,1,0, 0,1,0, 1,1,1], // 1
    [1,1,1, 0,0,1, 1,1,1, 1,0,0, 1,1,1], // 2
    [1,1,1, 0,0,1, 1,1,1, 0,0,1, 1,1,1], // 3
    [1,0,1, 1,0,1, 1,1,1, 0,0,1, 0,0,1], // 4
    [1,1,1, 1,0,0, 1,1,1, 0,0,1, 1,1,1], // 5
    [1,1,1, 1,0,0, 1,1,1, 1,0,1, 1,1,1], // 6
    [1,1,1, 0,0,1, 0,0,1, 0,0,1, 0,0,1], // 7
    [1,1,1, 1,0,1, 1,1,1, 1,0,1, 1,1,1], // 8
    [1,1,1, 1,0,1, 1,1,1, 0,0,1, 1,1,1], // 9
];

/// Pick the text colour (0xRRGGBB) for the current state.
pub fn pick_color(pct: u8, ac_charging: bool, low_threshold: u8, charging_rgb: u32, discharging_rgb: u32, low_rgb: u32) -> u32 {
    if ac_charging {
        charging_rgb
    } else if pct <= low_threshold {
        low_rgb
    } else {
        discharging_rgb
    }
}

/// Text shown for a percentage (0..=100); anything else renders as "--".
pub fn label(pct: u8) -> String {
    if pct <= 100 { pct.to_string() } else { "--".to_string() }
}

/// Render `text` (digits and '-') into a `size`×`size` straight-alpha ARGB
/// buffer (0xAARRGGBB, row-major, top-left origin).
pub fn render(text: &str, rgb: u32, size: usize) -> Vec<u32> {
    let mut out = vec![0u32; size * size];
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len().max(1);
    let sz = size as f32;
    let margin = (sz * 0.04).max(0.0);
    let gap = if n > 1 { (sz * 0.06).max(1.0) } else { 0.0 };
    let avail_w = sz - 2.0 * margin - gap * (n as f32 - 1.0);
    let glyph_w = avail_w / n as f32;
    let glyph_h = sz - 2.0 * margin;
    const SS: usize = 4; // supersamples per axis
    let (r, g, b) = ((rgb >> 16) & 0xFF, (rgb >> 8) & 0xFF, rgb & 0xFF);

    for py in 0..size {
        for px in 0..size {
            let mut hits = 0u32;
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = px as f32 + (sx as f32 + 0.5) / SS as f32;
                    let y = py as f32 + (sy as f32 + 0.5) / SS as f32;
                    if ink_at(&chars, x, y, margin, glyph_w, glyph_h, gap) {
                        hits += 1;
                    }
                }
            }
            if hits > 0 {
                let a = (hits * 255 + (SS * SS) as u32 / 2) / (SS * SS) as u32;
                out[py * size + px] = (a << 24) | (r << 16) | (g << 8) | b;
            }
        }
    }
    out
}

fn ink_at(chars: &[char], x: f32, y: f32, margin: f32, gw: f32, gh: f32, gap: f32) -> bool {
    if y < margin || y >= margin + gh || x < margin {
        return false;
    }
    let rel = x - margin;
    let pitch = gw + gap;
    let idx = (rel / pitch) as usize;
    if idx >= chars.len() {
        return false;
    }
    let local = rel - idx as f32 * pitch;
    if local >= gw {
        return false; // in the gap
    }
    let col = ((local / gw) * 3.0) as usize;
    let row = (((y - margin) / gh) * 5.0) as usize;
    let (col, row) = (col.min(2), row.min(4));
    match chars[idx] {
        c @ '0'..='9' => GLYPHS[c as usize - '0' as usize][row * 3 + col] == 1,
        '-' => row == 2,
        _ => false,
    }
}

/// Convert ARGB u32 pixels to the little-endian BGRA byte order Windows wants.
pub fn to_bgra_bytes(px: &[u32]) -> Vec<u8> {
    let mut v = Vec::with_capacity(px.len() * 4);
    for p in px {
        v.extend_from_slice(&p.to_le_bytes()); // 0xAARRGGBB LE = B,G,R,A
    }
    v
}

/// Minimal PNG writer (stored/uncompressed deflate) for `debug-icon` previews.
pub fn write_png(path: &std::path::Path, px: &[u32], w: usize, h: usize, scale: usize, bg: u32) -> std::io::Result<()> {
    let (ow, oh) = (w * scale, h * scale);
    let mut raw = Vec::with_capacity((ow * 3 + 1) * oh);
    for y in 0..oh {
        raw.push(0);
        for x in 0..ow {
            let p = px[(y / scale) * w + x / scale];
            let a = (p >> 24) as u32;
            let mix = |fg: u32, bgc: u32| ((fg * a + bgc * (255 - a)) / 255) as u8;
            raw.push(mix((p >> 16) & 0xFF, (bg >> 16) & 0xFF));
            raw.push(mix((p >> 8) & 0xFF, (bg >> 8) & 0xFF));
            raw.push(mix(p & 0xFF, bg & 0xFF));
        }
    }
    let mut z = vec![0x78, 0x01];
    let mut i = 0;
    while i < raw.len() {
        let n = (raw.len() - i).min(65535);
        z.push(if i + n == raw.len() { 1 } else { 0 });
        z.extend_from_slice(&(n as u16).to_le_bytes());
        z.extend_from_slice(&(!(n as u16)).to_le_bytes());
        z.extend_from_slice(&raw[i..i + n]);
        i += n;
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut chunk = |kind: &[u8; 4], data: &[u8]| {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        png.extend_from_slice(&body);
        png.extend_from_slice(&crc32(&body).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(ow as u32).to_be_bytes());
    ihdr.extend_from_slice(&(oh as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    std::fs::write(path, png)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ink(px: &[u32]) -> usize {
        px.iter().filter(|p| (**p >> 24) > 0).count()
    }

    #[test]
    fn color_rules() {
        let (g, w, r) = (0x22C55E, 0xF8FAFC, 0xEF4444);
        assert_eq!(pick_color(50, true, 30, g, w, r), g); // charging wins, even if low
        assert_eq!(pick_color(10, true, 30, g, w, r), g);
        assert_eq!(pick_color(31, false, 30, g, w, r), w);
        assert_eq!(pick_color(30, false, 30, g, w, r), r); // ≤ threshold is red
        assert_eq!(pick_color(5, false, 30, g, w, r), r);
    }

    #[test]
    fn renders_in_bounds_with_requested_colour() {
        for size in [16usize, 20, 24, 32, 48] {
            let px = render("85", 0x22C55E, size);
            assert_eq!(px.len(), size * size);
            assert!(ink(&px) > size, "size {size} should have visible ink");
            for p in px.iter().filter(|p| (**p >> 24) > 0) {
                assert_eq!(p & 0x00FF_FFFF, 0x22C55E);
            }
        }
    }

    #[test]
    fn different_numbers_render_differently() {
        let a = render("85", 0xFFFFFF, 16);
        let b = render("86", 0xFFFFFF, 16);
        let c = render("100", 0xFFFFFF, 16);
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert!(ink(&c) > 0);
    }

    #[test]
    fn single_digit_is_centred_wide() {
        let px = render("7", 0xFFFFFF, 16);
        // a lone digit uses the full width, not a corner
        let cols: Vec<usize> = (0..16).filter(|&x| (0..16).any(|y| px[y * 16 + x] >> 24 > 0)).collect();
        assert!(cols.first().unwrap() <= &1 && cols.last().unwrap() >= &14);
    }

    #[test]
    fn label_and_bgra() {
        assert_eq!(label(7), "7");
        assert_eq!(label(100), "100");
        assert_eq!(label(255), "--");
        assert_eq!(to_bgra_bytes(&[0xFF11_2233]), vec![0x33, 0x22, 0x11, 0xFF]);
    }
}

/// CRC-32 (IEEE) for PNG chunks; local so this file has no dependency on the rest of the crate
/// (it is compiled into both the daemon's tests and the tray applet).
fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}
