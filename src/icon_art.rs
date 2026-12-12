//! App icon artwork, rendered procedurally from signed distance fields (no assets, no deps).
//! Shared by the window icon (`ui::icon`) and by `build.rs` (which embeds an .ico in the exe),
//! so it must stay dependency free.
#![allow(dead_code)]

type V = (f32, f32);

fn len(v: V) -> f32 {
    (v.0 * v.0 + v.1 * v.1).sqrt()
}
fn sub(a: V, b: V) -> V {
    (a.0 - b.0, a.1 - b.1)
}
fn dot(a: V, b: V) -> f32 {
    a.0 * b.0 + a.1 * b.1
}
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}
fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn sd_round_box(p: V, c: V, half: V, r: f32) -> f32 {
    let q = ((p.0 - c.0).abs() - (half.0 - r), (p.1 - c.1).abs() - (half.1 - r));
    len((q.0.max(0.0), q.1.max(0.0))) + q.0.max(q.1).min(0.0) - r
}

fn sd_capsule(p: V, a: V, b: V, r: f32) -> f32 {
    let pa = sub(p, a);
    let ba = sub(b, a);
    let h = (dot(pa, ba) / dot(ba, ba)).clamp(0.0, 1.0);
    len((pa.0 - ba.0 * h, pa.1 - ba.1 * h)) - r
}

/// Triangle SDF (Inigo Quilez), negative inside.
fn sd_triangle(p: V, p0: V, p1: V, p2: V) -> f32 {
    let (e0, e1, e2) = (sub(p1, p0), sub(p2, p1), sub(p0, p2));
    let (v0, v1, v2) = (sub(p, p0), sub(p, p1), sub(p, p2));
    let c = |v: V, e: V| {
        let t = (dot(v, e) / dot(e, e)).clamp(0.0, 1.0);
        (v.0 - e.0 * t, v.1 - e.1 * t)
    };
    let (q0, q1, q2) = (c(v0, e0), c(v1, e1), c(v2, e2));
    let s = (e0.0 * e2.1 - e0.1 * e2.0).signum();
    let d0 = (dot(q0, q0), s * (v0.0 * e0.1 - v0.1 * e0.0));
    let d1 = (dot(q1, q1), s * (v1.0 * e1.1 - v1.1 * e1.0));
    let d2 = (dot(q2, q2), s * (v2.0 * e2.1 - v2.1 * e2.0));
    let d = (d0.0.min(d1.0).min(d2.0), d0.1.min(d1.1).min(d2.1));
    -d.0.sqrt() * d.1.signum()
}

/// Download arrow (rounded stem + rounded head) in unit coordinates; negative inside.
fn arrow(p: V) -> f32 {
    let stem = sd_round_box(p, (0.5, 0.325), (0.082, 0.185), 0.04);
    // Rounded head: inflate a shrunken triangle.
    let r = 0.035;
    let head = sd_triangle(p, (0.5, 0.70 - r), (0.255 + r, 0.425), (0.745 - r, 0.425)) - r;
    stem.min(head)
}

/// Tray (U shape) under the arrow.
fn tray(p: V) -> f32 {
    let r = 0.034;
    let (l, rr) = (0.265, 0.735);
    let y = 0.80;
    let bottom = sd_capsule(p, (l, y), (rr, y), r);
    let left = sd_capsule(p, (l, y), (l, 0.70), r);
    let right = sd_capsule(p, (rr, y), (rr, 0.70), r);
    bottom.min(left).min(right)
}

