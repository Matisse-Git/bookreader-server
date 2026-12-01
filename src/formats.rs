//! Reading volumes: CBZ/ZIP, CBR/RAR, CB7/7z, PDF, image EPUB and plain image folders.
use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use std::cmp::Ordering;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Zip,
    Rar,
    SevenZ,
    Pdf,
    Epub,
    Folder,
}

impl Format {
    pub fn as_str(self) -> &'static str {
        match self {
            Format::Zip => "zip",
            Format::Rar => "rar",
            Format::SevenZ => "7z",
            Format::Pdf => "pdf",
            Format::Epub => "epub",
            Format::Folder => "folder",
        }
    }
    pub fn parse(s: &str) -> Option<Format> {
        Some(match s {
            "zip" => Format::Zip,
            "rar" => Format::Rar,
            "7z" => Format::SevenZ,
            "pdf" => Format::Pdf,
            "epub" => Format::Epub,
            "folder" => Format::Folder,
            _ => return None,
        })
    }
}

pub const IMAGE_EXT: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp", "avif", "jxl"];
pub const ARCHIVE_EXT: &[&str] = &["cbz", "zip", "cbr", "rar", "cb7", "7z", "pdf", "epub"];

pub fn ext_of(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

pub fn is_image_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    let file = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
    if file.starts_with('.') || file.starts_with("__macosx") || lower.contains("__macosx/") {
        return false;
    }
    IMAGE_EXT.iter().any(|e| file.ends_with(&format!(".{e}")))
}

pub fn is_volume_file(p: &Path) -> bool {
    ARCHIVE_EXT.contains(&ext_of(p).as_str())
}

/// Archives are often misnamed (a .cbr that is really a zip), so trust the first bytes over the extension.
pub fn detect(path: &Path) -> Result<Format> {
    if path.is_dir() {
        return Ok(Format::Folder);
    }
    let mut head = [0u8; 8];
    let n = File::open(path)?.read(&mut head)?;
    let head = &head[..n];
    let ext = ext_of(path);
    if head.starts_with(b"PK") {
        return Ok(if ext == "epub" { Format::Epub } else { Format::Zip });
    }
    if head.starts_with(b"Rar!") {
        return Ok(Format::Rar);
    }
    if head.starts_with(&[b'7', b'z', 0xBC, 0xAF]) {
        return Ok(Format::SevenZ);
    }
    if head.starts_with(b"%PDF") {
        return Ok(Format::Pdf);
    }
    match ext.as_str() {
        "cbz" | "zip" => Ok(Format::Zip),
        "cbr" | "rar" => Ok(Format::Rar),
        "cb7" | "7z" => Ok(Format::SevenZ),
        "pdf" => Ok(Format::Pdf),
        "epub" => Ok(Format::Epub),
        _ => bail!("not a supported book file"),
    }
}

/// "page2.jpg" before "page10.jpg"; folder parts compared one by one.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let la = a.to_lowercase().replace('\\', "/");
    let lb = b.to_lowercase().replace('\\', "/");
    natord::compare(&la, &lb)
}

#[derive(Debug, Default, Clone)]
pub struct ComicInfo {
    pub series: Option<String>,
    pub number: Option<String>,
    pub volume: Option<String>,
    pub title: Option<String>,
    #[allow(dead_code)]
    pub year: Option<i64>,
}

pub fn parse_comic_info(xml: &str) -> ComicInfo {
    fn tag(xml: &str, name: &str) -> Option<String> {
        let re = Regex::new(&format!(r"(?is)<{name}>\s*(.*?)\s*</{name}>")).ok()?;
        let v = re.captures(xml)?.get(1)?.as_str().trim().to_string();
        if v.is_empty() { None } else { Some(unescape(&v)) }
    }
    ComicInfo {
        series: tag(xml, "Series"),
        number: tag(xml, "Number"),
        volume: tag(xml, "Volume"),
        title: tag(xml, "Title"),
        year: tag(xml, "Year").and_then(|y| y.parse().ok()),
    }
}

fn unescape(s: &str) -> String {
    s.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'")
}

pub struct Listing {
    pub pages: Vec<String>,
    pub comic_info: Option<ComicInfo>,
}

/// Lists the pages of a volume in reading order (names relative to the volume).
pub fn list(path: &Path, fmt: Format) -> Result<Listing> {
    match fmt {
        Format::Folder => list_folder(path),
        Format::Zip => list_zip(path),
        Format::Epub => list_epub(path),
        Format::Rar => list_rar(path),
        Format::SevenZ => list_7z(path),
        Format::Pdf => {
            let n = crate::pdf::page_count(path)?;
            Ok(Listing { pages: (0..n).map(|i| format!("{:04}.jpg", i + 1)).collect(), comic_info: None })
        }
    }
}

