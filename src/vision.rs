//! Zoek een voorbeeldplaatje (bijv. een knop) op het scherm.
//! Methode: genormaliseerde kruiscorrelatie (NCC) op grijswaarden, eerst grof op een
//! verkleinde versie en daarna precies rond de beste kandidaten.

use rayon::prelude::*;
use xcap::image::{RgbaImage, imageops};

pub struct Gray {
    pub w: usize,
    pub h: usize,
    pub px: Vec<f32>,
}

pub struct Hit {
    /// Middelpunt van het gevonden plaatje, in schermcoördinaten.
    pub x: i32,
    pub y: i32,
    pub score: f32,
    /// Screenshot van het scherm waarop gezocht is, met de linkerbovenhoek van dat scherm.
    pub shot: RgbaImage,
    pub origin: (i32, i32),
}

// ------------------------------------------------------------ beeldhulpjes

/// Verklein zodat de breedte maximaal `max_w` is. Geeft (beeld, schaalfactor origineel/klein).
pub fn scaled(img: &RgbaImage, max_w: u32) -> (RgbaImage, f32) {
    if img.width() <= max_w {
        return (img.clone(), 1.0);
    }
    let s = img.width() as f32 / max_w as f32;
    let h = (img.height() as f32 / s).round() as u32;
    (imageops::resize(img, max_w, h.max(1), imageops::FilterType::Triangle), s)
}

pub fn jpeg(img: &RgbaImage, quality: u8) -> Vec<u8> {
    let rgb = xcap::image::DynamicImage::ImageRgba8(img.clone()).to_rgb8();
    let mut out = Vec::new();
    let _ = xcap::image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality).encode_image(&rgb);
    out
}

const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b001, 0b001, 0b001],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];

fn fill(img: &mut RgbaImage, x: i32, y: i32, w: i32, h: i32, c: [u8; 4]) {
    for yy in y.max(0)..(y + h).min(img.height() as i32) {
        for xx in x.max(0)..(x + w).min(img.width() as i32) {
            img.put_pixel(xx as u32, yy as u32, xcap::image::Rgba(c));
        }
    }
}

/// Teken een getal (wit op zwart) met linkerbovenhoek (x, y).
fn draw_number(img: &mut RgbaImage, x: i32, y: i32, n: usize, scale: i32) {
    let digits: Vec<usize> = n.to_string().bytes().map(|b| (b - b'0') as usize).collect();
    let w = digits.len() as i32 * 4 * scale + scale;
    fill(img, x, y, w, 7 * scale, [0, 0, 0, 255]);
    for (i, d) in digits.iter().enumerate() {
        for (row, bits) in DIGITS[*d].iter().enumerate() {
            for col in 0..3 {
                if bits & (0b100 >> col) != 0 {
                    let px = x + scale + i as i32 * 4 * scale + col * scale;
                    let py = y + scale + row as i32 * scale;
                    fill(img, px, py, scale, scale, [255, 255, 255, 255]);
                }
            }
        }
    }
}

/// Rechthoek (x, y, b, h) van cel `n` (1-gebaseerd, rij voor rij) in een beeld van w x h.
pub fn grid_cell(w: u32, h: u32, cols: u32, rows: u32, n: u32) -> Option<(f32, f32, f32, f32)> {
    if n == 0 || n > cols * rows {
        return None;
    }
    let (cw, ch) = (w as f32 / cols as f32, h as f32 / rows as f32);
    let (c, r) = ((n - 1) % cols, (n - 1) / cols);
    Some((c as f32 * cw, r as f32 * ch, cw, ch))
}

