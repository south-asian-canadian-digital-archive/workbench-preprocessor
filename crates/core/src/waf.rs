//! Files the site's firewall blocks. sacda.ufv.ca sits behind F5 Distributed
//! Cloud (XC WAAP), which blocks about one JPEG in 100-200 on upload: a byte
//! pattern in the compressed image data matches one of its rules (the
//! metadata is not the trigger - a copy with no metadata at all was still
//! blocked, the same image saved again at quality 95 was not). Workbench then
//! logs "Media for <path> not created" and the node is left without media.
//!
//! Before an ingest, every JPEG the bundle uploads is sent once, without
//! credentials, to the same path Workbench uploads to. Drupal answers 401/403
//! without saving anything; the firewall answers its own block page. A JPEG
//! that is blocked gets a copy in <bundle>/reencoded/: first the same image with
//! its compressed data coded another way (`scrub`: not a pixel changes), and
//! only if that's blocked or can't be done, saved again at quality 95, then 92,
//! then 90. The metadata is copied byte for byte, except that a thumbnail
//! holding the pattern is coded another way too. The bundle's CSVs point at the copy. The original is never changed and never
//! uploaded in its place. When a JPEG is blocked at every quality, whoever runs
//! the ingest chooses: stop, or leave out the items those files belong to
//! (blocked-files.csv lists them) and ingest the rest.
//!
//! Only JPEGs are probed before an ingest: they are the only files organise
//! can fix, and probing means sending the whole file (the firewall matches
//! deep in the data), which would send every TIFF and video twice. Any other
//! file the firewall blocks fails in Workbench as "Media for ... not created";
//! `organise repair-media` then probes just the failed files, any type, and
//! reports their support IDs.

use crate::bundle::Manifest;
use crate::config::{Config, WafReencode};
use crate::run::Event;
use anyhow::{bail, Context, Result};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Qualities tried, in order, for a blocked JPEG that no lossless copy gets through.
pub const QUALITIES: [u8; 3] = [95, 92, 90];

/// A way to make a copy of a blocked JPEG.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Preset {
    /// The same image in other bytes, without the string the firewall blocks.
    /// The number picks which bytes.
    Lossless(u64),
    Quality(u8),
}

/// In order: nothing lost first. Two lossless ones: a second coding gets past
/// a rule organise doesn't know, if that rule matched the image data.
const PRESETS: [Preset; 5] = [Preset::Lossless(0), Preset::Lossless(1), Preset::Quality(QUALITIES[0]), Preset::Quality(QUALITIES[1]), Preset::Quality(QUALITIES[2])];

impl std::fmt::Display for Preset {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Preset::Lossless(_) => write!(f, "lossless"),
            Preset::Quality(q) => write!(f, "quality {q}"),
        }
    }
}

impl Preset {
    fn make(self, src: &Path, dst: &Path) -> Result<()> {
        match self {
            Preset::Lossless(n) => {
                let bytes = fs::read(src).with_context(|| format!("can't read {}", src.display()))?;
                let head = jpeg_head(&bytes)?;
                if u64::from(head.width) * u64::from(head.height) > MAX_PIXELS {
                    bail!("{}x{} pixels - too large to copy here", head.width, head.height);
                }
                let out = crate::scrub::clean(&bytes, n)?;
                if let Some(d) = dst.parent() {
                    fs::create_dir_all(d)?;
                }
                fs::write(dst, out).with_context(|| format!("can't write {}", dst.display()))
            }
            Preset::Quality(q) => reencode(src, dst, q),
        }
    }
}
/// Pause between probes: the site has 5 PHP workers, and Traefik lets
/// "Islandora Workbench" make one request at a time (the probes count too).
const PAUSE: Duration = Duration::from_millis(300);

/// What the firewall made of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// It reached Drupal (any answer from Drupal, 401/403/405 included).
    Passed { status: u16 },
    /// The firewall's block page, with its support ID when the page gives one.
    Blocked { support_id: Option<String> },
    /// No answer (network error): not known, nothing is changed.
    Unknown(String),
}

/// A firewall block: 200, an HTML page, none of the headers Drupal's
/// responses carry (they pass through Envoy, which adds
/// x-envoy-upstream-service-time), and "support ID" in the body. A 200 alone
/// means nothing - the block page is a 200 too.
pub fn classify(status: u16, content_type: Option<&str>, envoy: bool, body: &str) -> Verdict {
    let html = content_type.is_some_and(|c| c.trim().to_ascii_lowercase().starts_with("text/html"));
    if status == 200 && html && !envoy && support_id_at(body).is_some() {
        Verdict::Blocked { support_id: support_id(body) }
    } else {
        Verdict::Passed { status }
    }
}

/// Where "support ID" (any case, any spacing) ends in the body.
fn support_id_at(body: &str) -> Option<usize> {
    let low = body.to_ascii_lowercase();
    let mut from = 0;
    while let Some(p) = low[from..].find("support") {
        let after = from + p + "support".len();
        let rest = &low[after..];
        let gap = rest.len() - rest.trim_start().len();
        if rest[gap..].starts_with("id") {
            return Some(after + gap + 2);
        }
        from = after;
    }
    None
}

/// The support ID on a block page ("Your support ID is: 1234-..."): the first
/// word after "support ID" with a digit in it.
pub fn support_id(body: &str) -> Option<String> {
    let at = support_id_at(body)?;
    body[at..]
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .filter(|w| !w.is_empty())
        .take(6)
        .find(|w| w.len() >= 6 && w.chars().any(|c| c.is_ascii_digit()))
        .map(str::to_string)
}

/// Python's urllib.parse.quote_plus, as Workbench writes filename*.
fn quote_plus(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Sends files the way Workbench uploads them, without credentials.
pub struct Prober {
    client: reqwest::blocking::Client,
    host: String,
    retry: Vec<u16>,
    max_retries: u32,
}

impl Prober {
    pub fn new(host: &str, retry: Vec<u16>, max_retries: u32) -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            // Traefik counts Workbench's requests by this name: the probes share its cap.
            .user_agent("Islandora Workbench")
            // The first answer is the one that tells.
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self { client, host: host.trim_end_matches('/').to_string(), retry, max_retries })
    }

    /// POST the file to /file/upload/media/<type>/<field>, as Workbench does.
    pub fn probe(&self, file: &Path, cell: &str, media_type: &str, field: &str) -> Verdict {
        let url = format!("{}/file/upload/media/{media_type}/{field}?_format=json", self.host);
        let name = cell.rsplit(['/', '\\']).next().unwrap_or(cell);
        // Workbench sends an ASCII name (non-ASCII letters replaced) plus the
        // UTF-8 one in filename*.
        let ascii: String = name.chars().map(|c| if c.is_ascii() && c != '"' && !c.is_ascii_control() { c } else { '_' }).collect();
        let disposition = format!("file; filename=\"{ascii}\"; filename*=utf-8''{}", quote_plus(cell));
        let mut delay = Duration::from_secs(1);
        let mut attempt = 0;
        loop {
            let size = fs::metadata(file).map(|m| m.len()).unwrap_or(0);
            let f = match fs::File::open(file) {
                Ok(f) => f,
                Err(e) => return Verdict::Unknown(format!("can't read {}: {e}", file.display())),
            };
            // A minute, plus 5 s per MB (a home uplink at 0.2 MB/s).
            let timeout = Duration::from_secs(60 + 5 * size / 1_000_000);
            let sent = self
                .client
                .post(&url)
                .timeout(timeout)
                .header("Content-Type", "application/octet-stream")
                .header("Content-Disposition", disposition.as_str())
                .body(reqwest::blocking::Body::sized(f, size))
                .send();
            match sent {
                Err(_) if attempt < 2 => {}
                Err(e) => return Verdict::Unknown(format!("{e}")),
                Ok(r) if self.retry.contains(&r.status().as_u16()) && attempt < self.max_retries => {
                    if let Some(s) = r.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok()) {
                        delay = Duration::from_secs(s.clamp(1, 60));
                    }
                }
                Ok(r) if self.retry.contains(&r.status().as_u16()) || r.status().is_redirection() => {
                    // Still rate-limited, or sent elsewhere: the firewall's answer is unknown.
                    return Verdict::Unknown(format!("the site answered {}", r.status()));
                }
                Ok(r) => {
                    let status = r.status().as_u16();
                    let ct = r.headers().get("content-type").and_then(|v| v.to_str().ok()).map(str::to_string);
                    let envoy = r.headers().contains_key("x-envoy-upstream-service-time");
                    let mut body = Vec::new();
                    let _ = r.take(64 * 1024).read_to_end(&mut body);
                    return classify(status, ct.as_deref(), envoy, &String::from_utf8_lossy(&body));
                }
            }
            attempt += 1;
            if !crate::progress::sleep(delay) {
                return Verdict::Unknown("stopped".into());
            }
            delay = (delay * 2).min(Duration::from_secs(30));
        }
    }
}

// --- JPEG ----------------------------------------------------------------------

/// What re-encoding needs from a JPEG's headers.
#[derive(Debug, Clone, PartialEq)]
pub struct JpegHead {
    /// Every metadata segment (APP1-APP13, APP15, COM, a non-JFIF APP0),
    /// marker and length included, in file order. Copied as they are. Not
    /// kept: JFIF APP0 and Adobe APP14 (the encoder writes its own) and MPF
    /// (it points at images appended to the source).
    pub meta: Vec<Vec<u8>>,
    /// JFIF density: (unit, x, y).
    pub density: Option<(u8, u16, u16)>,
    pub components: u8,
    pub precision: u8,
    /// Sampling factors of the first (luma) component.
    pub luma: (u8, u8),
    /// The other components are all 1x1 (the only layout an encoder writes).
    pub plain_chroma: bool,
    pub width: u16,
    pub height: u16,
}

/// Largest image re-encoded, in pixels: the source, its pixels and the
/// copy's pixels are all in memory at once.
const MAX_PIXELS: u64 = 150_000_000;

