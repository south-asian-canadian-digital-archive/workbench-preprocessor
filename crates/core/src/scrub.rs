//! Takes a string the site's firewall mistakes for an attack out of a JPEG,
//! without changing a pixel.
//!
//! F5's signature 200103389 (Windows "sc" execution attempt) looks for a
//! command separator, "sc" and a delimiter, such as ";sC\". The compressed data
//! of a JPEG is close to random, so now and then it holds those bytes. They
//! can't just be deleted: that would damage the picture. But a JPEG names its
//! own codes in its Huffman tables, and codes of the same length can trade
//! places. That gives other bytes that decode to exactly the same image.

use anyhow::{bail, Context, Result};

/// Codings tried for one copy; the one with the fewest matches is used.
const TRIES: u64 = 40;

/// How often the pattern is in these bytes: (with a delimiter a command line
/// would have, with any character that isn't part of a word). The exact rule
/// isn't public: the first is what it most likely matches, the second is the
/// widest it could be.
pub fn hits(b: &[u8]) -> (usize, usize) {
    let (mut likely, mut any) = (0, 0);
    for i in 1..b.len().saturating_sub(1) {
        if !(b[i].eq_ignore_ascii_case(&b's') && b[i + 1].eq_ignore_ascii_case(&b'c')) {
            continue;
        }
        let next = b.get(i + 2).copied();
        if next.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_') {
            continue;
        }
        let mut j = i;
        while j > 0 && matches!(b[j - 1], b' ' | b'\t' | b'+') {
            j -= 1;
        }
        if j == 0 || !matches!(b[j - 1], b';' | b'|' | b'&' | b'`' | b'(' | b'{' | b'\n' | b'\r') {
            continue;
        }
        any += 1;
        if next.is_none_or(|c| c.is_ascii_whitespace() || br#"+\/"'^%,;.<>&|"#.contains(&c)) {
            likely += 1;
        }
    }
    (likely, any)
}

struct Huff {
    /// Where the symbols are in the file.
    at: usize,
    symbols: Vec<u8>,
    /// Each code: (bits, length), in symbol order.
    codes: Vec<(u16, u8)>,
    /// The next 16 bits -> (code length, symbol index); length 0 = no such code.
    lookup: Vec<(u8, u8)>,
}

impl Huff {
    fn new(counts: &[u8], symbols: &[u8], at: usize) -> Result<Self> {
        let mut codes = Vec::new();
        let mut lookup = vec![(0u8, 0u8); 1 << 16];
        let mut code = 0u32;
        for (i, n) in counts.iter().enumerate() {
            let len = i as u32 + 1;
            for _ in 0..*n {
                if code >= 1 << len {
                    bail!("damaged Huffman table");
                }
                let from = (code << (16 - len)) as usize;
                lookup[from..from + (1 << (16 - len))].fill((len as u8, codes.len() as u8));
                codes.push((code as u16, len as u8));
                code += 1;
            }
            code <<= 1;
        }
        Ok(Self { at, symbols: symbols.to_vec(), codes, lookup })
    }

    /// Where each symbol goes: shuffled among the codes of its own length.
    fn shuffle(&self, rng: &mut u64) -> Vec<usize> {
        let mut to: Vec<usize> = (0..self.symbols.len()).collect();
        let mut start = 0;
        while start < to.len() {
            let len = self.codes[start].1;
            let end = start + self.codes[start..].iter().take_while(|c| c.1 == len).count();
            for i in (start + 1..end).rev() {
                // xorshift64: any spread will do, the same every time.
                *rng ^= *rng << 13;
                *rng ^= *rng >> 7;
                *rng ^= *rng << 17;
                to.swap(i, start + (*rng % (i - start + 1) as u64) as usize);
            }
            start = end;
        }
        to
    }
}

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
    acc: u64,
    n: u32,
}