/// Renders the icon as straight-alpha RGBA, `size` x `size`.
pub fn render(size: u32) -> Vec<u8> {
    let s = size as f32;
    let mut out = vec![0u8; (size * size * 4) as usize];
    for py in 0..size {
        for px in 0..size {
            let p: V = ((px as f32 + 0.5) / s, (py as f32 + 0.5) / s);
            let cov = |d: f32| (0.5 - d * s).clamp(0.0, 1.0);

            // Background: rounded square with a diagonal violet -> cyan gradient.
            let bg_d = sd_round_box(p, (0.5, 0.5), (0.47, 0.47), 0.215);
            let a_bg = cov(bg_d);
            if a_bg <= 0.0 {
                continue;
            }
            let t = ((p.0 + p.1) * 0.5).clamp(0.0, 1.0);
            let mut c = [lerp(0.36, 0.05, t), lerp(0.27, 0.78, t), lerp(1.00, 0.95, t)];
            // Soft light from the top-left and a darker rim at the bottom for depth.
            let glow = (1.0 - len(sub(p, (0.28, 0.12))) / 0.85).clamp(0.0, 1.0);
            let shade = smooth(0.62, 1.0, p.1) * 0.22;
            for ch in c.iter_mut() {
                *ch = (*ch + glow * glow * 0.22) * (1.0 - shade);
            }

            // Drop shadow of the glyphs.
            let sp = (p.0, p.1 - 0.018);
            let sh = (1.0 - smooth(-0.005, 0.045, arrow(sp).min(tray(sp)))) * 0.30;
            for ch in c.iter_mut() {
                *ch *= 1.0 - sh;
            }

            // Tray (slightly translucent white) then the arrow (white with a faint cool gradient).
            let a_tray = cov(tray(p)) * 0.92;
            for ch in c.iter_mut() {
                *ch = lerp(*ch, 1.0, a_tray);
            }
            let a_arrow = cov(arrow(p));
            let g = smooth(0.15, 0.70, p.1);
            let arrow_col = [lerp(1.0, 0.86, g), lerp(1.0, 0.94, g), 1.0];
            for (ch, ac) in c.iter_mut().zip(arrow_col) {
                *ch = lerp(*ch, ac, a_arrow);
            }

            // Subtle top gloss.
            let gloss = (1.0 - smooth(0.0, 0.5, p.1)) * 0.10;
            for ch in c.iter_mut() {
                *ch = lerp(*ch, 1.0, gloss);
            }

            let i = ((py * size + px) * 4) as usize;
            for k in 0..3 {
                out[i + k] = (c[k].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
            out[i + 3] = (a_bg * 255.0 + 0.5) as u8;
        }
    }
    out
}

/// Builds a multi-size .ico (32-bit BMP entries, readable by every Windows version).
pub fn ico(sizes: &[u32]) -> Vec<u8> {
    let images: Vec<(u32, Vec<u8>)> = sizes
        .iter()
        .map(|&n| {
            let rgba = render(n);
            let mut dib = Vec::new();
            dib.extend_from_slice(&40u32.to_le_bytes());
            dib.extend_from_slice(&(n as i32).to_le_bytes());
            dib.extend_from_slice(&((n * 2) as i32).to_le_bytes()); // XOR + AND mask heights
            dib.extend_from_slice(&1u16.to_le_bytes());
            dib.extend_from_slice(&32u16.to_le_bytes());
            dib.extend_from_slice(&[0u8; 24]);
            for y in (0..n).rev() {
                for x in 0..n {
                    let i = ((y * n + x) * 4) as usize;
                    dib.extend_from_slice(&[rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
                }
            }
            let mask_row = (n.div_ceil(32) * 4) as usize;
            dib.extend(std::iter::repeat(0u8).take(mask_row * n as usize));
            (n, dib)
        })
        .collect();

    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (n, dib) in &images {
        let dim = if *n >= 256 { 0 } else { *n as u8 };
        out.extend_from_slice(&[dim, dim, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(dib.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += dib.len() as u32;
    }
    for (_, dib) in &images {
        out.extend_from_slice(dib);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }

    /// Minimal PNG writer (stored deflate) used only to preview the artwork.
    fn png(rgba: &[u8], n: u32) -> Vec<u8> {
        let mut raw = Vec::new();
        for y in 0..n as usize {
            raw.push(0);
            raw.extend_from_slice(&rgba[y * n as usize * 4..(y + 1) * n as usize * 4]);
        }
        let mut z = vec![0x78, 0x01];
        let chunks: Vec<&[u8]> = raw.chunks(65535).collect();
        for (i, ch) in chunks.iter().enumerate() {
            z.push(u8::from(i + 1 == chunks.len()));
            z.extend_from_slice(&(ch.len() as u16).to_le_bytes());
            z.extend_from_slice(&(!(ch.len() as u16)).to_le_bytes());
            z.extend_from_slice(ch);
        }
        let (mut a, mut b) = (1u32, 0u32);
        for &x in &raw {
            a = (a + x as u32) % 65521;
            b = (b + a) % 65521;
        }
        z.extend_from_slice(&((b << 16) | a).to_be_bytes());
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut chunk = |kind: &[u8; 4], data: &[u8]| {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let mut body = kind.to_vec();
            body.extend_from_slice(data);
            out.extend_from_slice(&body);
            out.extend_from_slice(&crc32(&body).to_be_bytes());
        };
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&n.to_be_bytes());
        ihdr.extend_from_slice(&n.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(b"IHDR", &ihdr);
        chunk(b"IDAT", &z);
        chunk(b"IEND", &[]);
        out
    }

    #[test]
    fn render_is_sane() {
        for n in [16u32, 32, 256] {
            let px = render(n);
            assert_eq!(px.len(), (n * n * 4) as usize);
            assert_eq!(px[3], 0, "corner is transparent");
            let mid = ((n / 2 * n + n / 2) * 4 + 3) as usize;
            assert_eq!(px[mid], 255, "centre is opaque");
        }
    }

    #[test]
    fn ico_header_is_valid() {
        let data = ico(&[16, 32, 256]);
        assert_eq!(&data[..6], &[0, 0, 1, 0, 3, 0]);
        assert_eq!(data[6 + 16 * 2], 0, "256px entry encodes width as 0");
    }

    /// `ICON_PREVIEW_DIR=<dir> cargo test icon_preview` writes PNG previews for eyeballing.
    #[test]
    fn icon_preview() {
        let Ok(dir) = std::env::var("ICON_PREVIEW_DIR") else { return };
        for n in [256u32, 48, 16] {
            std::fs::write(format!("{dir}/icon_{n}.png"), png(&render(n), n)).unwrap();
        }
    }
}