/// Leg een genummerd raster over het beeld (voor AI-modellen die slecht coördinaten schatten).
pub fn grid_overlay(img: &RgbaImage, cols: u32, rows: u32) -> RgbaImage {
    let mut out = img.clone();
    let (w, h) = (img.width(), img.height());
    let line = |p: &mut xcap::image::Rgba<u8>| {
        // Half-transparant magenta
        p.0 = [((p.0[0] as u16 + 255) / 2) as u8, (p.0[1] / 2), ((p.0[2] as u16 + 255) / 2) as u8, 255];
    };
    for c in 1..cols {
        let x = (c as f32 * w as f32 / cols as f32) as u32;
        for y in 0..h {
            line(out.get_pixel_mut(x.min(w - 1), y));
        }
    }
    for r in 1..rows {
        let y = (r as f32 * h as f32 / rows as f32) as u32;
        for x in 0..w {
            line(out.get_pixel_mut(x, y.min(h - 1)));
        }
    }
    let scale = if w / cols >= 60 { 2 } else { 1 };
    for n in 1..=cols * rows {
        let (x, y, _, _) = grid_cell(w, h, cols, rows, n).unwrap();
        draw_number(&mut out, x as i32 + 2, y as i32 + 2, n as usize, scale);
    }
    out
}

/// Rechthoek-omtrek met dikte `t` en een nummer (grootte `scale`) linksboven.
pub fn draw_box_ex(img: &mut RgbaImage, x: i32, y: i32, w: i32, h: i32, n: usize, color: [u8; 4], t: i32, scale: i32) {
    fill(img, x, y, w, t, color);
    fill(img, x, y + h - t, w, t, color);
    fill(img, x, y, t, h, color);
    fill(img, x + w - t, y, t, h, color);
    draw_number(img, x, (y - 7 * scale).max(0), n, scale);
}

/// Kleur per soort element: Windows-element, tekst (OCR) of icoon (beeldanalyse).
pub fn source_color(src: crate::uia::Source) -> [u8; 4] {
    match src {
        crate::uia::Source::Windows => [0, 200, 255, 255],
        crate::uia::Source::Text => [255, 210, 0, 255],
        crate::uia::Source::Icon => [255, 0, 255, 255],
    }
}

/// Kandidaat-iconen en -knoppen zonder naam: losse gebiedjes met veel contrast (randen).
/// `min`/`max`: grootte in pixels; `thresh`: hoeveel helderheidsverschil als rand telt.
pub fn find_blobs(img: &RgbaImage, min: i32, max: i32, thresh: f32) -> Vec<(i32, i32, i32, i32)> {
    let (w, h) = (img.width() as usize, img.height() as usize);
    if w < 3 || h < 3 {
        return vec![];
    }
    let g: Vec<f32> = (0..w * h)
        .into_par_iter()
        .map(|i| {
            let p = &img.as_raw()[i * 4..i * 4 + 4];
            0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32
        })
        .collect();
    let mut edge = vec![false; w * h];
    edge.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        if y == 0 || y == h - 1 {
            return;
        }
        for x in 1..w - 1 {
            let i = y * w + x;
            let d = (g[i + 1] - g[i - 1]).abs() + (g[i + w] - g[i - w]).abs();
            row[x] = d > thresh;
        }
    });
    // Verdikken (2 px) zodat de lijntjes van één icoon aan elkaar groeien
    const R: usize = 2;
    let mut tmp = vec![false; w * h];
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let base = y * w;
        for x in 0..w {
            let (a, b) = (x.saturating_sub(R), (x + R).min(w - 1));
            row[x] = edge[base + a..=base + b].iter().any(|&e| e);
        }
    });
    let mut mask = vec![false; w * h];
    mask.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let (a, b) = (y.saturating_sub(R), (y + R).min(h - 1));
        for x in 0..w {
            row[x] = (a..=b).any(|yy| tmp[yy * w + x]);
        }
    });
    // Samenhangende gebieden
    let mut seen = vec![false; w * h];
    let mut out = Vec::new();
    let mut stack = Vec::new();
    for start in 0..w * h {
        if !mask[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        stack.push(start);
        let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
        let mut big = false;
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
            if x1 - x0 > max as usize * 2 || y1 - y0 > max as usize * 2 {
                big = true; // blijf vullen (markeren), maar dit is geen icoon
            }
            let mut push = |j: usize| {
                if mask[j] && !seen[j] {
                    seen[j] = true;
                    stack.push(j);
                }
            };
            if x > 0 { push(i - 1); }
            if x + 1 < w { push(i + 1); }
            if y > 0 { push(i - w); }
            if y + 1 < h { push(i + w); }
        }
        if big {
            continue;
        }
        // Verdikking eraf halen
        let (bx, by) = ((x0 + R).min(x1) as i32, (y0 + R).min(y1) as i32);
        let (bw, bh) = ((x1 as i32 - R as i32) - bx + 1, (y1 as i32 - R as i32) - by + 1);
        if bw < min || bh < min || bw > max || bh > max {
            continue;
        }
        if bw.max(bh) as f32 / bw.min(bh).max(1) as f32 > 4.0 {
            continue;
        }
        out.push((bx, by, bw, bh));
    }
    out
}