impl Reader<'_> {
    fn fill(&mut self) {
        while self.n <= 48 {
            let byte = match (self.b.get(self.pos), self.b.get(self.pos + 1)) {
                (Some(0xFF), Some(0)) => {
                    self.pos += 2;
                    0xFF
                }
                (Some(0xFF), Some(0xFF)) => {
                    self.pos += 1;
                    continue;
                }
                // A marker or the end: 1s, like the padding.
                (Some(0xFF), _) | (None, _) => 0xFF,
                (Some(v), _) => {
                    self.pos += 1;
                    *v
                }
            };
            self.acc = self.acc << 8 | u64::from(byte);
            self.n += 8;
        }
    }

    fn take(&mut self, len: u32) -> u16 {
        if self.n < 16 {
            self.fill();
        }
        self.n -= len;
        ((self.acc >> self.n) & ((1 << len) - 1)) as u16
    }

    fn symbol(&mut self, t: &Huff) -> Result<usize> {
        if self.n < 16 {
            self.fill();
        }
        let (len, i) = t.lookup[((self.acc >> (self.n - 16)) & 0xFFFF) as usize];
        if len == 0 {
            bail!("damaged image data");
        }
        self.n -= u32::from(len);
        Ok(i as usize)
    }

    /// The marker the data ran up to.
    fn marker(&mut self) -> Result<u8> {
        self.fill();
        (self.acc, self.n) = (0, 0);
        match self.b.get(self.pos..self.pos + 2) {
            Some([0xFF, m]) => {
                self.pos += 2;
                Ok(*m)
            }
            _ => bail!("the image data doesn't end where it should"),
        }
    }
}

struct Writer {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Writer {
    fn put(&mut self, bits: u16, len: u32) {
        self.acc = self.acc << len | u64::from(bits);
        self.n += len;
        while self.n >= 8 {
            self.n -= 8;
            let byte = (self.acc >> self.n) as u8;
            self.out.push(byte);
            if byte == 0xFF {
                self.out.push(0);
            }
        }
    }

    fn marker(&mut self, m: u8) {
        if self.n > 0 {
            let pad = 8 - self.n;
            self.put((1 << pad) - 1, pad);
        }
        self.out.extend([0xFF, m]);
    }
}

/// A baseline JPEG with one scan, ready to be coded another way.
struct Jpeg<'a> {
    b: &'a [u8],
    /// Metadata segments (APPn), as ranges of the file.
    apps: Vec<std::ops::Range<usize>>,
    first_dht: usize,
    scan: usize,
    dc: [Option<Huff>; 4],
    ac: [Option<Huff>; 4],
    /// Per block of an MCU: its DC and AC table.
    blocks: Vec<(usize, usize)>,
    mcus: usize,
    restart: usize,
}