pub fn jpeg_head(b: &[u8]) -> Result<JpegHead> {
    if b.len() < 4 || b[0] != 0xFF || b[1] != 0xD8 {
        bail!("not a JPEG");
    }
    let be = |i: usize| u16::from_be_bytes([b[i], b[i + 1]]);
    let mut head = JpegHead { meta: vec![], density: None, components: 0, precision: 0, luma: (1, 1), plain_chroma: true, width: 0, height: 0 };
    let mut i = 2;
    let mut frame = false;
    loop {
        while i + 1 < b.len() && b[i] == 0xFF && b[i + 1] == 0xFF {
            i += 1;
        }
        if i + 4 > b.len() || b[i] != 0xFF {
            bail!("damaged JPEG headers");
        }
        let m = b[i + 1];
        if m == 0x01 || (0xD0..=0xD7).contains(&m) {
            i += 2;
            continue;
        }
        let len = be(i + 2) as usize;
        if len < 2 || i + 2 + len > b.len() {
            bail!("damaged JPEG headers");
        }
        let seg = &b[i..i + 2 + len];
        let data = &b[i + 4..i + 2 + len];
        match m {
            0xE0 if data.starts_with(b"JFIF\0") && data.len() >= 12 => {
                head.density = Some((data[7], u16::from_be_bytes([data[8], data[9]]), u16::from_be_bytes([data[10], data[11]])));
            }
            // MPF: offsets into images appended after this one, which the copy doesn't have.
            0xE2 if data.starts_with(b"MPF\0") => {}
            0xE0..=0xED | 0xEF | 0xFE => head.meta.push(seg.to_vec()),
            // APP14 (Adobe's colour transform): the encoder writes its own.
            0xEE => {}
            0xC0..=0xC2 => {
                if data.len() < 6 {
                    bail!("damaged JPEG frame header");
                }
                head.precision = data[0];
                head.height = u16::from_be_bytes([data[1], data[2]]);
                head.width = u16::from_be_bytes([data[3], data[4]]);
                head.components = data[5];
                for k in 0..head.components as usize {
                    let Some(&hv) = data.get(6 + 3 * k + 1) else { bail!("damaged JPEG frame header") };
                    if k == 0 {
                        head.luma = (hv >> 4, hv & 0x0F);
                    } else if hv != 0x11 {
                        head.plain_chroma = false;
                    }
                }
                frame = true;
            }
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => bail!("lossless, hierarchical or arithmetic-coded JPEG - not re-encoded"),
            0xDA => break,
            _ => {}
        }
        i += 2 + len;
    }
    if !frame {
        bail!("no JPEG frame header");
    }
    Ok(head)
}

/// (width, height, pixel format, pixels).
pub(crate) fn decode(b: &[u8]) -> Result<(u16, u16, jpeg_decoder::PixelFormat, Vec<u8>)> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<_> {
        let mut d = jpeg_decoder::Decoder::new(b);
        let px = d.decode()?;
        let info = d.info().context("no image info")?;
        Ok((info.width, info.height, info.pixel_format, px))
    }))
    .map_err(|_| anyhow::anyhow!("the JPEG decoder failed on this file"))?
}

/// Save `src` again at `quality` into `dst`: the same pixels (no rotation -
/// EXIF Orientation is copied unchanged), the same chroma subsampling and
/// density, and every metadata segment copied byte for byte. The result is
/// decoded and compared with the source before it's kept.
pub fn reencode(src: &Path, dst: &Path, quality: u8) -> Result<()> {
    use jpeg_encoder::{ColorType, Encoder, PixelDensity, PixelDensityUnit, SamplingFactor};
    let bytes = fs::read(src).with_context(|| format!("can't read {}", src.display()))?;
    let head = jpeg_head(&bytes)?;
    if head.precision != 8 || !matches!(head.components, 1 | 3 | 4) {
        bail!("{}-bit JPEG with {} component(s) - not re-encoded", head.precision, head.components);
    }
    if u64::from(head.width) * u64::from(head.height) > MAX_PIXELS {
        bail!("{}x{} pixels - too large to re-encode here", head.width, head.height);
    }
    let (w, h, format, pixels) = decode(&bytes)?;
    let color = match format {
        jpeg_decoder::PixelFormat::L8 => ColorType::Luma,
        jpeg_decoder::PixelFormat::RGB24 => ColorType::Rgb,
        jpeg_decoder::PixelFormat::CMYK32 => ColorType::Cmyk,
        other => bail!("{other:?} JPEG - not re-encoded"),
    };
    let mut out = Vec::new();
    let mut enc = Encoder::new(&mut out, quality);
    // Keep the source's subsampling; a layout the encoder can't write gets
    // none (more detail kept, never less).
    let keep = if head.plain_chroma { SamplingFactor::from_factors(head.luma.0, head.luma.1) } else { None };
    enc.set_sampling_factor(keep.unwrap_or(SamplingFactor::F_1_1));
    if let Some((unit, x, y)) = head.density {
        let unit = match unit {
            1 => PixelDensityUnit::Inches,
            2 => PixelDensityUnit::Centimeters,
            _ => PixelDensityUnit::PixelAspectRatio,
        };
        enc.set_density(PixelDensity { density: (x, y), unit });
    }
    enc.encode(&pixels, w, h, color).map_err(|e| anyhow::anyhow!("encoding failed: {e}"))?;
    let out = splice_meta(&out, &head.meta);
    // Without the string the firewall blocks, where that can be done.
    let out = crate::scrub::clean(&out, 0).unwrap_or(out);

    // Check it: it decodes, same size and colour layout, close to the source.
    let (w2, h2, f2, p2) = decode(&out).context("the re-encoded file doesn't decode")?;
    if (w2, h2) != (w, h) || f2 != format {
        bail!("the re-encoded file came out {w2}x{h2} {f2:?}, not {w}x{h} {format:?}");
    }
    let diff = mean_diff(&pixels, &p2);
    let worst = worst_tile(&pixels, &p2, w as usize, h as usize, format.pixel_bytes());
    if diff > 4.0 || worst > 16.0 {
        bail!("the re-encoded file differs too much from the source (mean difference {diff:.1}, worst 64x64 area {worst:.1})");
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = dst.with_extension("organise-tmp");
    fs::write(&tmp, &out)?;
    fs::rename(&tmp, dst)?;
    Ok(())
}

fn mean_diff(a: &[u8], b: &[u8]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return f64::MAX;
    }
    a.iter().zip(b).map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs() as u64).sum::<u64>() as f64 / a.len() as f64
}

/// The largest mean difference over 64x64-pixel areas.
fn worst_tile(a: &[u8], b: &[u8], w: usize, h: usize, bpp: usize) -> f64 {
    if a.len() != b.len() || a.len() < w * h * bpp {
        return f64::MAX;
    }
    let mut worst = 0f64;
    for ty in (0..h).step_by(64) {
        for tx in (0..w).step_by(64) {
            let (mut sum, mut n) = (0u64, 0u64);
            for y in ty..(ty + 64).min(h) {
                let row = (y * w + tx) * bpp;
                let end = (y * w + (tx + 64).min(w)) * bpp;
                sum += a[row..end].iter().zip(&b[row..end]).map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs() as u64).sum::<u64>();
                n += (end - row) as u64;
            }
            if n > 0 {
                worst = worst.max(sum as f64 / n as f64);
            }
        }
    }
    worst
}

/// The encoder's output with `meta` put back after its JFIF segment.
fn splice_meta(out: &[u8], meta: &[Vec<u8>]) -> Vec<u8> {
    let mut at = 2;
    if out.len() > 6 && out[2] == 0xFF && out[3] == 0xE0 {
        at = 4 + u16::from_be_bytes([out[4], out[5]]) as usize;
    }
    let mut v = Vec::with_capacity(out.len() + meta.iter().map(Vec::len).sum::<usize>());
    v.extend_from_slice(&out[..at]);
    for m in meta {
        v.extend_from_slice(m);
    }
    v.extend_from_slice(&out[at..]);
    v
}

pub fn md5_file(p: &Path) -> Result<String> {
    use md5::{Digest, Md5};
    let mut f = fs::File::open(p).with_context(|| format!("can't read {}", p.display()))?;
    let mut h = Md5::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

pub fn is_jpeg(p: &Path) -> bool {
    p.extension().is_some_and(|e| matches!(e.to_string_lossy().to_lowercase().as_str(), "jpg" | "jpeg"))
}

// --- the bundle ----------------------------------------------------------------

/// A file the bundle uploads.
#[derive(Debug, Clone)]
pub struct Upload {
    /// The CSV's `file` cell, as written.
    pub cell: String,
    pub path: PathBuf,
    pub media_type: String,
    pub field: String,
}

/// Workbench's default media_type_file_fields.
fn default_field(media_type: &str) -> &'static str {
    match media_type {
        "image" => "field_media_image",
        "document" => "field_media_document",
        "audio" => "field_media_audio_file",
        "video" => "field_media_video_file",
        _ => "field_media_file",
    }
}

fn media_field(cfg: &Config, media_type: &str) -> String {
    cfg.schema
        .media_types
        .get(media_type)
        .map(|m| m.source_field.clone())
        .filter(|f| !f.is_empty())
        .unwrap_or_else(|| default_field(media_type).to_string())
}

/// Each step's configs (its own and those it covers), as paths.
fn configs(dir: &Path, m: &Manifest) -> Vec<PathBuf> {
    m.steps
        .iter()
        .flat_map(|s| std::iter::once(s.config.clone()).chain(s.covers.iter().map(|c| format!("{c}.config.yml"))))
        .map(|c| dir.join(c))
        .collect()
}

/// The CSVs with a `file` column that Workbench uploads from, and each file once.
pub fn uploads(cfg: &Config, dir: &Path, m: &Manifest) -> Result<(Vec<PathBuf>, Vec<Upload>)> {
    use crate::rollback::yaml_value;
    let mut csvs = Vec::new();
    let mut out: Vec<Upload> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for config in configs(dir, m) {
        let Ok(text) = fs::read_to_string(&config) else { continue };
        let task = yaml_value(&text, "task").unwrap_or_default();
        if task != "create" && task != "add_media" {
            continue;
        }
        let Some(input) = yaml_value(&text, "input_csv") else { continue };
        let csv_path = dir.join(&input);
        let mut r = csv::Reader::from_path(&csv_path).with_context(|| format!("reading {}", csv_path.display()))?;
        let Some(col) = r.headers()?.iter().position(|h| h == "file") else { continue };
        csvs.push(csv_path.clone());
        let fixed_type = yaml_value(&text, "media_type");
        for rec in r.records() {
            let rec = rec?;
            let cell = rec.get(col).unwrap_or("").trim().to_string();
            if cell.is_empty() || !seen.insert(cell.clone()) {
                continue;
            }
            let path = PathBuf::from(&cell);
            let path = if path.is_absolute() { path } else { dir.join(path) };
            let ext = path.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
            let media_type = fixed_type.clone().unwrap_or_else(|| crate::bundle::workbench_media_type(&ext).to_string());
            let field = media_field(cfg, &media_type);
            out.push(Upload { cell, path, media_type, field });
        }
    }
    Ok((csvs, out))
}