/// Rode cirkel met kruisje op (x, y).
pub fn draw_marker(img: &mut RgbaImage, x: i32, y: i32) {
    let red = xcap::image::Rgba([255u8, 30, 30, 255]);
    let (w, h) = (img.width() as i32, img.height() as i32);
    let mut put = |px: i32, py: i32| {
        if px >= 0 && py >= 0 && px < w && py < h {
            img.put_pixel(px as u32, py as u32, red);
        }
    };
    for r in [13.0f32, 14.0, 15.0, 16.0] {
        let steps = (r * 8.0) as i32;
        for i in 0..steps {
            let a = i as f32 / steps as f32 * std::f32::consts::TAU;
            put(x + (a.cos() * r).round() as i32, y + (a.sin() * r).round() as i32);
        }
    }
    for d in -7..=7 {
        for t in -1..=1 {
            put(x + d, y + t);
            put(x + t, y + d);
        }
    }
}

fn rgba_to_gray(w: usize, h: usize, rgba: &[u8]) -> Gray {
    let px = rgba
        .chunks_exact(4)
        .map(|p| 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32)
        .collect();
    Gray { w, h, px }
}

pub fn load_template(path: &str) -> Result<Gray, String> {
    let img = xcap::image::open(path).map_err(|e| format!("Cannot open image ({path}): {e}"))?;
    let rgba = img.to_rgba8();
    Ok(rgba_to_gray(rgba.width() as usize, rgba.height() as usize, rgba.as_raw()))
}

fn downscale(g: &Gray, s: usize) -> Gray {
    if s <= 1 {
        return Gray { w: g.w, h: g.h, px: g.px.clone() };
    }
    let (w, h) = (g.w / s, g.h / s);
    let mut px = vec![0.0f32; w * h];
    px.par_chunks_mut(w.max(1)).enumerate().for_each(|(y, row)| {
        for (x, out) in row.iter_mut().enumerate() {
            let mut sum = 0.0;
            for dy in 0..s {
                let base = (y * s + dy) * g.w + x * s;
                sum += g.px[base..base + s].iter().sum::<f32>();
            }
            *out = sum / (s * s) as f32;
        }
    });
    Gray { w, h, px }
}

struct Tpl {
    w: usize,
    h: usize,
    zm: Vec<f32>, // template minus gemiddelde
    norm: f32,
}

fn prep(t: &Gray) -> Option<Tpl> {
    let n = t.px.len() as f32;
    let mean = t.px.iter().sum::<f32>() / n;
    let zm: Vec<f32> = t.px.iter().map(|v| v - mean).collect();
    let norm = zm.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm < 1e-3 {
        return None;
    }
    Some(Tpl { w: t.w, h: t.h, zm, norm })
}

/// NCC-score op één positie.
fn ncc_at(img: &Gray, t: &Tpl, x: usize, y: usize) -> f32 {
    let n = (t.w * t.h) as f32;
    let (mut sum, mut sq, mut dot) = (0.0f32, 0.0f32, 0.0f32);
    for j in 0..t.h {
        let row = &img.px[(y + j) * img.w + x..][..t.w];
        let trow = &t.zm[j * t.w..][..t.w];
        for i in 0..t.w {
            let v = row[i];
            sum += v;
            sq += v * v;
            dot += v * trow[i];
        }
    }
    let var = sq - sum * sum / n;
    if var <= 1e-3 {
        return 0.0;
    }
    dot / (t.norm * var.sqrt())
}