impl<'a> Jpeg<'a> {
    fn parse(b: &'a [u8]) -> Result<Self> {
        let cut = "damaged JPEG headers";
        if !b.starts_with(&[0xFF, 0xD8]) {
            bail!("not a JPEG");
        }
        let mut j = Jpeg { b, apps: vec![], first_dht: 0, scan: 0, dc: Default::default(), ac: Default::default(), blocks: vec![], mcus: 0, restart: 0 };
        // (id, h, v)
        let mut comps: Vec<(u8, usize, usize)> = Vec::new();
        let (mut w, mut h) = (0, 0);
        let mut i = 2;
        loop {
            while b.get(i..i + 2) == Some(&[0xFF, 0xFF]) {
                i += 1;
            }
            let Some(&[0xFF, m, l1, l2]) = b.get(i..i + 4) else { bail!(cut) };
            let end = i + 2 + usize::from(u16::from_be_bytes([l1, l2]));
            let d = b.get(i + 4..end).context(cut)?;
            match m {
                0xC0 | 0xC1 => {
                    if d.len() < 6 || d.len() < 6 + 3 * usize::from(d[5]) || d[0] != 8 {
                        bail!("not an 8-bit JPEG");
                    }
                    (h, w) = (usize::from(u16::from_be_bytes([d[1], d[2]])), usize::from(u16::from_be_bytes([d[3], d[4]])));
                    comps = d[6..].as_chunks::<3>().0.iter().map(|c| (c[0], usize::from(c[1] >> 4), usize::from(c[1] & 15))).collect();
                }
                0xC2 => bail!("progressive JPEG"),
                0xC3 | 0xC5..=0xC7 | 0xC9..=0xCF => bail!("lossless, hierarchical or arithmetic-coded JPEG"),
                0xC4 => {
                    if j.first_dht == 0 {
                        j.first_dht = i;
                    }
                    let mut p = 0;
                    while p < d.len() {
                        let counts = d.get(p + 1..p + 17).context(cut)?;
                        let n: usize = counts.iter().map(|c| usize::from(*c)).sum();
                        let symbols = d.get(p + 17..p + 17 + n).context(cut)?;
                        let t = if d[p] >> 4 == 0 { &mut j.dc } else { &mut j.ac };
                        let slot = t.get_mut(usize::from(d[p] & 15)).context(cut)?;
                        if n > 256 || slot.is_some() {
                            bail!("a Huffman table is given twice");
                        }
                        *slot = Some(Huff::new(counts, symbols, i + 4 + p + 17)?);
                        p += 17 + n;
                    }
                }
                0xDD => j.restart = usize::from(u16::from_be_bytes([*d.first().context(cut)?, *d.get(1).context(cut)?])),
                0xE0..=0xEF => j.apps.push(i + 4..end),
                0xDA => {
                    let n = usize::from(*d.first().context(cut)?);
                    if comps.is_empty() || comps.iter().any(|c| c.1 == 0 || c.2 == 0) || w == 0 || h == 0 || d.len() < 1 + 2 * n {
                        bail!(cut);
                    }
                    if n != comps.len() {
                        bail!("JPEG with more than one scan");
                    }
                    let (hm, vm) = (comps.iter().map(|c| c.1).max().unwrap_or(1), comps.iter().map(|c| c.2).max().unwrap_or(1));
                    for s in d[1..1 + 2 * n].as_chunks::<2>().0 {
                        let c = comps.iter().find(|c| c.0 == s[0]).context(cut)?;
                        let t = (usize::from(s[1] >> 4), usize::from(s[1] & 15));
                        if j.dc.get(t.0).is_none_or(Option::is_none) || j.ac.get(t.1).is_none_or(Option::is_none) {
                            bail!("a Huffman table is missing");
                        }
                        // A scan of one component goes block by block, whatever its factors.
                        let blocks = if n == 1 { 1 } else { c.1 * c.2 };
                        j.blocks.extend(std::iter::repeat_n(t, blocks));
                    }
                    let (mw, mh) = if n == 1 { (8, 8) } else { (8 * hm, 8 * vm) };
                    j.mcus = w.div_ceil(mw) * h.div_ceil(mh);
                    j.scan = end;
                    return Ok(j);
                }
                _ => {}
            }
            i = end;
        }
    }

    /// The same image with its codes shuffled, and where it ends in the source.
    fn recode(&self, seed: u64) -> Result<(Vec<u8>, usize)> {
        let mut rng = seed.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut head = self.b[..self.scan].to_vec();
        let mut plan = |tables: &[Option<Huff>; 4]| -> [Vec<usize>; 4] {
            std::array::from_fn(|k| {
                let Some(t) = &tables[k] else { return vec![] };
                let to = t.shuffle(&mut rng);
                for (i, p) in to.iter().enumerate() {
                    head[t.at + p] = t.symbols[i];
                }
                to
            })
        };
        let (dc_to, ac_to) = (plan(&self.dc), plan(&self.ac));
        let mut r = Reader { b: self.b, pos: self.scan, acc: 0, n: 0 };
        let mut w = Writer { out: head, acc: 0, n: 0 };
        for mcu in 0..self.mcus {
            if self.restart > 0 && mcu > 0 && mcu % self.restart == 0 {
                let m = r.marker()?;
                if !(0xD0..=0xD7).contains(&m) {
                    bail!("damaged image data");
                }
                w.marker(m);
            }
            for &(d, a) in &self.blocks {
                let (Some(dc), Some(ac)) = (&self.dc[d], &self.ac[a]) else { bail!("a Huffman table is missing") };
                let mut copy = |r: &mut Reader, t: &Huff, to: &[usize]| -> Result<u8> {
                    let i = r.symbol(t)?;
                    let (code, len) = t.codes[to[i]];
                    w.put(code, u32::from(len));
                    let s = t.symbols[i];
                    let extra = u32::from(s & 15);
                    if extra > 0 {
                        w.put(r.take(extra), extra);
                    }
                    Ok(s)
                };
                copy(&mut r, dc, &dc_to[d])?;
                let mut k = 1;
                while k < 64 {
                    let s = copy(&mut r, ac, &ac_to[a])?;
                    match (s >> 4, s & 15) {
                        (15, 0) => k += 16,
                        (_, 0) => break,
                        (run, _) => k += usize::from(run) + 1,
                    }
                }
            }
        }
        if r.marker()? != 0xD9 {
            bail!("JPEG with more than one scan");
        }
        w.marker(0xD9);
        Ok((w.out, r.pos))
    }
}

