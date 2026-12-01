//! The BookReader Server icon (the status page's logo: a white open book on a rounded orange square),
//! drawn at any size so the tray icon is sharp at every display scale.

pub const ACCENT: [u8; 3] = [0xff, 0x6b, 0x3d];
pub const GREY: [u8; 3] = [0x8e, 0x8e, 0x93];

/// Is (x, y), in the logo's 32×32 grid, on the book? (`M5 6h7a4 4 0 0 1 4 4v16a3 3 0 0 0-3-3H5z` and its mirror.)
/// The pages are pulled apart by a thin spine so it reads as a book at 16 px.
fn on_book(x: f32, y: f32) -> bool {
    const SPINE: f32 = 1.1;
    let x = if x > 16.0 { 32.0 - x } else { x } + SPINE;
    if !(5.0..=16.0).contains(&x) {
        return false;
    }
    let top = if x <= 12.0 { 6.0 } else { 10.0 - (16.0 - (x - 12.0).powi(2)).max(0.0).sqrt() };
    let bottom = if x <= 13.0 { 23.0 } else { 26.0 - (9.0 - (x - 13.0).powi(2)).max(0.0).sqrt() };
    y >= top && y <= bottom
}

fn on_square(x: f32, y: f32, inset: f32, radius: f32) -> bool {
    let (lo, hi) = (inset, 32.0 - inset);
    if x < lo || x > hi || y < lo || y > hi {
        return false;
    }
    let cx = x.clamp(lo + radius, hi - radius);
    let cy = y.clamp(lo + radius, hi - radius);
    (x - cx).powi(2) + (y - cy).powi(2) <= radius * radius
}

/// RGBA pixels, `size`×`size`, with the book drawn larger at small sizes so it stays readable.
pub fn rgba(size: u32, color: [u8; 3]) -> Vec<u8> {
    let book_scale = if size <= 24 { 0.8 } else { 0.66 };
    let inset = if size <= 24 { 0.5 } else { 1.5 };
    const N: u32 = 4; // 4×4 samples per pixel
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let (mut r, mut g, mut b, mut a) = (0f32, 0f32, 0f32, 0f32);
            for sy in 0..N {
                for sx in 0..N {
                    let x = (px as f32 + (sx as f32 + 0.5) / N as f32) / size as f32 * 32.0;
                    let y = (py as f32 + (sy as f32 + 0.5) / N as f32) / size as f32 * 32.0;
                    if !on_square(x, y, inset, 7.0) {
                        continue;
                    }
                    let (bx, by) = ((x - 16.0) / book_scale + 16.0, (y - 16.5) / book_scale + 16.0);
                    let c = if on_book(bx, by) { [255, 255, 255] } else { color };
                    r += c[0] as f32;
                    g += c[1] as f32;
                    b += c[2] as f32;
                    a += 1.0;
                }
            }
            if a == 0.0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                out.extend_from_slice(&[(r / a) as u8, (g / a) as u8, (b / a) as u8, (a / (N * N) as f32 * 255.0).round() as u8]);
            }
        }
    }
    out
}

/// A Windows .ico with every size Explorer and the Start menu ask for.
pub fn ico() -> Vec<u8> {
    use image::codecs::ico::{IcoEncoder, IcoFrame};
    let frames: Vec<IcoFrame> = [16u32, 20, 24, 32, 40, 48, 64, 128, 256]
        .iter()
        .map(|&s| IcoFrame::as_png(&rgba(s, ACCENT), s, s, image::ExtendedColorType::Rgba8).expect("icon frame"))
        .collect();
    let mut out = Vec::new();
    IcoEncoder::new(&mut out).encode_images(&frames).expect("icon");
    out
}