/// The retry settings the bundle gives Workbench (common.yml).
fn retry_settings(dir: &Path, m: &Manifest) -> (Vec<u16>, u32) {
    for c in configs(dir, m) {
        if let Ok(text) = fs::read_to_string(c) {
            if let Some(list) = crate::config::yaml_list(&text, "http_retry_on_status_codes") {
                let codes: Vec<u16> = list.iter().filter_map(|s| s.parse().ok()).collect();
                let max = crate::rollback::yaml_value(&text, "http_max_retries").and_then(|v| v.parse().ok()).unwrap_or(5);
                return (codes, max);
            }
        }
    }
    (vec![429, 500, 502, 503, 504], 5)
}

/// One row of reencoded/manifest.csv.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Reencoded {
    pub original_path: String,
    pub original_md5: String,
    pub reencoded_path: String,
    pub reencoded_md5: String,
    /// "lossless" (the same pixels), or "95", "92", "90".
    pub quality: String,
    pub support_ids: String,
    pub probed_at: String,
}

pub const MANIFEST: &str = "reencoded/manifest.csv";

/// Add rows to the manifest, replacing earlier rows for the same original.
pub fn save_manifest(dir: &Path, rows: &[Reencoded]) -> Result<PathBuf> {
    let p = dir.join(MANIFEST);
    let mut all: BTreeMap<String, Reencoded> = BTreeMap::new();
    if let Ok(mut r) = csv::Reader::from_path(&p) {
        for row in r.deserialize::<Reencoded>().flatten() {
            all.insert(row.original_path.clone(), row);
        }
    }
    for row in rows {
        all.insert(row.original_path.clone(), row.clone());
    }
    fs::create_dir_all(dir.join("reencoded"))?;
    let mut w = csv::Writer::from_path(&p)?;
    for row in all.values() {
        w.serialize(row)?;
    }
    w.flush()?;
    Ok(p)
}

/// Point every `file` cell named in `swap` at its new path.
pub fn rewrite_csvs(csvs: &[PathBuf], swap: &HashMap<String, String>) -> Result<usize> {
    let mut changed = 0;
    for p in csvs {
        let mut r = csv::Reader::from_path(p)?;
        let headers = r.headers()?.clone();
        let Some(col) = headers.iter().position(|h| h == "file") else { continue };
        let mut rows = Vec::new();
        let mut here = 0;
        for rec in r.records() {
            let rec = rec?;
            let mut v: Vec<String> = rec.iter().map(str::to_string).collect();
            if let Some(new) = v.get(col).and_then(|c| swap.get(c.trim())) {
                v[col] = new.clone();
                here += 1;
            }
            rows.push(v);
        }
        if here == 0 {
            continue;
        }
        let tmp = p.with_extension("csv.organise-tmp");
        let mut w = csv::Writer::from_path(&tmp)?;
        w.write_record(&headers)?;
        for v in &rows {
            w.write_record(v)?;
        }
        w.flush()?;
        drop(w);
        fs::rename(&tmp, p)?;
        changed += here;
    }
    Ok(changed)
}

/// Where a re-encoded copy goes: <bundle>/reencoded/<path under the files' common folder>.
fn reencoded_path(dir: &Path, base: &Path, file: &Path) -> PathBuf {
    use std::path::Component;
    let plain = |r: &Path| !r.as_os_str().is_empty() && r.components().all(|c| matches!(c, Component::Normal(_)));
    let rel = match file.strip_prefix(base) {
        Ok(r) if !base.as_os_str().is_empty() && plain(r) => r.to_path_buf(),
        // No common folder (other drives): the name, made unique by the folder it came from.
        _ => {
            use md5::{Digest, Md5};
            let tag: String = Md5::digest(file.parent().unwrap_or(Path::new("")).to_string_lossy().as_bytes()).iter().take(4).map(|b| format!("{b:02x}")).collect();
            PathBuf::from(tag).join(file.file_name().unwrap_or_default())
        }
    };
    dir.join("reencoded").join(rel)
}

fn common_parent(paths: &[&Path]) -> PathBuf {
    let mut base: Option<PathBuf> = None;
    for p in paths {
        let parent = p.parent().unwrap_or(Path::new("")).to_path_buf();
        base = Some(match base {
            None => parent,
            Some(b) => {
                let mut c = PathBuf::new();
                for (x, y) in b.components().zip(parent.components()) {
                    if x != y {
                        break;
                    }
                    c.push(x.as_os_str());
                }
                c
            }
        });
    }
    base.unwrap_or_default()
}

/// UTC "2026-11-30T17:20:00Z".
pub fn utc_now() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// What `prepare` did.
#[derive(Debug, Default)]
pub struct Outcome {
    pub probed: usize,
    pub reencoded: Vec<Reencoded>,
    /// (file, support ID) blocked and left as it is (not a JPEG, or probe-only).
    pub blocked: Vec<(String, Option<String>)>,
    pub unknown: Vec<(String, String)>,
    /// What was taken out of the bundle because its file can't be uploaded.
    pub left_out: Option<LeftOut>,
}

/// A file that can't get past the firewall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CantUpload {
    /// The CSV's `file` cell.
    pub cell: String,
    /// Why ("still blocked at quality 95/92/90").
    pub why: String,
    pub support_ids: Vec<String>,
}

/// What `leave_out` took out of the bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOut {
    pub items: usize,
    /// The list of them (blocked-files.csv).
    pub list: PathBuf,
    /// Steps left with nothing to do.
    pub empty: Vec<String>,
}

impl LeftOut {
    pub fn summary(&self) -> String {
        format!(
            "{} item(s) left out: the site firewall blocks their files - see {}. To add them later, check the sheet again",
            self.items,
            self.list.display()
        )
    }
}

/// The items left out because of a blocked file, in the bundle folder.
pub const BLOCKED: &str = "blocked-files.csv";

/// One row of blocked-files.csv.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct BlockedRow {
    /// The row's identifier, or the node ID for an item already on the site.
    identifier: String,
    file: String,
    organise_reason: String,
    support_ids: String,
}

/// Take the items with these files out of the bundle. An item goes whole: a
/// compound object without one of its parts would be on the site from then on,
/// and the part would never be added. An item already on the site that gets no
/// new file keeps its old media. Everything is read before anything is written,
/// so a failure leaves the bundle as it was.
fn leave_out(cfg: &Config, dir: &Path, m: &Manifest, csvs: &[PathBuf], cant: &[CantUpload]) -> Result<LeftOut> {
    use crate::rollback::yaml_value;
    use std::collections::{BTreeSet, HashSet};
    let blocked: HashMap<&str, &CantUpload> = cant.iter().map(|c| (c.cell.as_str(), c)).collect();
    let mut writes: Vec<(PathBuf, csv::StringRecord, Vec<csv::StringRecord>)> = Vec::new();
    let mut list: Vec<BlockedRow> = Vec::new();
    let mut nodes: BTreeSet<String> = BTreeSet::new();
    let mut items = 0;
    for p in csvs {
        let mut r = csv::Reader::from_path(p).with_context(|| format!("reading {}", p.display()))?;
        let h = r.headers()?.clone();
        let rows: Vec<csv::StringRecord> = r.records().collect::<std::result::Result<_, _>>()?;
        let col = |name: &str| h.iter().position(|c| c == name);
        let get = |rec: &csv::StringRecord, c: Option<usize>| c.and_then(|c| rec.get(c)).unwrap_or("").trim().to_string();
        let (file, node, parent) = (col("file"), col("node_id"), col("parent_id"));
        let key = node.or(col("id")).with_context(|| format!("{} has neither node_id nor id", p.display()))?;
        let ids: HashSet<String> = rows.iter().map(|r| get(r, Some(key))).collect();
        // The item a row belongs to: its parent when that's a row here too (a
        // compound object), else itself (the parent is a collection or series).
        let item_of = |rec: &csv::StringRecord| {
            let up = get(rec, parent);
            if !up.is_empty() && ids.contains(&up) { up } else { get(rec, Some(key)) }
        };
        let out: BTreeSet<String> = rows.iter().filter(|r| blocked.contains_key(get(r, file).as_str())).map(&item_of).collect();
        if out.is_empty() {
            continue;
        }
        items += out.len();
        if node.is_some() {
            nodes.extend(out.iter().cloned());
        }
        let (gone, keep): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| out.contains(&item_of(r)));
        for r in &gone {
            let cell = get(r, file);
            if cell.is_empty() {
                continue;
            }
            let (why, ids) = match blocked.get(cell.as_str()) {
                Some(c) => (c.why.clone(), c.support_ids.join(";")),
                None => (format!("another file of {} is blocked", item_of(r)), String::new()),
            };
            list.push(BlockedRow { identifier: get(r, Some(key)), file: cell, organise_reason: why, support_ids: ids });
        }
        writes.push((p.clone(), h, keep));
    }

    // Steps with nothing left to do.
    let csv_of = |config: &str| fs::read_to_string(dir.join(config)).ok().and_then(|t| yaml_value(&t, "input_csv")).map(|c| dir.join(c));
    let emptied = |config: &str| csv_of(config).is_some_and(|c| writes.iter().any(|(p, _, keep)| *p == c && keep.is_empty()));
    let mut empty = Vec::new();
    for s in &m.steps {
        if s.covers.iter().any(|c| emptied(&format!("{c}.config.yml"))) {
            bail!("every new item in this bundle has a file that can't be uploaded, so only empty collections would be made - nothing was ingested");
        }
        if emptied(&s.config) {
            empty.push(s.name.clone());
        }
    }

    // Replacing media: nothing is deleted for an item that gets no new file.
    if !nodes.is_empty() && m.steps.iter().any(|s| s.name == crate::bundle::DELETE_OLD_MEDIA) {
        let site = crate::site::Site::new(cfg, Some(&m.site))?;
        let mut keep_old: HashSet<String> = HashSet::new();
        for nid in &nodes {
            keep_old.extend(site.media_ids(nid).with_context(|| {
                format!("couldn't read the media of node {nid}, so organise can't make sure its old media is kept - nothing was ingested; try again")
            })?);
        }
        let p = dir.join(format!("{}.csv", crate::bundle::DELETE_OLD_MEDIA));
        let mut r = csv::Reader::from_path(&p).with_context(|| format!("reading {}", p.display()))?;
        let h = r.headers()?.clone();
        let c = h.iter().position(|c| c == "media_id").with_context(|| format!("{} has no media_id column", p.display()))?;
        let rows: Vec<csv::StringRecord> = r.records().collect::<std::result::Result<_, _>>()?;
        let keep: Vec<_> = rows.into_iter().filter(|r| !keep_old.contains(r.get(c).unwrap_or("").trim())).collect();
        if keep.is_empty() {
            empty.push(crate::bundle::DELETE_OLD_MEDIA.to_string());
        }
        // First: a crash between the writes must never leave a deletion without its upload.
        writes.insert(0, (p, h, keep));
    }

    // Added to what an earlier run of this bundle left out.
    let list_path = dir.join(BLOCKED);
    let mut all: BTreeMap<(String, String), BlockedRow> = BTreeMap::new();
    if let Ok(mut r) = csv::Reader::from_path(&list_path) {
        for row in r.deserialize::<BlockedRow>().flatten() {
            all.insert((row.identifier.clone(), row.file.clone()), row);
        }
    }
    all.extend(list.into_iter().map(|row| ((row.identifier.clone(), row.file.clone()), row)));
    let mut w = csv::Writer::from_path(&list_path).with_context(|| format!("writing {}", list_path.display()))?;
    for row in all.values() {
        w.serialize(row)?;
    }
    w.flush()?;
    for (p, h, keep) in &writes {
        crate::run::replace_csv(p, h, &keep.iter().collect::<Vec<_>>())?;
    }
    Ok(LeftOut { items, list: list_path, empty })
}

