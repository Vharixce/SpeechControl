//! Tekst op het scherm lezen met de ingebouwde Windows-OCR (Windows.Media.Ocr, offline).
//! Gebruikt voor tekst die Windows UI Automation niet meldt (plaatjes, canvas, sommige apps).

use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use xcap::image::{RgbaImage, imageops};

/// Een stuk tekst (woorden die bij elkaar horen) met zijn rechthoek (x, y, b, h) in beeldpixels.
#[derive(Clone, Debug)]
pub struct TextBox {
    pub text: String,
    pub rect: (i32, i32, i32, i32),
}

thread_local! {
    static ENGINE: std::cell::RefCell<Option<OcrEngine>> = const { std::cell::RefCell::new(None) };
}

fn engine() -> Result<OcrEngine, String> {
    ENGINE.with(|e| {
        if let Some(x) = e.borrow().as_ref() {
            return Ok(x.clone());
        }
        let x = OcrEngine::TryCreateFromUserProfileLanguages()
            .map_err(|e| format!("Windows OCR not available: {e}"))?;
        *e.borrow_mut() = Some(x.clone());
        Ok(x)
    })
}

/// Lees alle tekst in het beeld. Woorden op één regel worden samengevoegd, behalve bij een grote
/// tussenruimte (dan zijn het vaak losse knoppen of kolommen).
pub fn recognize(img: &RgbaImage) -> Result<Vec<TextBox>, String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let max = OcrEngine::MaxImageDimension().unwrap_or(4096).max(256);
    let small;
    let (img, scale): (&RgbaImage, f32) = if img.width() > max || img.height() > max {
        let s = (img.width().max(img.height()) as f32 / max as f32).max(1.0);
        small = imageops::resize(
            img,
            (img.width() as f32 / s) as u32,
            (img.height() as f32 / s) as u32,
            imageops::FilterType::Triangle,
        );
        (&small, s)
    } else {
        (img, 1.0)
    };
    let (w, h) = (img.width(), img.height());
    // RGBA -> BGRA in één pass rechtstreeks uit het beeld (geen kloon van het hele beeld meer)
    let src = img.as_raw();
    let mut bgra = Vec::with_capacity(src.len());
    for p in src.chunks_exact(4) {
        bgra.push(p[2]);
        bgra.push(p[1]);
        bgra.push(p[0]);
        bgra.push(255);
    }
    let ocr = |e: windows::core::Error| format!("OCR: {e}");
    let writer = DataWriter::new().map_err(ocr)?;
    writer.WriteBytes(&bgra).map_err(ocr)?;
    let buffer = writer.DetachBuffer().map_err(ocr)?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(&buffer, BitmapPixelFormat::Bgra8, w as i32, h as i32).map_err(ocr)?;
    let result = engine()?.RecognizeAsync(&bitmap).map_err(ocr)?.join().map_err(ocr)?;

    let mut out = Vec::new();
    let lines = result.Lines().map_err(ocr)?;
    for li in 0..lines.Size().unwrap_or(0) {
        let Ok(line) = lines.GetAt(li) else { continue };
        let Ok(words) = line.Words() else { continue };
        let mut cur: Option<(String, f32, f32, f32, f32)> = None; // tekst, x0, y0, x1, y1
        let flush = |c: Option<(String, f32, f32, f32, f32)>, out: &mut Vec<TextBox>| {
            if let Some((t, x0, y0, x1, y1)) = c {
                if t.chars().any(|c| c.is_alphanumeric()) {
                    out.push(TextBox {
                        text: t,
                        rect: (
                            (x0 * scale) as i32,
                            (y0 * scale) as i32,
                            ((x1 - x0) * scale).ceil() as i32,
                            ((y1 - y0) * scale).ceil() as i32,
                        ),
                    });
                }
            }
        };
        for wi in 0..words.Size().unwrap_or(0) {
            let Ok(word) = words.GetAt(wi) else { continue };
            let Ok(r) = word.BoundingRect() else { continue };
            let t = word.Text().map(|s| s.to_string()).unwrap_or_default();
            let (x0, y0, x1, y1) = (r.X, r.Y, r.X + r.Width, r.Y + r.Height);
            cur = match cur.take() {
                // Tussenruimte kleiner dan ~1 regelhoogte: zelfde stuk tekst
                Some((ct, cx0, cy0, cx1, cy1)) if x0 - cx1 < (cy1 - cy0).max(y1 - y0) * 1.1 => {
                    Some((format!("{ct} {t}"), cx0, cy0.min(y0), x1.max(cx1), cy1.max(y1)))
                }
                prev => {
                    flush(prev, &mut out);
                    Some((t, x0, y0, x1, y1))
                }
            };
        }
        flush(cur, &mut out);
    }
    Ok(out)
}
