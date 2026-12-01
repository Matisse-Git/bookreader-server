//! PDF pages are rendered to images on the server with PDFium (pdfium.dll ships next to the exe).
use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use pdfium_render::prelude::*;
use std::path::Path;
use std::sync::OnceLock;

static PDFIUM: OnceLock<Option<Mutex<Pdfium>>> = OnceLock::new();

fn pdfium() -> Result<&'static Mutex<Pdfium>> {
    PDFIUM
        .get_or_init(|| {
            let dir = crate::config::exe_dir();
            let lib = Pdfium::pdfium_platform_library_name_at_path(&dir);
            match Pdfium::bind_to_library(&lib).or_else(|_| Pdfium::bind_to_system_library()) {
                Ok(b) => Some(Mutex::new(Pdfium::new(b))),
                Err(e) => {
                    tracing::warn!("PDF support is off: pdfium.dll not found next to the server ({e})");
                    None
                }
            }
        })
        .as_ref()
        .ok_or_else(|| anyhow!("PDF support needs pdfium.dll next to the server"))
}

pub fn available() -> bool {
    pdfium().is_ok()
}

pub fn page_count(path: &Path) -> Result<usize> {
    let p = pdfium()?.lock();
    let doc = p.load_pdf_from_file(path, None).map_err(|e| anyhow!("opening PDF: {e}"))?;
    Ok(doc.pages().len() as usize)
}

/// Renders one page as a high quality JPEG, about 2800 px tall, so zooming in stays sharp.
pub fn render(path: &Path, index: usize) -> Result<Vec<u8>> {
    let p = pdfium()?.lock();
    let doc = p.load_pdf_from_file(path, None).map_err(|e| anyhow!("opening PDF: {e}"))?;
    let page = doc.pages().get(index as i32).map_err(|e| anyhow!("page {index}: {e}"))?;
    let cfg = PdfRenderConfig::new().set_target_height(2800).set_maximum_width(4000);
    let img = page.render_with_config(&cfg).map_err(|e| anyhow!("{e}"))?.as_image().map_err(|e| anyhow!("{e}"))?;
    let rgb = img.to_rgb8();
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 92);
    enc.encode_image(&rgb)?;
    Ok(out)
}