impl Outcome {
    pub fn summary(&self) -> Option<String> {
        (!self.reencoded.is_empty()).then(|| format!("{} file(s) re-encoded to get past the site firewall (see {MANIFEST})", self.reencoded.len()))
    }
}

/// Which files to probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Before an ingest: only JPEGs, the files organise can fix.
    Jpegs,
    /// Repairing a run: every file that failed, to name what blocked it.
    All,
}

/// Probe the bundle's files; in `Auto` mode re-encode the blocked JPEGs and
/// point the CSVs at the copies. When a JPEG stays blocked at every quality (in
/// `ProbeOnly` mode: when any file is blocked), `Event::CantUpload` asks
/// whether to leave those items out (`--skip-blocked` answers yes); if not,
/// this fails before anything is ingested.
pub fn prepare(cfg: &Config, dir: &Path, m: &Manifest, mode: WafReencode, scope: Scope, ev: &mut dyn FnMut(Event)) -> Result<Outcome> {
    let (csvs, files) = uploads(cfg, dir, m)?;
    let files: Vec<Upload> = files.into_iter().filter(|u| scope == Scope::All || is_jpeg(&u.path)).collect();
    let mut out = Outcome::default();
    if files.is_empty() || mode == WafReencode::Off {
        return Ok(out);
    }
    let (retry, max) = retry_settings(dir, m);
    let prober = Prober::new(&m.host, retry, max)?;
    let say = |ev: &mut dyn FnMut(Event), s: String| ev(Event::Line(&s));
    say(ev, format!(
        "\n== firewall check: {} {}, sent one at a time without a login (Drupal saves nothing) ==",
        files.len(),
        if scope == Scope::Jpegs { "JPEG(s)" } else { "file(s)" }
    ));
    let copies = dir.join("reencoded");
    let base = common_parent(&files.iter().filter(|u| !u.path.starts_with(&copies)).map(|u| u.path.as_path()).collect::<Vec<_>>());
    let mut swap: HashMap<String, String> = HashMap::new();
    let mut failed: Vec<CantUpload> = Vec::new();
    let mut still_blocked = 0;
    let stopped = || anyhow::anyhow!("stopped during the firewall check; nothing was ingested");
    // Files that passed before on this site (md5 and size): not sent again.
    let cache_path = cfg.g_root.join("logs/organise").join(format!("{}-firewall-passed.txt", m.site));
    let cached: std::collections::HashSet<String> = fs::read_to_string(&cache_path).map(|t| t.lines().map(str::to_string).collect()).unwrap_or_default();
    let mut silent = 0; // answers missed in a row
    let mut sent = 0;
    for u in &files {
        if crate::progress::cancelled_here() {
            return Err(stopped());
        }
        // Copies organise made: checked when they were made.
        if u.path.starts_with(&copies) {
            ev(Event::Record);
            continue;
        }
        let key = match fs::metadata(&u.path).map_err(anyhow::Error::from).and_then(|meta| Ok(format!("{} {}", md5_file(&u.path)?, meta.len()))) {
            Ok(k) => k,
            Err(e) => {
                // Not the site's doing: not counted as "no answer".
                let e = format!("{e:#}");
                say(ev, format!("Warning: can't read {} for the firewall check ({e})", u.cell));
                out.unknown.push((u.cell.clone(), e));
                ev(Event::Record);
                continue;
            }
        };
        // A repair checks again what failed, even if it passed a check before.
        if scope == Scope::Jpegs && cached.contains(&key) {
            ev(Event::Record);
            continue;
        }
        if sent > 0 && !crate::progress::sleep(PAUSE) {
            return Err(stopped());
        }
        sent += 1;
        let probed_at = utc_now();
        let verdict = prober.probe(&u.path, &u.cell, &u.media_type, &u.field);
        // A stop during the probe reads as "no answer": it isn't one.
        if crate::progress::cancelled_here() {
            return Err(stopped());
        }
        out.probed += 1;
        ev(Event::Record);
        if matches!(verdict, Verdict::Unknown(_)) {
            silent += 1;
            if silent >= 5 {
                bail!("the site gave no answer to the firewall check 5 times in a row ({}) - nothing was ingested. Try again later, or ingest with --no-firewall-check", match &verdict { Verdict::Unknown(e) => e.as_str(), _ => "" });
            }
        } else {
            silent = 0;
        }
        let id = match verdict {
            Verdict::Passed { .. } => {
                // Saved as it goes, so a stop later keeps what was learned.
                use std::io::Write;
                let _ = fs::create_dir_all(cache_path.parent().unwrap_or(Path::new(".")));
                if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&cache_path) {
                    let _ = writeln!(f, "{key}");
                }
                continue;
            }
            Verdict::Unknown(e) => {
                say(ev, format!("Warning: the firewall check for {} got no answer ({e}) - uploading it as it is", u.cell));
                out.unknown.push((u.cell.clone(), e));
                continue;
            }
            Verdict::Blocked { support_id } => support_id,
        };
        let id_text = id.clone().unwrap_or_else(|| "none given".into());
        if mode == WafReencode::ProbeOnly || !is_jpeg(&u.path) {
            say(ev, format!(
                "ERROR: the site firewall blocks {} (support ID {id_text}){}",
                u.cell,
                if is_jpeg(&u.path) {
                    " - probe-only: not re-encoded"
                } else {
                    " - not a JPEG, so not changed; it can't be uploaded until UFV IT adds a firewall exclusion"
                }
            ));
            out.blocked.push((u.cell.clone(), id));
            continue;
        }
        say(ev, format!("The site firewall blocks {} (support ID {id_text}) - saving a copy again", u.cell));
        let dst = reencoded_path(dir, &base, &u.path);
        // Never anywhere but under reencoded/, and never the original.
        if !dst.starts_with(&copies) || dst == u.path {
            bail!("internal error: the copy of {} would be written to {}", u.cell, dst.display());
        }
        let mut ids: Vec<String> = id.into_iter().collect();
        let mut done = None;
        let mut why: Option<String> = None;
        for q in PRESETS {
            if let Err(e) = q.make(&u.path, &dst) {
                if let Preset::Lossless(n) = q {
                    if n == 0 {
                        say(ev, format!("  no lossless copy: {e:#}"));
                    }
                    continue;
                }
                why = Some(format!("couldn't re-encode it: {e:#}"));
                break;
            }
            if !crate::progress::sleep(PAUSE) {
                return Err(stopped());
            }
            let verdict = prober.probe(&dst, &u.cell, &u.media_type, &u.field);
            if crate::progress::cancelled_here() {
                return Err(stopped());
            }
            match verdict {
                Verdict::Passed { .. } => {
                    done = Some(q);
                    break;
                }
                Verdict::Blocked { support_id } => {
                    say(ev, format!("  {q}: still blocked (support ID {})", support_id.as_deref().unwrap_or("none given")));
                    ids.extend(support_id);
                }
                Verdict::Unknown(e) => {
                    why = Some(format!("the site gave no answer to the check of the copy ({e})"));
                    break;
                }
            }
        }
        match done {
            Some(q) => {
                let cell = crate::bundle::csv_path(&dst);
                say(ev, format!("  {q}: passes - {cell}"));
                out.reencoded.push(Reencoded {
                    original_path: crate::bundle::csv_path(&u.path),
                    original_md5: md5_file(&u.path)?,
                    reencoded_path: crate::bundle::csv_path(&dst),
                    reencoded_md5: md5_file(&dst)?,
                    quality: match q {
                        Preset::Lossless(_) => "lossless".into(),
                        Preset::Quality(q) => q.to_string(),
                    },
                    support_ids: ids.join(";"),
                    probed_at,
                });
                swap.insert(u.cell.clone(), cell);
            }
            None => {
                let _ = fs::remove_file(&dst);
                let why = match why {
                    Some(why) => format!("blocked, and {why}"),
                    None => {
                        still_blocked += 1;
                        format!("still blocked, also at quality {}", QUALITIES.map(|q| q.to_string()).join("/"))
                    }
                };
                say(ev, "  can't be uploaded".into());
                failed.push(CantUpload { cell: u.cell.clone(), why, support_ids: ids });
            }
        }
    }
    if !out.reencoded.is_empty() {
        let p = save_manifest(dir, &out.reencoded)?;
        rewrite_csvs(&csvs, &swap)?;
        say(ev, format!("{} - {}", out.summary().unwrap_or_default(), p.display()));
    }
    if mode == WafReencode::ProbeOnly {
        failed.extend(out.blocked.iter().map(|(cell, id)| CantUpload {
            cell: cell.clone(),
            why: "blocked, and not re-encoded (probe-only)".into(),
            support_ids: id.iter().cloned().collect(),
        }));
    }
    if !failed.is_empty() {
        let skip = std::cell::Cell::new(crate::run::SKIP_BLOCKED.load(std::sync::atomic::Ordering::Relaxed));
        if !skip.get() {
            ev(Event::CantUpload { files: &failed, skip: &skip });
        }
        if crate::progress::cancelled_here() {
            return Err(stopped());
        }
        if !skip.get() {
            let shown: Vec<String> = failed.iter().take(8).map(|f| format!("{}: {}", f.cell, f.why)).collect();
            bail!(
                "nothing was ingested: {} blocked file(s) can't be uploaded, and the originals are never uploaded instead. To leave them out and ingest the rest, start the ingest again and press s, or add --skip-blocked.{} Files: {}{}",
                failed.len(),
                if still_blocked > 0 { " To get them in, ask UFV IT for a firewall exclusion and quote the support IDs (listed in the output)." } else { "" },
                shown.join("; "),
                if failed.len() > shown.len() { format!("; +{} more", failed.len() - shown.len()) } else { String::new() }
            );
        }
        let left = leave_out(cfg, dir, m, &csvs, &failed)?;
        say(ev, left.summary());
        ev(Event::LeftOut(&left));
        out.left_out = Some(left);
    }
    if out.blocked.is_empty() && out.reencoded.is_empty() && out.left_out.is_none() {
        let skipped = files.len() - out.probed;
        say(ev, format!("  all pass ({} sent{})", out.probed, if skipped > 0 { format!(", {skipped} passed before and not sent again") } else { String::new() }));
    }
    Ok(out)
}