fn same_pixels(a: &[u8], b: &[u8]) -> Result<()> {
    if crate::waf::decode(a)? != crate::waf::decode(b)? {
        bail!("the copy isn't the same image");
    }
    Ok(())
}

/// Thumbnails inside metadata are JPEGs too: one that holds the pattern gets
/// other codes, in the same space, so nothing else in the metadata moves.
fn thumbnails(b: &[u8], apps: &[std::ops::Range<usize>]) -> Vec<u8> {
    let mut out = b.to_vec();
    for app in apps {
        if hits(&b[app.clone()]).1 == 0 {
            continue;
        }
        for at in app.clone() {
            let part = &b[at..app.end];
            if !part.starts_with(&[0xFF, 0xD8, 0xFF]) {
                continue;
            }
            let Ok(j) = Jpeg::parse(part) else { continue };
            let best = (0..TRIES)
                .filter_map(|s| j.recode(s).ok())
                .filter(|(new, end)| new.len() <= *end && same_pixels(&part[..*end], new).is_ok())
                .min_by_key(|(new, _)| hits(new));
            if let Some((new, end)) = best.filter(|(new, end)| hits(new) < hits(&part[..*end])) {
                out[at..at + new.len()].copy_from_slice(&new);
                out[at + new.len()..at + end].fill(0);
            }
        }
    }
    out
}