fn sort_pages(mut v: Vec<String>) -> Vec<String> {
    v.sort_by(|a, b| natural_cmp(a, b));
    v
}

fn list_folder(path: &Path) -> Result<Listing> {
    let mut pages = Vec::new();
    let mut comic_info = None;
    for e in walkdir::WalkDir::new(path).min_depth(1).max_depth(4).into_iter().filter_map(|e| e.ok()) {
        if !e.file_type().is_file() {
            continue;
        }
        let rel = e.path().strip_prefix(path).unwrap_or(e.path()).to_string_lossy().replace('\\', "/");
        if is_image_name(&rel) {
            pages.push(rel);
        } else if rel.eq_ignore_ascii_case("comicinfo.xml") {
            comic_info = std::fs::read_to_string(e.path()).ok().map(|x| parse_comic_info(&x));
        }
    }
    Ok(Listing { pages: sort_pages(pages), comic_info })
}

fn list_zip(path: &Path) -> Result<Listing> {
    let mut z = zip::ZipArchive::new(BufReader::new(File::open(path)?)).context("opening zip")?;
    let mut pages = Vec::new();
    let mut ci_name = None;
    for i in 0..z.len() {
        let f = z.by_index_raw(i)?;
        if f.is_dir() {
            continue;
        }
        let name = f.name().to_string();
        if is_image_name(&name) {
            pages.push(name);
        } else if name.rsplit('/').next().is_some_and(|n| n.eq_ignore_ascii_case("comicinfo.xml")) {
            ci_name = Some(name);
        }
    }
    let comic_info = ci_name.and_then(|n| {
        let mut s = String::new();
        z.by_name(&n).ok()?.read_to_string(&mut s).ok()?;
        Some(parse_comic_info(&s))
    });
    Ok(Listing { pages: sort_pages(pages), comic_info })
}

/// Image EPUBs: follow the spine and take each page's image; fall back to every image in name order.
fn list_epub(path: &Path) -> Result<Listing> {
    let mut z = zip::ZipArchive::new(BufReader::new(File::open(path)?))?;
    let read = |z: &mut zip::ZipArchive<BufReader<File>>, name: &str| -> Option<String> {
        let mut s = String::new();
        z.by_name(name).ok()?.read_to_string(&mut s).ok()?;
        Some(s)
    };
    static ROOTFILE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"full-path\s*=\s*"([^"]+)""#).unwrap());
    static ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?s)<item\b([^>]*)/?>"#).unwrap());
    static ATTR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"([\w:-]+)\s*=\s*"([^"]*)""#).unwrap());
    static ITEMREF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<itemref\b[^>]*idref\s*=\s*"([^"]+)""#).unwrap());
    static IMG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)<(?:img|image)\b[^>]*?(?:src|xlink:href|href)\s*=\s*"([^"]+)""#).unwrap());

    let mut pages: Vec<String> = Vec::new();
    if let Some(container) = read(&mut z, "META-INF/container.xml") {
        if let Some(opf_path) = ROOTFILE.captures(&container).map(|c| c[1].to_string()) {
            if let Some(opf) = read(&mut z, &opf_path) {
                let base = opf_path.rsplit_once('/').map(|(b, _)| format!("{b}/")).unwrap_or_default();
                let mut items = std::collections::HashMap::new();
                for it in ITEM.captures_iter(&opf) {
                    let attrs: std::collections::HashMap<String, String> =
                        ATTR.captures_iter(&it[1]).map(|a| (a[1].to_string(), a[2].to_string())).collect();
                    if let (Some(id), Some(href)) = (attrs.get("id"), attrs.get("href")) {
                        items.insert(id.clone(), (resolve(&base, href), attrs.get("media-type").cloned().unwrap_or_default()));
                    }
                }
                for r in ITEMREF.captures_iter(&opf) {
                    let Some((href, mt)) = items.get(&r[1]) else { continue };
                    if mt.starts_with("image/") {
                        pages.push(href.clone());
                        continue;
                    }
                    if let Some(html) = read(&mut z, href) {
                        let dir = href.rsplit_once('/').map(|(b, _)| format!("{b}/")).unwrap_or_default();
                        for m in IMG.captures_iter(&html) {
                            let p = resolve(&dir, &m[1]);
                            if is_image_name(&p) && !pages.contains(&p) {
                                pages.push(p);
                            }
                        }
                    }
                }
            }
        }
    }
    if pages.is_empty() {
        let mut all = Vec::new();
        for i in 0..z.len() {
            let f = z.by_index_raw(i)?;
            if !f.is_dir() && is_image_name(f.name()) {
                all.push(f.name().to_string());
            }
        }
        pages = sort_pages(all);
    }
    if pages.is_empty() {
        bail!("this EPUB has text, not page images");
    }
    Ok(Listing { pages, comic_info: None })
}