// --- repairing a finished run ---------------------------------------------------

/// "Media for <path> not created" lines in a Workbench log, minus files a
/// later line says were created.
pub fn failed_media(log: &str) -> Vec<String> {
    let mut last: BTreeMap<String, bool> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for line in log.lines() {
        let Some(at) = line.find("Media for ") else { continue };
        let rest = &line[at + "Media for ".len()..];
        // Other lines start the same way: "additional_files" columns, "node ..".
        if rest.starts_with("\"additional_files\"") || rest.starts_with("file \"") || rest.starts_with("node ") {
            continue;
        }
        // create: Media for /a.jpg not created / created.
        // add_media: Media for "/a.jpg" not created / created and added to ...
        let (path, ok) = if let Some(p) = rest.find(" not created") {
            (&rest[..p], false)
        } else if let Some(p) = rest.find(" created and added to ") {
            (&rest[..p], true)
        } else if let Some(p) = rest.rfind(" created.") {
            (&rest[..p], true)
        } else {
            continue;
        };
        let path = path.trim();
        let path = path.strip_prefix('"').and_then(|p| p.strip_suffix('"')).unwrap_or(path).to_string();
        if !last.contains_key(&path) {
            order.push(path.clone());
        }
        last.insert(path, ok);
    }
    order.into_iter().filter(|p| last.get(p) == Some(&false)).collect()
}

/// csv id -> node id from Workbench's id map (SQLite), read with Workbench's
/// own Python so organise needs no SQLite of its own.
fn id_map(cfg: &Config, db: &Path, host: &str, ids: &[String]) -> Result<HashMap<String, String>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    const SCRIPT: &str = "import json,sqlite3,sys\n\
db,host,ids=sys.argv[1],sys.argv[2],json.loads(sys.argv[3])\n\
c=sqlite3.connect('file:'+db+'?mode=ro',uri=True)\n\
out={}\n\
for i in ids:\n\
  r=c.execute('select node_id from csv_id_to_node_id_map where csv_id=? and (host=? or host is null or host=\"\") order by timestamp desc, rowid desc limit 1',(i,host)).fetchone()\n\
  if r and r[0]: out[i]=str(r[0])\n\
print(json.dumps(out))\n";
    let root = cfg.workbench_root();
    let o = std::process::Command::new("uv")
        .arg("run")
        .arg("--project")
        .arg(&root)
        .arg("python")
        .arg("-I")
        .arg("-c")
        .arg(SCRIPT)
        .arg(db)
        .arg(host)
        .arg(serde_json::to_string(ids)?)
        .current_dir(&root)
        .output()
        .context("couldn't start uv to read the id map")?;
    if !o.status.success() {
        bail!("couldn't read the id map {}: {}", db.display(), String::from_utf8_lossy(&o.stderr).trim());
    }
    serde_json::from_slice(&o.stdout).context("the id map reader gave no JSON")
}

