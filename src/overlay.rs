//! Live overlay: laat over het scherm zien welke vakken de AI kan aanklikken.
//! Het venster is doorzichtig, je klikt er dwars doorheen, en het staat niet op screenshots
//! (WDA_EXCLUDEFROMCAPTURE), zodat de AI nooit zijn eigen vakken ziet.

use crate::{detect, vision, win};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{POINT, SIZE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use xcap::image::RgbaImage;

/// Aan/uit (wordt door de instellingen gezet).
pub static ENABLED: AtomicBool = AtomicBool::new(false);
/// Ook tekst (OCR) en iconen tonen.
pub static EXTRA: AtomicBool = AtomicBool::new(true);
/// Aantal vakken in de laatste verversing (voor de UI).
pub static COUNT: AtomicUsize = AtomicUsize::new(0);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn start() {
    std::thread::spawn(|| unsafe { run() });
}

unsafe fn pump() {
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Grove vingerafdruk van een schermbeeld (128x72 helderheidssamples), om te zien of er iets veranderd is.
/// Kleine veranderingen kunnen tussen de samples vallen; daarom ververst de overlay toch elke 3 s.
fn frame_hash(img: &RgbaImage) -> u64 {
    let (w, h) = (img.width().max(1) as usize, img.height().max(1) as usize);
    let raw = img.as_raw();
    let mut hash = 0xcbf29ce484222325u64; // FNV-1a
    for gy in 0..72usize {
        for gx in 0..128usize {
            let x = (gx * w / 128).min(w - 1);
            let y = (gy * h / 72).min(h - 1);
            let i = (y * w + x) * 4;
            let lum = (raw[i] as u64 + raw[i + 1] as u64 + raw[i + 2] as u64) / 3;
            hash ^= lum;
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    hash
}

unsafe fn run() {
    unsafe {
        let class = wide("SpeechControlOverlay");
        let hinst = GetModuleHandleW(std::ptr::null());
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(DefWindowProcW);
        wc.hInstance = hinst;
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc);
        let title = wide("Voice Control overlay");
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }
        // Niet zichtbaar in screenshots (Windows 10 2004+); anders ziet de AI de vakken
        if !(cfg!(test) && std::env::var("SPRAAK_OVERLAY_VISIBLE").is_ok()) {
            SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
        let mut shown = false;
        // Vingerafdruk van het laatste beeld: is het scherm niet veranderd, dan blijven de vakken geldig
        // en slaan we de dure detectie (UIA + OCR + iconen) en het tekenen over.
        let mut last: Option<(u64, (i32, i32), u32, u32, Instant)> = None;
        loop {
            pump();
            if !ENABLED.load(Ordering::Relaxed) {
                if shown {
                    ShowWindow(hwnd, SW_HIDE);
                    shown = false;
                    COUNT.store(0, Ordering::Relaxed);
                }
                last = None;
                std::thread::sleep(Duration::from_millis(150));
                continue;
            }
            let t0 = Instant::now();
            let (cx, cy) = win::cursor_pos();
            let Ok(m) = xcap::Monitor::from_point(cx, cy) else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            let Ok(img) = m.capture_image() else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            let origin = (m.x().unwrap_or(0), m.y().unwrap_or(0));
            let hash = frame_hash(&img);
            let unchanged = last.is_some_and(|(h, o, w, hh, t)| {
                h == hash && o == origin && w == img.width() && hh == img.height() && t.elapsed() < Duration::from_secs(3)
            });
            if !unchanged {
                let els = detect::screen_elements(&img, origin, EXTRA.load(Ordering::Relaxed));
                if !ENABLED.load(Ordering::Relaxed) {
                    continue;
                }
                let mut canvas = RgbaImage::new(img.width(), img.height());
                for (i, e) in els.iter().enumerate() {
                    let r = e.rect;
                    vision::draw_box_ex(&mut canvas, r.0 - origin.0, r.1 - origin.1, r.2, r.3, i + 1, vision::source_color(e.source), 2, 2);
                }
                // 67% doorzichtig (was 0%): het alfakanaal van alles wat getekend is naar 33% (255 -> 84)
                for p in canvas.pixels_mut() {
                    p.0[3] = (p.0[3] as u16 * 33 / 100) as u8;
                }
                COUNT.store(els.len(), Ordering::Relaxed);
                present(hwnd, &canvas, origin);
                last = Some((hash, origin, img.width(), img.height(), Instant::now()));
            }
            if !shown {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                shown = true;
            }
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            // Verversen: minstens elke seconde, maar het systeem niet zwaar belasten
            let wait = Duration::from_millis(1000).max(t0.elapsed() * 2);
            let until = Instant::now() + wait;
            while Instant::now() < until && ENABLED.load(Ordering::Relaxed) {
                pump();
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// Zet het beeld (met doorzichtigheid) in het gelaagde venster op positie `origin`.
unsafe fn present(hwnd: windows_sys::Win32::Foundation::HWND, img: &RgbaImage, origin: (i32, i32)) {
    unsafe {
        let (w, h) = (img.width() as i32, img.height() as i32);
        let screen = GetDC(std::ptr::null_mut());
        let mem = CreateCompatibleDC(screen);
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h; // van boven naar beneden
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(mem, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if bmp.is_null() || bits.is_null() {
            DeleteDC(mem);
            ReleaseDC(std::ptr::null_mut(), screen);
            return;
        }
        // RGBA -> voorvermenigvuldigd BGRA. Eerst alles op nul (snelle memset), dan alleen de
        // pixels die echt getekend zijn: die zijn maar een klein deel van het scherm.
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
        dst.fill(0);
        for (d, s) in dst.chunks_exact_mut(4).zip(img.as_raw().chunks_exact(4)) {
            let a = s[3] as u16;
            if a == 0 {
                continue;
            }
            d[0] = (s[2] as u16 * a / 255) as u8;
            d[1] = (s[1] as u16 * a / 255) as u8;
            d[2] = (s[0] as u16 * a / 255) as u8;
            d[3] = s[3];
        }
        let old = SelectObject(mem, bmp);
        let dst_pt = POINT { x: origin.0, y: origin.1 };
        let size = SIZE { cx: w, cy: h };
        let src_pt = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        UpdateLayeredWindow(hwnd, screen, &dst_pt, &size, mem, &src_pt, 0, &blend, ULW_ALPHA);
        SelectObject(mem, old);
        DeleteObject(bmp);
        DeleteDC(mem);
        ReleaseDC(std::ptr::null_mut(), screen);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cyan_pixels(img: &RgbaImage) -> usize {
        img.pixels().filter(|p| p.0[0] == 0 && p.0[1] == 200 && p.0[2] == 255).count()
    }

    /// Overlay aan: niet op screenshots (tenzij SPRAAK_OVERLAY_VISIBLE), en WindowFromPoint gaat er doorheen.
    /// Klikt en typt niets.
    #[test]
    #[ignore]
    fn overlay_is_invisible_to_capture_and_clicks() {
        win::set_dpi_aware();
        let (cx, cy) = win::cursor_pos();
        let m = xcap::Monitor::from_point(cx, cy).unwrap();
        let before = m.capture_image().unwrap();
        let root_before = win::root_at(cx, cy);
        start();
        ENABLED.store(true, Ordering::SeqCst);
        let t = Instant::now();
        while COUNT.load(Ordering::SeqCst) == 0 && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_millis(1500));
        let after = m.capture_image().unwrap();
        let root_after = win::root_at(cx, cy);
        println!("boxes: {}", COUNT.load(Ordering::SeqCst));
        println!("cyan pixels before {} after {}", cyan_pixels(&before), cyan_pixels(&after));
        println!("root under cursor before {root_before} after {root_after}, own: {}", win::is_own_window(root_after));
        if let Ok(dir) = std::env::var("SPRAAK_TEST_DIR") {
            after.save(format!("{dir}/overlay_capture.png")).unwrap();
        }
        ENABLED.store(false, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(400));
        assert!(!win::is_own_window(root_after), "WindowFromPoint hits the overlay");
    }
}