/// Beste score per rij, voor alle posities.
fn scan(img: &Gray, t: &Tpl) -> Vec<(f32, usize, usize)> {
    if img.w < t.w || img.h < t.h {
        return vec![];
    }
    // Integraalbeelden voor snelle som en kwadratensom per venster
    let iw = img.w + 1;
    let mut s1 = vec![0.0f64; iw * (img.h + 1)];
    let mut s2 = vec![0.0f64; iw * (img.h + 1)];
    for y in 0..img.h {
        let (mut r1, mut r2) = (0.0f64, 0.0f64);
        for x in 0..img.w {
            let v = img.px[y * img.w + x] as f64;
            r1 += v;
            r2 += v * v;
            s1[(y + 1) * iw + x + 1] = s1[y * iw + x + 1] + r1;
            s2[(y + 1) * iw + x + 1] = s2[y * iw + x + 1] + r2;
        }
    }
    let n = (t.w * t.h) as f64;
    (0..=img.h - t.h)
        .into_par_iter()
        .map(|y| {
            let mut best = (-1.0f32, 0usize, y);
            for x in 0..=img.w - t.w {
                let a = |s: &Vec<f64>| s[(y + t.h) * iw + x + t.w] - s[y * iw + x + t.w] - s[(y + t.h) * iw + x] + s[y * iw + x];
                let sum = a(&s1);
                let sq = a(&s2);
                let var = sq - sum * sum / n;
                if var <= 1.0 {
                    continue; // egale vlak, geen informatie
                }
                let mut dot = 0.0f32;
                for j in 0..t.h {
                    let row = &img.px[(y + j) * img.w + x..][..t.w];
                    let trow = &t.zm[j * t.w..][..t.w];
                    dot += row.iter().zip(trow).map(|(a, b)| a * b).sum::<f32>();
                }
                let score = dot / (t.norm * (var as f32).sqrt());
                if score > best.0 {
                    best = (score, x, y);
                }
            }
            best
        })
        .collect()
}

/// Zoek het plaatje in een grijsbeeld. Geeft (x, y, score) van de linkerbovenhoek.
pub fn find_in(img: &Gray, template: &Gray) -> Result<Option<(usize, usize, f32)>, String> {
    let full = prep(template).ok_or("The example image has no contrast (single colour)")?;
    if img.w < template.w || img.h < template.h {
        return Ok(None);
    }
    let s = (template.w.min(template.h) / 8).clamp(1, 8);
    let small_img = downscale(img, s);
    let small_t = downscale(template, s);
    let candidates: Vec<(usize, usize)> = match prep(&small_t) {
        Some(st) if s > 1 => {
            let mut rows = scan(&small_img, &st);
            rows.sort_by(|a, b| b.0.total_cmp(&a.0));
            let mut picked: Vec<(usize, usize)> = Vec::new();
            for (_, x, y) in rows {
                let far = picked.iter().all(|(px, py)| px.abs_diff(x) > st.w / 2 || py.abs_diff(y) > st.h / 2);
                if far {
                    picked.push((x, y));
                }
                if picked.len() >= 6 {
                    break;
                }
            }
            picked.into_iter().map(|(x, y)| (x * s, y * s)).collect()
        }
        _ => {
            // Klein plaatje: direct op volle resolutie zoeken
            let rows = scan(img, &full);
            return Ok(rows.into_iter().max_by(|a, b| a.0.total_cmp(&b.0)).map(|(sc, x, y)| (x, y, sc)));
        }
    };
    // Verfijnen op volle resolutie
    let r = 2 * s;
    let best = candidates
        .par_iter()
        .map(|&(cx, cy)| {
            let mut best = (-1.0f32, 0, 0);
            let (x0, y0) = (cx.saturating_sub(r), cy.saturating_sub(r));
            let x1 = (cx + r).min(img.w - full.w);
            let y1 = (cy + r).min(img.h - full.h);
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let sc = ncc_at(img, &full, x, y);
                    if sc > best.0 {
                        best = (sc, x, y);
                    }
                }
            }
            best
        })
        .max_by(|a, b| a.0.total_cmp(&b.0));
    Ok(best.map(|(sc, x, y)| (x, y, sc)))
}