fn resolve(base: &str, href: &str) -> String {
    let href = href.split('#').next().unwrap_or(href);
    let href = percent_decode(href);
    let mut parts: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).collect();
    for seg in href.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn list_rar(path: &Path) -> Result<Listing> {
    let archive = unrar::Archive::new(path).open_for_listing().map_err(|e| anyhow!("opening rar: {e}"))?;
    let mut pages = Vec::new();
    let mut has_ci = false;
    for entry in archive {
        let entry = entry.map_err(|e| anyhow!("reading rar: {e}"))?;
        if !entry.is_file() {
            continue;
        }
        let name = entry.filename.to_string_lossy().replace('\\', "/");
        if is_image_name(&name) {
            pages.push(name);
        } else if name.rsplit('/').next().is_some_and(|n| n.eq_ignore_ascii_case("comicinfo.xml")) {
            has_ci = true;
        }
    }
    let comic_info = if has_ci { rar_read(path, |n| n.eq_ignore_ascii_case("comicinfo.xml")).ok().map(|b| parse_comic_info(&String::from_utf8_lossy(&b))) } else { None };
    Ok(Listing { pages: sort_pages(pages), comic_info })
}

fn rar_read(path: &Path, want: impl Fn(&str) -> bool) -> Result<Vec<u8>> {
    let mut a = unrar::Archive::new(path).open_for_processing().map_err(|e| anyhow!("{e}"))?;
    while let Some(h) = a.read_header().map_err(|e| anyhow!("{e}"))? {
        let name = h.entry().filename.to_string_lossy().replace('\\', "/");
        let file = name.rsplit('/').next().unwrap_or(&name).to_string();
        if h.entry().is_file() && want(&file) {
            let (data, _) = h.read().map_err(|e| anyhow!("{e}"))?;
            return Ok(data);
        }
        a = h.skip().map_err(|e| anyhow!("{e}"))?;
    }
    bail!("not found")
}

fn list_7z(path: &Path) -> Result<Listing> {
    let r = sevenz_rust2::ArchiveReader::open(path, sevenz_rust2::Password::empty()).map_err(|e| anyhow!("opening 7z: {e}"))?;
    let mut pages = Vec::new();
    for f in &r.archive().files {
        if f.is_directory() {
            continue;
        }
        let name = f.name().replace('\\', "/");
        if is_image_name(&name) {
            pages.push(name);
        }
    }
    Ok(Listing { pages: sort_pages(pages), comic_info: None })
}

/// Extracts a whole RAR or 7z volume (random access in them is slow; the reader wants the whole volume anyway).
pub fn extract_all(path: &Path, fmt: Format, dest: &Path) -> Result<()> {
    let tmp = dest.with_extension("partial");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    match fmt {
        Format::Rar => {
            let mut a = unrar::Archive::new(path).open_for_processing().map_err(|e| anyhow!("{e}"))?;
            while let Some(h) = a.read_header().map_err(|e| anyhow!("{e}"))? {
                let name = h.entry().filename.to_string_lossy().replace('\\', "/");
                a = if h.entry().is_file() && is_image_name(&name) {
                    let (data, next) = h.read().map_err(|e| anyhow!("{e}"))?;
                    write_safe(&tmp, &name, &data)?;
                    next
                } else {
                    h.skip().map_err(|e| anyhow!("{e}"))?
                };
            }
        }
        Format::SevenZ => {
            let mut r = sevenz_rust2::ArchiveReader::open(path, sevenz_rust2::Password::empty()).map_err(|e| anyhow!("{e}"))?;
            r.for_each_entries(|entry, reader| {
                let name = entry.name().replace('\\', "/");
                let mut buf = Vec::new();
                reader.read_to_end(&mut buf)?;
                if !entry.is_directory() && is_image_name(&name) {
                    write_safe(&tmp, &name, &buf).map_err(|e| std::io::Error::other(e.to_string()))?;
                }
                Ok(true)
            })
            .map_err(|e| anyhow!("{e}"))?;
        }
        _ => bail!("only RAR and 7z are extracted"),
    }
    let _ = std::fs::remove_dir_all(dest);
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

/// Writes `name` under `root`, refusing paths that climb out of it.
fn write_safe(root: &Path, name: &str, data: &[u8]) -> Result<()> {
    let mut p = PathBuf::from(root);
    for seg in name.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains(':') {
            continue;
        }
        p.push(seg);
    }
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(p, data)?;
    Ok(())
}