/// The same JPEG without the pattern: every pixel and all the metadata are the
/// same (a thumbnail that holds the pattern is coded another way too). Another
/// `attempt` gives other bytes. Fails when it can't be done without loss.
pub fn clean(b: &[u8], attempt: u64) -> Result<Vec<u8>> {
    let j = Jpeg::parse(b)?;
    // Images appended to the file are found by their offset, which would change.
    if j.apps.iter().any(|a| b[a.clone()].starts_with(b"MPF\0")) {
        bail!("JPEG with more images appended");
    }
    let src = thumbnails(b, &j.apps);
    let j = Jpeg::parse(&src)?;
    let mut best: Option<((usize, usize), Vec<u8>)> = None;
    for s in 0..TRIES {
        let (mut new, end) = j.recode(attempt * TRIES + s)?;
        new.extend_from_slice(&src[end..]);
        let score = hits(&new[j.first_dht..]);
        if best.as_ref().is_none_or(|(b, _)| score < *b) {
            best = Some((score, new));
        }
        if score == (0, 0) {
            break;
        }
    }
    let (score, new) = best.context("no coding tried")?;
    if score.0 > 0 {
        bail!("no coding of this image is free of the pattern");
    }
    same_pixels(b, &new)?;
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpeg_encoder::{ColorType, Encoder, SamplingFactor};

    fn jpeg(w: u16, h: u16, color: ColorType, sampling: SamplingFactor, restart: Option<u16>, app: Option<Vec<u8>>) -> Vec<u8> {
        let n = match color {
            ColorType::Luma => 1,
            _ => 3,
        };
        // Noisy, so all kinds of codes are used.
        let mut x = 7u32;
        let px: Vec<u8> = (0..usize::from(w) * usize::from(h) * n)
            .map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (x >> 16) as u8
            })
            .collect();
        let mut out = Vec::new();
        let mut e = Encoder::new(&mut out, 90);
        e.set_sampling_factor(sampling);
        if let Some(r) = restart {
            e.set_restart_interval(r);
        }
        if let Some(a) = app {
            e.add_app_segment(1, a).unwrap();
        }
        e.encode(&px, w, h, color).unwrap();
        out
    }

    #[test]
    fn finds_the_string_the_firewall_blocks() {
        assert_eq!(hits(b"\x01jo\\;sC\\\xffh"), (1, 1)); // from F5's report
        assert_eq!(hits(b"x| SC query"), (1, 1));
        assert_eq!(hits(b"x;sc\x9d"), (0, 1));
        assert_eq!(hits(b"x;scan a;sc_1 disc \\sc "), (0, 0));
    }

    #[test]
    fn other_bytes_same_pixels() {
        for (color, sampling) in [(ColorType::Rgb, SamplingFactor::F_1_1), (ColorType::Rgb, SamplingFactor::F_2_2), (ColorType::Rgb, SamplingFactor::F_2_1), (ColorType::Luma, SamplingFactor::F_1_1)] {
            for restart in [None, Some(3)] {
                let src = jpeg(203, 117, color, sampling, restart, None);
                let (a, b) = (clean(&src, 0).unwrap(), clean(&src, 1).unwrap());
                assert!(a != src && a != b);
                assert_eq!(hits(&a), (0, 0));
                assert_eq!(crate::waf::decode(&a).unwrap(), crate::waf::decode(&src).unwrap());
            }
        }
    }

    #[test]
    fn a_thumbnail_with_the_string_is_coded_again_in_place() {
        // A thumbnail that holds the pattern: codings of one, until one does.
        let plain = jpeg(150, 100, ColorType::Rgb, SamplingFactor::F_1_1, None, None);
        let j = Jpeg::parse(&plain).unwrap();
        let (thumb, app) = (0..3000)
            .map(|s| j.recode(s).unwrap().0)
            .find(|t| hits(t).1 > 0)
            .map(|t| (t.clone(), [b"Exif\0\0some tags".as_slice(), &t, b"after".as_slice()].concat()))
            .expect("no sample holds the pattern");
        let src = jpeg(64, 64, ColorType::Rgb, SamplingFactor::F_1_1, None, Some(app.clone()));
        let out = clean(&src, 0).unwrap();
        assert_eq!(hits(&out), (0, 0));
        let j = Jpeg::parse(&out).unwrap();
        let new = j.apps.iter().map(|a| &out[a.clone()]).find(|a| a.starts_with(b"Exif")).unwrap();
        assert_eq!(new.len(), app.len());
        assert!(new.starts_with(b"Exif\0\0some tags") && new.ends_with(b"after"));
        assert_eq!(crate::waf::decode(&new[15..]).unwrap(), crate::waf::decode(&thumb).unwrap());
    }

    #[test]
    fn damaged_files_are_refused_not_a_crash() {
        let src = jpeg(64, 64, ColorType::Rgb, SamplingFactor::F_2_2, None, None);
        for n in 0..src.len() {
            assert!(clean(&src[..n], 0).is_err(), "cut at {n}");
        }
    }

    /// ORGANISE_SCRUB_SAMPLES=<folder>: every JPEG in it comes out clean and the same.
    #[test]
    fn real_files() {
        let Some(dir) = std::env::var_os("ORGANISE_SCRUB_SAMPLES") else { return };
        let (mut n, mut before, mut left, mut refused) = (0, 0, 0, Vec::new());
        let mut stack = vec![std::path::PathBuf::from(dir)];
        while let Some(d) = stack.pop() {
            for p in std::fs::read_dir(d).unwrap().flatten().map(|e| e.path()) {
                if p.is_dir() {
                    stack.push(p);
                } else if crate::waf::is_jpeg(&p) && !p.file_name().unwrap().to_string_lossy().starts_with("._") {
                    let b = std::fs::read(&p).unwrap();
                    n += 1;
                    before += usize::from(hits(&b).1 > 0);
                    match clean(&b, 0) {
                        Ok(out) => {
                            assert_eq!(crate::waf::jpeg_head(&out).unwrap().meta.iter().map(Vec::len).collect::<Vec<_>>(), crate::waf::jpeg_head(&b).unwrap().meta.iter().map(Vec::len).collect::<Vec<_>>());
                            left += usize::from(hits(&out).1 > 0);
                        }
                        Err(e) => refused.push(format!("{}: {e:#}", p.display())),
                    }
                }
            }
        }
        println!("{n} JPEGs, {before} held the pattern, {left} still do, refused: {refused:?}");
        assert!(n > 0 && refused.is_empty());
    }
}