/// Maak screenshots van alle schermen en zoek het plaatje. Geeft de beste plek terug
/// (ook als die onder de drempel zit – vergelijk zelf `score` met je drempel).
pub fn find_on_screen(template: &Gray) -> Result<Option<Hit>, String> {
    let monitors = xcap::Monitor::all().map_err(|e| format!("Screenshot failed: {e}"))?;
    let mut best: Option<Hit> = None;
    for m in monitors {
        let shot = m.capture_image().map_err(|e| format!("Screenshot failed: {e}"))?;
        let (mx, my) = (m.x().unwrap_or(0), m.y().unwrap_or(0));
        let img = rgba_to_gray(shot.width() as usize, shot.height() as usize, shot.as_raw());
        if let Some((x, y, score)) = find_in(&img, template)? {
            if best.as_ref().is_none_or(|b| score > b.score) {
                best = Some(Hit {
                    x: mx + x as i32 + template.w as i32 / 2,
                    y: my + y as i32 + template.h as i32 / 2,
                    score,
                    shot,
                    origin: (mx, my),
                });
            }
        }
    }
    Ok(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_pattern() {
        // Ruisachtig beeld met een uniek patroon erin
        let (w, h) = (400, 300);
        // Blokken van 6x6 pixels met willekeurige grijswaarden (lijkt op een UI)
        let mut blocks = vec![0.0f32; (w / 6 + 1) * (h / 6 + 1)];
        let mut seed = 12345u32;
        for p in blocks.iter_mut() {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            *p = ((seed >> 16) % 256) as f32;
        }
        let px: Vec<f32> = (0..w * h).map(|i| blocks[(i / w / 6) * (w / 6 + 1) + (i % w) / 6]).collect();
        let img = Gray { w, h, px };
        let (tx, ty, tw, th) = (233, 151, 48, 24);
        let mut tpx = Vec::new();
        for y in 0..th {
            for x in 0..tw {
                tpx.push(img.px[(ty + y) * w + tx + x]);
            }
        }
        let t = Gray { w: tw, h: th, px: tpx };
        let (x, y, s) = find_in(&img, &t).unwrap().unwrap();
        assert_eq!((x, y), (tx, ty));
        assert!(s > 0.99);
    }
}

#[cfg(test)]
mod real_tests {
    use super::*;

    /// cargo test --release -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_screen_search() {
        let m = &xcap::Monitor::all().unwrap()[0];
        let shot = m.capture_image().unwrap();
        let img = rgba_to_gray(shot.width() as usize, shot.height() as usize, shot.as_raw());
        // Zoek een stuk met veel contrast als "knop"
        let (tw, th) = (90usize, 32usize);
        let mut best = (0.0f32, 0usize, 0usize);
        for y in (0..img.h - th).step_by(37) {
            for x in (0..img.w - tw).step_by(53) {
                let mut v = Vec::new();
                for j in 0..th {
                    v.extend_from_slice(&img.px[(y + j) * img.w + x..][..tw]);
                }
                let mean = v.iter().sum::<f32>() / v.len() as f32;
                let var = v.iter().map(|p| (p - mean).powi(2)).sum::<f32>();
                if var > best.0 {
                    best = (var, x, y);
                }
            }
        }
        let (_, tx, ty) = best;
        let mut tpx = Vec::new();
        for j in 0..th {
            tpx.extend_from_slice(&img.px[(ty + j) * img.w + tx..][..tw]);
        }
        let t = Gray { w: tw, h: th, px: tpx };
        let start = std::time::Instant::now();
        let r = find_in(&img, &t).unwrap().unwrap();
        println!("screen {}x{}, searched ({tx},{ty}), found {:?} in {:?}", img.w, img.h, r, start.elapsed());
        assert!(r.2 > 0.99, "identical region must be found");
    }

    #[test]
    #[ignore]
    fn real_microphone() {
        let mut rec = crate::audio::Recorder::start("").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1000));
        let s = rec.drain();
        println!("1 s opname: {} samples (verwacht ~16000), rms {:.4}", s.len(), crate::audio::rms(&s));
        assert!(s.len() > 12000 && s.len() < 20000);
        let wav = crate::audio::to_wav(&s);
        assert_eq!(&wav[0..4], b"RIFF");
    }
}