pub fn mime_for(name: &str) -> &'static str {
    let lower = name.to_lowercase();
    if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".bmp") {
        "image/bmp"
    } else if lower.ends_with(".avif") {
        "image/avif"
    } else if lower.ends_with(".jxl") {
        "image/jxl"
    } else {
        "image/jpeg"
    }
}

/// Reads one entry of a zip-based volume (CBZ and EPUB).
pub fn zip_read(z: &mut zip::ZipArchive<BufReader<File>>, name: &str) -> Result<Vec<u8>> {
    let mut f = z.by_name(name)?;
    let mut buf = Vec::with_capacity(f.size() as usize);
    f.read_to_end(&mut buf)?;
    Ok(buf)
}

// ---------- names → numbers ----------

pub struct NameInfo {
    pub number: Option<f64>,
    pub issue: Option<(i64, i64)>,
}

static ISSUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b((?:19|20)\d{2})\b[\s._-]*(?:issue|iss\.?|no\.?|nr\.?|number|#)[\s._-]*(\d{1,3})\b").unwrap()
});
static ISSUE2: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:issue|no\.?|#)[\s._-]*(\d{1,3})\b.*?\b((?:19|20)\d{2})\b").unwrap());
static VOL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\bvol(?:ume)?|\bv|\btome|\bband|\bbook)[\s._-]*(\d+(?:\.\d+)?)").unwrap()
});
static JP_VOL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"第?\s*(\d+(?:\.\d+)?)\s*巻").unwrap());
static ANY_NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+(?:\.\d+)?)").unwrap());
static BRACKETS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\[(\{][^\])\}]*[\])\}]").unwrap());

/// "Volume 01" → 1, "Tidebreaker v06.cbz" → 6, "2026 Issue 52" → issue (2026, 52).
pub fn parse_name(stem: &str, series: &str) -> NameInfo {
    if let Some(c) = ISSUE.captures(stem) {
        return NameInfo { number: None, issue: Some((c[1].parse().unwrap_or(0), c[2].parse().unwrap_or(0))) };
    }
    if let Some(c) = ISSUE2.captures(stem) {
        return NameInfo { number: None, issue: Some((c[2].parse().unwrap_or(0), c[1].parse().unwrap_or(0))) };
    }
    let cleaned = BRACKETS.replace_all(stem, " ").to_string();
    if let Some(c) = VOL.captures(&cleaned).or_else(|| JP_VOL.captures(&cleaned)) {
        return NameInfo { number: c[1].parse().ok(), issue: None };
    }
    // Drop the series name so "Mob Psycho 100 - 03" gives 3, then take the last number.
    let rest = if !series.is_empty() { cleaned.replacen(series, " ", 1) } else { cleaned };
    let number = ANY_NUM
        .captures_iter(&rest)
        .filter_map(|c| c[1].parse::<f64>().ok())
        .filter(|n| !(1900.0..2100.0).contains(n) || rest.trim().len() <= 4)
        .last();
    NameInfo { number, issue: None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(parse_name("Volume 01", "One-Punch Man").number, Some(1.0));
        assert_eq!(parse_name("Tidebreaker v06", "Tidebreaker").number, Some(6.0));
        assert_eq!(parse_name("Berserk Vol. 41 (2021) (Digital)", "Berserk").number, Some(41.0));
        assert_eq!(parse_name("Mob Psycho 100 - 03", "Mob Psycho 100").number, Some(3.0));
        assert_eq!(parse_name("第12巻", "x").number, Some(12.0));
        assert_eq!(parse_name("2026 Issue 52", "Weekly Shonen Jump").issue, Some((2026, 52)));
        assert_eq!(parse_name("Weekly Shonen Jump #07 2025", "Weekly Shonen Jump").issue, Some((2025, 7)));
        assert_eq!(parse_name("12.5", "x").number, Some(12.5));
    }

    #[test]
    fn order() {
        let v = sort_pages(vec!["10.jpg".into(), "2.jpg".into(), "1.jpg".into()]);
        assert_eq!(v, vec!["1.jpg", "2.jpg", "10.jpg"]);
    }

    #[test]
    fn comicinfo() {
        let ci = parse_comic_info("<ComicInfo><Series>Iron &amp; Garden</Series><Number>3</Number><Year>2020</Year></ComicInfo>");
        assert_eq!(ci.series.as_deref(), Some("Iron & Garden"));
        assert_eq!(ci.number.as_deref(), Some("3"));
        assert_eq!(ci.year, Some(2020));
    }

    #[test]
    fn epub_paths() {
        assert_eq!(resolve("OEBPS/text/", "../images/p%201.jpg"), "OEBPS/images/p 1.jpg");
    }
}