/// For a finished bundle whose logs have "Media for <path> not created": an
/// add_media bundle in <bundle>/repair-media/ for those files (by node ID,
/// from the run's id map - the nodes exist already and are not made again).
/// The failed files are probed (any type) and blocked JPEGs re-encoded, as
/// before an ingest. Run it with `organise ingest <bundle>/repair-media`.
pub fn repair(cfg: &Config, dir: &Path, ev: &mut dyn FnMut(Event)) -> Result<Option<PathBuf>> {
    use crate::rollback::yaml_value;
    let dir = dunce::canonicalize(dir).with_context(|| format!("no bundle folder at {}", dir.display()))?;
    let m = Manifest::read(&dir)?;
    let say = |ev: &mut dyn FnMut(Event), s: String| ev(Event::Line(&s));
    // A rewritten CSV names the copies: map the originals the logs name to them.
    let copies: HashMap<String, String> = csv::Reader::from_path(dir.join(MANIFEST))
        .ok()
        .map(|mut r| r.deserialize::<Reencoded>().flatten().map(|x| (x.original_path, crate::bundle::csv_path(Path::new(&x.reencoded_path)))).collect())
        .unwrap_or_default();
    let mut by_node: Vec<(String, String)> = Vec::new(); // (file, node id)
    let mut need_map: Vec<(String, String)> = Vec::new(); // (file, csv id)
    let mut id_map_db: Option<PathBuf> = None;
    for config in configs(&dir, &m) {
        let Ok(text) = fs::read_to_string(&config) else { continue };
        let task = yaml_value(&text, "task").unwrap_or_default();
        if task != "create" && task != "add_media" {
            continue;
        }
        if id_map_db.is_none() {
            id_map_db = yaml_value(&text, "csv_id_to_node_id_map_path").map(PathBuf::from);
        }
        let Some(log) = yaml_value(&text, "log_file_path") else { continue };
        let Ok(bytes) = fs::read(&log) else { continue };
        let failed = failed_media(&String::from_utf8_lossy(&bytes));
        if failed.is_empty() {
            continue;
        }
        let Some(input) = yaml_value(&text, "input_csv") else { continue };
        let mut r = csv::Reader::from_path(dir.join(&input))?;
        let h = r.headers()?.clone();
        let file_col = h.iter().position(|c| c == "file");
        let key_col = h.iter().position(|c| c == if task == "create" { "id" } else { "node_id" });
        let (Some(fc), Some(kc)) = (file_col, key_col) else { continue };
        let mut rows: HashMap<String, String> = HashMap::new();
        for rec in r.records().flatten() {
            rows.insert(rec.get(fc).unwrap_or("").trim().to_string(), rec.get(kc).unwrap_or("").to_string());
        }
        for f in failed {
            let key = rows.get(&f).or_else(|| copies.get(&f).and_then(|c| rows.get(c))).cloned();
            match key {
                Some(k) if task == "create" => need_map.push((f, k)),
                Some(k) => by_node.push((f, k)),
                None => say(ev, format!("Warning: {f} failed, but no row of {input} names it - left out")),
            }
        }
    }
    if !need_map.is_empty() {
        let db = id_map_db.context("the bundle's configs don't name csv_id_to_node_id_map_path")?;
        let ids: Vec<String> = need_map.iter().map(|(_, k)| k.clone()).collect();
        let map = id_map(cfg, &db, &m.host, &ids)?;
        for (f, k) in need_map {
            match map.get(&k) {
                Some(nid) => by_node.push((f, nid.clone())),
                None => say(ev, format!("Warning: {f} (row {k}) failed and its node isn't in the id map - left out")),
            }
        }
    }
    if by_node.is_empty() {
        say(ev, "No \"Media for ... not created\" errors to repair in this bundle's logs.".into());
        return Ok(None);
    }
    by_node.sort();
    by_node.dedup();
    let out = dir.join("repair-media");
    fs::create_dir_all(&out)?;
    for e in fs::read_dir(&out)?.flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if n == "bundle.toml" || (n.starts_with("add-media-") && (n.ends_with(".csv") || n.ends_with(".config.yml"))) {
            let _ = fs::remove_file(e.path());
        }
    }
    let common = crate::bundle::common_yaml(cfg, &m.site, &out)?;
    let tag = format!("{}-repair-media", dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
    let logs = cfg.g_root.join("logs/organise");
    let mut by_type: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (f, nid) in &by_node {
        let ext = Path::new(f).extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
        by_type.entry(crate::bundle::workbench_media_type(&ext).to_string()).or_default().push((nid.clone(), f.clone()));
    }
    let mut steps = Vec::new();
    for (media, rows) in &by_type {
        let name = format!("add-media-{media}");
        let mut w = csv::Writer::from_path(out.join(format!("{name}.csv")))?;
        w.write_record(["node_id", "file"])?;
        for (nid, f) in rows {
            w.write_record([nid, f])?;
        }
        w.flush()?;
        let log = logs.join(format!("{tag}-{media}.log"));
        fs::write(
            out.join(format!("{name}.config.yml")),
            format!(
                "# Media that failed in {} - generated by organise repair-media.\ntask: add_media\nmedia_type: {media}\ninput_csv: {name}.csv\nallow_missing_files: false\nfixity_algorithm: md5\nlog_file_path: \"{}\"\n{common}\n",
                dir.display(),
                log.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"")
            ),
        )?;
        steps.push(crate::bundle::Step { name: name.clone(), config: format!("{name}.config.yml"), covers: vec![] });
    }
    let mut manifest = Manifest {
        site: m.site.clone(),
        host: m.host.clone(),
        source: m.source.clone(),
        created: crate::bundle::now_stamp(),
        collections: m.collections.clone(),
        components: 0,
        items: 0,
        files: by_node.len(),
        new_terms: 0,
        skipped_rows: 0,
        unmatched_files: 0,
        updates: 0,
        media: by_node.len(),
        steps,
    };
    fs::write(out.join("bundle.toml"), toml::to_string_pretty(&manifest)?)?;
    say(ev, format!("{} file(s) to add to nodes that have none, in {}", by_node.len(), out.display()));
    if crate::run::SKIP_FIREWALL_CHECK.load(std::sync::atomic::Ordering::Relaxed) {
        say(ev, "(firewall check skipped: --no-firewall-check - the files are added as they are)".into());
        return Ok(Some(out));
    }
    // Checked now even when the site's setting is off: that's what this is for.
    let mode = match cfg.waf_reencode(&m.site) {
        WafReencode::ProbeOnly => WafReencode::ProbeOnly,
        _ => WafReencode::Auto,
    };
    if let Some(left) = prepare(cfg, &out, &manifest, mode, Scope::All, ev)?.left_out {
        manifest.steps.retain(|s| !left.empty.contains(&s.name));
        manifest.files -= left.items.min(manifest.files);
        manifest.media = manifest.files;
        if manifest.steps.is_empty() {
            let _ = fs::remove_file(out.join("bundle.toml"));
            say(ev, "No files left to add.".into());
            return Ok(None);
        }
        fs::write(out.join("bundle.toml"), toml::to_string_pretty(&manifest)?)?;
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK_PAGE: &str = "<html><head><title>Request Rejected</title></head><body>The requested URL was rejected. Please consult with your administrator.<br><br>Your support ID is: 4f1c2a9e-7b3d-4e2a-9c51-0d8e6f3a1b27<br><br><a href='javascript:history.back();'>[Go Back]</a></body></html>";

    #[test]
    fn classifies_only_the_firewall_page_as_blocked() {
        assert!(BLOCK_PAGE.len() > 200 && BLOCK_PAGE.len() < 350);
        // server: volt-adc, no x-envoy-*: the firewall's own page.
        assert_eq!(
            classify(200, Some("text/html; charset=utf-8"), false, BLOCK_PAGE),
            Verdict::Blocked { support_id: Some("4f1c2a9e-7b3d-4e2a-9c51-0d8e6f3a1b27".into()) }
        );
        // Drupal's 403 to a probe without a login.
        assert_eq!(
            classify(403, Some("application/json"), true, r#"{"message":"The 'access content' permission is required."}"#),
            Verdict::Passed { status: 403 }
        );
        // A Drupal HTML page, even one that says "support ID": it came through Envoy.
        assert_eq!(classify(200, Some("text/html; charset=UTF-8"), true, "<html>Contact support ID 12345678</html>"), Verdict::Passed { status: 200 });
        // Other near misses.
        assert_eq!(classify(200, Some("text/html"), false, "<html>welcome</html>"), Verdict::Passed { status: 200 });
        assert_eq!(classify(200, Some("application/json"), false, BLOCK_PAGE), Verdict::Passed { status: 200 });
        assert_eq!(classify(401, Some("text/html"), false, BLOCK_PAGE), Verdict::Passed { status: 401 });
        assert_eq!(support_id("Support  ID: 123456789"), Some("123456789".into()));
        assert_eq!(support_id("SUPPORT\nid is 18071629873712458"), Some("18071629873712458".into()));
        assert_eq!(support_id("support id"), None);
    }

    #[test]
    fn quote_plus_matches_python() {
        assert_eq!(quote_plus("C:/a b/\u{f1}.jpg"), "C%3A%2Fa+b%2F%C3%B1.jpg");
    }

    /// A small EXIF block (TIFF, little-endian) with Orientation = 6.
    fn exif() -> Vec<u8> {
        let mut v = b"II*\0\x08\0\0\0".to_vec();
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&0x0112u16.to_le_bytes());
        v.extend_from_slice(&3u16.to_le_bytes());
        v.extend_from_slice(&1u32.to_le_bytes());
        v.extend_from_slice(&6u32.to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        v
    }

    fn sample(path: &Path, sampling: jpeg_encoder::SamplingFactor) {
        use jpeg_encoder::{ColorType, Encoder};
        let (w, h) = (96u16, 64u16);
        let mut px = Vec::new();
        for y in 0..h {
            for x in 0..w {
                px.extend_from_slice(&[(x * 2) as u8, (y * 3) as u8, ((x + y) % 256) as u8]);
            }
        }
        let mut out = Vec::new();
        let mut e = Encoder::new(&mut out, 88);
        e.set_sampling_factor(sampling);
        e.add_exif_metadata(&exif()).unwrap();
        let mut xmp = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
        xmp.extend_from_slice(br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:dc="http://purl.org/dc/elements/1.1/" dc:title="2024_19_38_005"/></rdf:RDF></x:xmpmeta>"#);
        e.add_app_segment(1, xmp).unwrap();
        e.add_icc_profile(&[7u8; 3000]).unwrap();
        e.encode(&px, w, h, ColorType::Rgb).unwrap();
        // And a comment segment, which the encoder can't add itself.
        let text = b"scanned at UFV";
        let mut com = vec![0xFF, 0xFE];
        com.extend_from_slice(&((text.len() + 2) as u16).to_be_bytes());
        com.extend_from_slice(text);
        fs::write(path, splice_meta(&out, &[com])).unwrap();
    }

    #[test]
    fn reencode_keeps_size_metadata_and_subsampling_and_leaves_the_original() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("access/box/2024_19_38_005.jpg");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        sample(&src, jpeg_encoder::SamplingFactor::F_2_2);
        let before = fs::read(&src).unwrap();
        let md5_before = md5_file(&src).unwrap();
        let dst = t.path().join("bundle/reencoded/box/2024_19_38_005.jpg");
        reencode(&src, &dst, 95).unwrap();

        assert_eq!(fs::read(&src).unwrap(), before, "the original changed");
        assert_eq!(md5_file(&src).unwrap(), md5_before);
        let after = fs::read(&dst).unwrap();
        assert_ne!(after, before);
        let (a, b) = (jpeg_head(&before).unwrap(), jpeg_head(&after).unwrap());
        // EXIF (Orientation 6 untouched), XMP, ICC, COM: the same bytes, in the same order.
        assert_eq!(a.meta, b.meta);
        assert_eq!(a.meta.len(), 4);
        assert_eq!(b.luma, (2, 2));
        assert_eq!(b.components, 3);
        let (w1, h1, f1, _) = decode(&before).unwrap();
        let (w2, h2, f2, _) = decode(&after).unwrap();
        assert_eq!((w1, h1, f1), (w2, h2, f2));
        let mut d = jpeg_decoder::Decoder::new(after.as_slice());
        d.decode().unwrap();
        assert_eq!(d.icc_profile().unwrap(), vec![7u8; 3000]);
        assert_eq!(d.exif_data().unwrap(), exif().as_slice());
        assert!(d.xmp_data().is_some_and(|x| x.windows(14).any(|w| w == b"2024_19_38_005")));
    }

    #[test]
    fn reencode_keeps_no_subsampling() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("a.jpg");
        sample(&src, jpeg_encoder::SamplingFactor::F_1_1);
        let dst = t.path().join("b.jpg");
        reencode(&src, &dst, 92).unwrap();
        assert_eq!(jpeg_head(&fs::read(&dst).unwrap()).unwrap().luma, (1, 1));
    }

    #[test]
    fn grey_and_cmyk_jpegs_come_out_the_same_kind() {
        use jpeg_encoder::{ColorType, Encoder};
        let t = tempfile::tempdir().unwrap();
        for (name, color, bpp) in [("grey.jpg", ColorType::Luma, 1usize), ("cmyk.jpg", ColorType::Cmyk, 4)] {
            let px: Vec<u8> = (0..64 * 48 * bpp).map(|i| (i * 7 % 251) as u8).collect();
            let mut out = Vec::new();
            Encoder::new(&mut out, 90).encode(&px, 64, 48, color).unwrap();
            let src = t.path().join(name);
            fs::write(&src, &out).unwrap();
            let dst = t.path().join(format!("re-{name}"));
            reencode(&src, &dst, 95).unwrap();
            let (_, _, f1, _) = decode(&out).unwrap();
            let (_, _, f2, _) = decode(&fs::read(&dst).unwrap()).unwrap();
            assert_eq!(f1, f2, "{name}");
        }
    }

    #[test]
    fn not_a_jpeg_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("a.jpg");
        fs::write(&src, b"II*\0 not really").unwrap();
        assert!(reencode(&src, &t.path().join("b.jpg"), 95).is_err());
        assert!(!t.path().join("b.jpg").exists());
    }

    #[test]
    fn csvs_point_at_the_copies_and_the_manifest_has_their_md5() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path();
        let src = dir.join("access/a.jpg");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        sample(&src, jpeg_encoder::SamplingFactor::F_2_2);
        let items = dir.join("items.csv");
        let cell = crate::bundle::csv_path(&src);
        fs::write(&items, format!("id,title,file\n2024_19_38_005,\"A, b\",{cell}\n2024_19_38_004,c,/x/other.jpg\n")).unwrap();
        let dst = reencoded_path(dir, &dir.join("access"), &src);
        assert_eq!(dst, dir.join("reencoded/a.jpg"));
        reencode(&src, &dst, 95).unwrap();
        let mut swap = HashMap::new();
        swap.insert(cell.clone(), crate::bundle::csv_path(&dst));
        assert_eq!(rewrite_csvs(std::slice::from_ref(&items), &swap).unwrap(), 1);
        let rows: Vec<csv::StringRecord> = csv::Reader::from_path(&items).unwrap().records().map(|x| x.unwrap()).collect();
        assert_eq!(&rows[0][2], crate::bundle::csv_path(&dst));
        assert_eq!(&rows[0][1], "A, b");
        assert_eq!(&rows[1][2], "/x/other.jpg");

        let row = Reencoded {
            original_path: src.to_string_lossy().into(),
            original_md5: md5_file(&src).unwrap(),
            reencoded_path: dst.to_string_lossy().into(),
            reencoded_md5: md5_file(&dst).unwrap(),
            quality: "lossless".into(),
            support_ids: "abc123456".into(),
            probed_at: utc_now(),
        };
        let p = save_manifest(dir, std::slice::from_ref(&row)).unwrap();
        // Saved again: one row per original, the newest.
        let newer = Reencoded { quality: "92".into(), ..row.clone() };
        save_manifest(dir, std::slice::from_ref(&newer)).unwrap();
        let text = fs::read_to_string(&p).unwrap();
        assert!(text.starts_with("original_path,original_md5,reencoded_path,reencoded_md5,quality,support_ids,probed_at\n"));
        let back: Vec<Reencoded> = csv::Reader::from_path(&p).unwrap().deserialize().map(|x| x.unwrap()).collect();
        assert_eq!(back, vec![newer]);
        // Workbench hashes the file the CSV names and compares that with
        // Drupal's: the copy's md5, as the manifest records - not the original's.
        assert_eq!(md5_file(&PathBuf::from(&rows[0][2])).unwrap(), back[0].reencoded_md5);
        assert_ne!(back[0].reencoded_md5, back[0].original_md5);
    }

    #[test]
    fn checksums_are_kept_for_the_copy() {
        let t = tempfile::tempdir().unwrap();
        let log = t.path().join("x.log");
        fs::write(&log, "30-Nov-26 10:00:00 - INFO - workbench_utils.py - 5482 - Local and Drupal md5 checksums for file \"/b/reencoded/a.jpg\" (0cc175b9c0f1b6a831c399e269772661) match.\n").unwrap();
        let cfgf = t.path().join("c.yml");
        fs::write(&cfgf, format!("log_file_path: {}\ninput_csv: items.csv\n", log.display())).unwrap();
        let sums = crate::fixity::collect(t.path(), &[(cfgf, log, 0)]);
        assert_eq!(sums.len(), 1);
        assert_eq!(sums[0].file, "/b/reencoded/a.jpg");
    }

    #[test]
    fn finds_media_that_failed_and_stayed_failed() {
        let log = "\
x - ERROR - Media for /a/1.jpg not created (HTTP respone code 200).
x - ERROR - Media for /a/2.jpg not created (HTTP respone code 200).
x - INFO - Media for /a/2.jpg created.
x - ERROR - Media for \"additional_files\" CSV column \"x\" in row with ID \"y\" not created
x - ERROR - Media for /a/3 b.jpg not created (HTTP respone code 200).
";
        assert_eq!(failed_media(log), vec!["/a/1.jpg".to_string(), "/a/3 b.jpg".to_string()]);
        let add_media = "\
x - ERROR - Media for \"/a/4.jpg\" not created (HTTP respone code 200).
x - ERROR - Media for \"/a/5.jpg\" not created (HTTP respone code 200).
x - INFO - Media for \"/a/5.jpg\" created and added to https://x/node/9.
";
        assert_eq!(failed_media(add_media), vec!["/a/4.jpg".to_string()]);
    }

    #[test]
    fn copies_never_land_outside_reencoded() {
        let dir = Path::new("/b");
        // No common folder (Windows: other drives give an empty base).
        let p = reencoded_path(dir, Path::new(""), Path::new("/x/y/a.jpg"));
        assert!(p.starts_with("/b/reencoded") && p.ends_with("a.jpg"), "{p:?}");
        assert_ne!(reencoded_path(dir, Path::new(""), Path::new("/x/a.jpg")), reencoded_path(dir, Path::new(""), Path::new("/z/a.jpg")));
        assert_eq!(reencoded_path(dir, Path::new("/x"), Path::new("/x/y/a.jpg")), Path::new("/b/reencoded/y/a.jpg"));
    }

    /// A fake firewall on localhost: blocks bodies whose md5 is in `blocked`,
    /// says node N has media N0, and answers like Drupal (403 + x-envoy-upstream-service-time) otherwise.
    fn fake_site(blocked: Vec<String>) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host = format!("http://{}", l.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut len = 0usize;
                let mut first = String::new();
                r.read_line(&mut first).unwrap();
                loop {
                    let mut h = String::new();
                    r.read_line(&mut h).unwrap();
                    if h.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                    assert!(!h.to_ascii_lowercase().starts_with("authorization"), "a probe sent credentials");
                }
                let mut body = vec![0; len];
                r.read_exact(&mut body).unwrap();
                use md5::{Digest, Md5};
                let sum: String = Md5::digest(&body).iter().map(|b| format!("{b:02x}")).collect();
                log.lock().unwrap().push(first.split_whitespace().nth(1).unwrap_or("").to_string());
                let mut s = s;
                if let Some(nid) = first.strip_prefix("GET /node/").and_then(|r| r.split('/').next()) {
                    let body = format!("[{{\"mid\":[{{\"value\":{nid}0}}]}}]");
                    let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                } else if blocked.contains(&sum) {
                    let _ = write!(s, "HTTP/1.1 200 OK
server: volt-adc
content-type: text/html
content-length: {}
connection: close

{BLOCK_PAGE}", BLOCK_PAGE.len());
                } else {
                    let _ = write!(s, "HTTP/1.1 403 Forbidden
x-envoy-upstream-service-time: 3
content-type: application/json
content-length: 2
connection: close

{{}}");
                }
            }
        });
        (host, seen)
    }

    #[test]
    fn prepare_reencodes_only_the_blocked_jpeg_and_points_the_bundle_at_it() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path();
        let access = dir.join("access");
        fs::create_dir_all(access.join("box")).unwrap();
        let bad = access.join("box/2024_19_38_005.jpg");
        let good = access.join("2024_19_38_004.jpg");
        let tif = access.join("2024_19_38_006.tif");
        sample(&bad, jpeg_encoder::SamplingFactor::F_2_2);
        sample(&good, jpeg_encoder::SamplingFactor::F_1_1);
        fs::write(&tif, b"II* big archival tiff").unwrap();
        let (host, seen) = fake_site(vec![md5_file(&bad).unwrap(), md5_file(&tif).unwrap()]);
        // The per-site cache of passed files goes under g/logs: a scratch g/ here.
        let cfg = Config::for_tests(&dir.join("g"), &host);
        let cell = |p: &Path| crate::bundle::csv_path(p);
        fs::write(
            dir.join("items.csv"),
            format!("id,title,file
005,a,{}
004,b,{}
006,c,{}
", cell(&bad), cell(&good), cell(&tif)),
        )
        .unwrap();
        fs::write(dir.join("items.config.yml"), "task: create
input_csv: items.csv
http_retry_on_status_codes: [429]
http_max_retries: 2
").unwrap();
        let m = Manifest {
            site: "dev".into(), host: host.clone(), source: String::new(), created: String::new(), collections: vec![],
            components: 0, items: 3, files: 3, new_terms: 0, skipped_rows: 0, unmatched_files: 0, updates: 0, media: 0,
            steps: vec![crate::bundle::Step { name: "items".into(), config: "items.config.yml".into(), covers: vec![] }],
        };
        let mut lines = Vec::new();
        let out = prepare(&cfg, dir, &m, WafReencode::Auto, Scope::Jpegs, &mut |e| {
            if let Event::Line(l) = e {
                lines.push(l.to_string());
            }
        })
        .unwrap();
        // Two JPEGs probed, the copy once more; the TIFF never sent.
        assert_eq!(out.probed, 2);
        let paths = seen.lock().unwrap().clone();
        assert_eq!(paths.len(), 3, "{paths:?}");
        assert!(paths.iter().all(|p| p == "/file/upload/media/image/field_media_image?_format=json"), "{paths:?}");
        assert_eq!(out.reencoded.len(), 1);
        let copy = dir.join("reencoded/box/2024_19_38_005.jpg");
        assert!(copy.is_file());
        let rows: Vec<csv::StringRecord> = csv::Reader::from_path(dir.join("items.csv")).unwrap().records().map(|r| r.unwrap()).collect();
        assert_eq!(&rows[0][2], cell(&copy));
        assert_eq!(&rows[1][2], cell(&good));
        assert_eq!(&rows[2][2], cell(&tif));
        // Not a pixel changed, nor the metadata.
        assert_eq!(out.reencoded[0].quality, "lossless");
        let (a, b) = (fs::read(&bad).unwrap(), fs::read(&copy).unwrap());
        assert!(a != b && decode(&a).unwrap() == decode(&b).unwrap());
        assert_eq!(jpeg_head(&a).unwrap(), jpeg_head(&b).unwrap());
        assert_eq!(out.reencoded[0].support_ids, "4f1c2a9e-7b3d-4e2a-9c51-0d8e6f3a1b27");
        assert!(dir.join(MANIFEST).is_file());
        assert_eq!(out.summary().unwrap(), "1 file(s) re-encoded to get past the site firewall (see reencoded/manifest.csv)");

        // Run again: the copy is under reencoded/ and the good JPEG passed
        // before (cached for the site), so nothing is sent.
        let before = seen.lock().unwrap().len();
        let again = prepare(&cfg, dir, &m, WafReencode::Auto, Scope::Jpegs, &mut |_| {}).unwrap();
        assert_eq!(again.probed, 0);
        assert_eq!(seen.lock().unwrap().len(), before);

        // probe-only: reported, nothing changed, the ingest stops.
        fs::write(dir.join("items.csv"), format!("id,title,file
005,a,{}
", cell(&bad))).unwrap();
        let err = prepare(&cfg, dir, &m, WafReencode::ProbeOnly, Scope::Jpegs, &mut |_| {}).unwrap_err();
        assert!(format!("{err:#}").contains("probe-only"));
        assert!(fs::read_to_string(dir.join("items.csv")).unwrap().contains(&cell(&bad)));

        // Repair scope sends what failed even if it passed before.
        fs::write(dir.join("items.csv"), format!("id,title,file\n004,b,{}\n", cell(&good))).unwrap();
        assert_eq!(prepare(&cfg, dir, &m, WafReencode::Auto, Scope::All, &mut |_| {}).unwrap().probed, 1);

        // Repair scope: the TIFF is checked too, and only reported.
        fs::write(dir.join("items.csv"), format!("id,title,file
006,c,{}
", cell(&tif))).unwrap();
        let out = prepare(&cfg, dir, &m, WafReencode::Auto, Scope::All, &mut |_| {}).unwrap();
        assert_eq!(out.blocked.len(), 1);
        assert!(out.reencoded.is_empty());
    }

    /// The md5s of a JPEG and of every copy organise would make of it: blocking
    /// them all is a file that can't be uploaded at any quality.
    fn hopeless(src: &Path) -> Vec<String> {
        let t = tempfile::tempdir().unwrap();
        let copy = t.path().join("copy.jpg");
        let mut out = vec![md5_file(src).unwrap()];
        for q in PRESETS {
            q.make(src, &copy).unwrap();
            out.push(md5_file(&copy).unwrap());
        }
        out
    }

    /// A blocked lossless copy isn't the end: the qualities come next.
    #[test]
    fn falls_back_to_saving_it_again() {
        let mut f = fixture();
        let all = hopeless(&f.bad);
        let (host, _) = fake_site(all[..3].to_vec());
        f.m.host = host;
        let (r, asked) = run_check(&f, false);
        assert_eq!((r.unwrap().reencoded[0].quality.as_str(), asked), ("95", 0));
    }

    /// A bundle: item 001 (good), 002 (bad), compound 003 (parts good + bad).
    struct Fixture {
        _t: tempfile::TempDir,
        dir: PathBuf,
        cfg: Config,
        m: Manifest,
        bad: PathBuf,
    }

    fn fixture() -> Fixture {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().to_path_buf();
        let (good, bad) = (dir.join("access/good.jpg"), dir.join("access/bad.jpg"));
        fs::create_dir_all(dir.join("access")).unwrap();
        sample(&good, jpeg_encoder::SamplingFactor::F_1_1);
        sample(&bad, jpeg_encoder::SamplingFactor::F_2_2);
        let (host, _) = fake_site(hopeless(&bad));
        let (g, b) = (crate::bundle::csv_path(&good), crate::bundle::csv_path(&bad));
        fs::write(
            dir.join("items.csv"),
            format!("id,parent_id,title,file\n001,S1,a,{g}\n002,S1,\"b, c\",{b}\n003,S1,comp,\n003-01,003,p1,{g}\n003-02,003,p2,{b}\n"),
        )
        .unwrap();
        fs::write(dir.join("items.config.yml"), "task: create\ninput_csv: items.csv\n").unwrap();
        let cfg = Config::for_tests(&dir.join("g"), &host);
        let m = Manifest {
            site: "dev".into(), host, source: String::new(), created: String::new(), collections: vec![],
            components: 0, items: 3, files: 4, new_terms: 0, skipped_rows: 0, unmatched_files: 0, updates: 0, media: 0,
            steps: vec![crate::bundle::Step { name: "items".into(), config: "items.config.yml".into(), covers: vec![] }],
        };
        Fixture { _t: t, dir, cfg, m, bad }
    }

    fn run_check(f: &Fixture, answer: bool) -> (Result<Outcome>, usize) {
        let mut asked = 0;
        let r = prepare(&f.cfg, &f.dir, &f.m, WafReencode::Auto, Scope::Jpegs, &mut |e| {
            if let Event::CantUpload { files, skip } = e {
                asked += files.len();
                skip.set(answer);
            }
        });
        (r, asked)
    }

    #[test]
    fn stopping_leaves_the_bundle_as_it_was() {
        let f = fixture();
        let before = fs::read_to_string(f.dir.join("items.csv")).unwrap();
        let (r, asked) = run_check(&f, false);
        let e = format!("{:#}", r.unwrap_err());
        assert_eq!(asked, 1);
        assert!(e.contains("nothing was ingested") && e.contains("--skip-blocked") && e.contains("bad.jpg"), "{e}");
        assert_eq!(fs::read_to_string(f.dir.join("items.csv")).unwrap(), before);
        assert!(!f.dir.join(BLOCKED).exists());
    }

    #[test]
    fn skipping_takes_whole_items_out_and_lists_them() {
        let f = fixture();
        let original = md5_file(&f.bad).unwrap();
        let left = run_check(&f, true).0.unwrap().left_out.unwrap();
        assert_eq!((left.items, left.empty.len()), (2, 0));
        let ids: Vec<String> = csv::Reader::from_path(f.dir.join("items.csv")).unwrap().records().map(|r| r.unwrap()[0].to_string()).collect();
        // The compound object goes with all its parts, never half of it.
        assert_eq!(ids, ["001"]);
        let list: Vec<BlockedRow> = csv::Reader::from_path(&left.list).unwrap().deserialize().map(|r| r.unwrap()).collect();
        let ids: Vec<&str> = list.iter().map(|r| r.identifier.as_str()).collect();
        assert_eq!(ids, ["002", "003-01", "003-02"]);
        assert!(list[0].organise_reason.contains("95/92/90") && list[0].support_ids.contains("4f1c2a9e"), "{:?}", list[0]);
        assert_eq!(list[1].organise_reason, "another file of 003 is blocked");
        assert_eq!(md5_file(&f.bad).unwrap(), original);
        assert!(!f.dir.join("reencoded/bad.jpg").exists());
        // Again: nothing left to ask about, and the list is kept.
        let (r, asked) = run_check(&f, false);
        assert!(r.unwrap().left_out.is_none() && asked == 0);
        assert!(left.list.is_file());
    }

    #[test]
    fn skipping_everything_drops_the_step_but_never_makes_empty_collections() {
        let mut f = fixture();
        let b = crate::bundle::csv_path(&f.bad);
        let csv = format!("id,parent_id,title,file\n002,S1,b,{b}\n");
        fs::write(f.dir.join("items.csv"), &csv).unwrap();
        fs::write(f.dir.join("components.config.yml"), "task: create\ninput_csv: components.csv\n").unwrap();
        fs::write(f.dir.join("components.csv"), "id,title\nS1,Series\n").unwrap();
        let items = f.m.steps.clone();
        f.m.steps = vec![crate::bundle::Step { name: "components".into(), config: "components.config.yml".into(), covers: vec!["items".into()] }];
        let e = format!("{:#}", run_check(&f, true).0.unwrap_err());
        assert!(e.contains("only empty collections"), "{e}");
        assert_eq!(fs::read_to_string(f.dir.join("items.csv")).unwrap(), csv);
        f.m.steps = items;
        assert_eq!(run_check(&f, true).0.unwrap().left_out.unwrap().empty, ["items"]);
    }

    #[test]
    fn an_item_that_gets_no_new_file_keeps_its_old_media() {
        let mut f = fixture();
        let (g, b) = (f.dir.join("access/good.jpg"), crate::bundle::csv_path(&f.bad));
        fs::write(f.dir.join("add-media-image.csv"), format!("node_id,file\n60,{}\n70,{b}\n", crate::bundle::csv_path(&g))).unwrap();
        fs::write(f.dir.join("add-media-image.config.yml"), "task: add_media\nmedia_type: image\ninput_csv: add-media-image.csv\n").unwrap();
        fs::write(f.dir.join("delete-old-media.csv"), "media_id\n600\n700\n").unwrap();
        fs::write(f.dir.join("delete-old-media.config.yml"), "task: delete_media\ninput_csv: delete-old-media.csv\n").unwrap();
        f.m.steps = ["add-media-image", crate::bundle::DELETE_OLD_MEDIA]
            .map(|n| crate::bundle::Step { name: n.into(), config: format!("{n}.config.yml"), covers: vec![] })
            .to_vec();
        let left = run_check(&f, true).0.unwrap().left_out.unwrap();
        assert_eq!((left.items, left.empty.len()), (1, 0));
        assert_eq!(fs::read_to_string(f.dir.join("delete-old-media.csv")).unwrap(), "media_id\n600\n");
        assert!(!fs::read_to_string(f.dir.join("add-media-image.csv")).unwrap().contains("70,"));
    }

    /// Stopped while the last file was being sent: that's a stop, not "no
    /// answer - uploading it as it is".
    #[test]
    fn a_stop_during_the_last_probe_stops_the_ingest() {
        let f = fixture();
        let job = std::sync::Arc::new(crate::progress::Progress::default());
        let _g = crate::progress::enter(job.clone());
        let mut m = f.m.clone();
        // Never answers: the probe is waiting to try again when the stop comes.
        m.host = "http://127.0.0.1:1".into();
        let b = crate::bundle::csv_path(&f.bad);
        fs::write(f.dir.join("items.csv"), format!("id,parent_id,title,file\n002,S1,b,{b}\n")).unwrap();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            job.cancel();
        });
        let e = prepare(&f.cfg, &f.dir, &m, WafReencode::Auto, Scope::Jpegs, &mut |_| {}).unwrap_err();
        stopper.join().unwrap();
        assert!(format!("{e:#}").contains("stopped during the firewall check"), "{e:#}");
    }

    #[test]
    fn utc_dates() {
        let s = utc_now();
        assert_eq!(s.len(), 20);
        assert!(s.starts_with("20") && s.ends_with('Z'));
    }

    /// ORGANISE_WAF_LIVE=1 ORGANISE_WAF_SAMPLES=<folder with 2024_19_38_005.jpg
    /// (blocked) and 2024_19_38_004.jpg (passes) from ingest_box002>: probes
    /// sacda.ufv.ca (ORGANISE_WAF_HOST to change it) without a login - Drupal
    /// saves nothing - and re-encodes the blocked sample.
    #[test]
    fn live_probe() {
        if std::env::var("ORGANISE_WAF_LIVE").as_deref() != Ok("1") {
            return;
        }
        let dir = PathBuf::from(std::env::var("ORGANISE_WAF_SAMPLES").expect("ORGANISE_WAF_SAMPLES"));
        let host = std::env::var("ORGANISE_WAF_HOST").unwrap_or_else(|_| "https://sacda.ufv.ca".into());
        let p = Prober::new(&host, vec![429], 5).unwrap();
        let probe = |f: &Path| p.probe(f, &f.to_string_lossy(), "image", "field_media_image");
        let good = probe(&dir.join("2024_19_38_004.jpg"));
        assert!(matches!(good, Verdict::Passed { .. }), "{good:?}");
        std::thread::sleep(PAUSE);
        let bad = dir.join("2024_19_38_005.jpg");
        let v = probe(&bad);
        assert!(matches!(v, Verdict::Blocked { .. }), "{v:?}");
        let t = tempfile::tempdir().unwrap();
        let dst = t.path().join("2024_19_38_005.jpg");
        reencode(&bad, &dst, 95).unwrap();
        std::thread::sleep(PAUSE);
        let v = probe(&dst);
        assert!(matches!(v, Verdict::Passed { .. }), "{v:?}");
    }
}
