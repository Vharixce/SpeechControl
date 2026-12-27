//! Statusvenster: klein balkje onderin het scherm waar de muis is, dat laat zien of de AI bezig is, op jouw antwoord
//! wacht of klaar is voor de volgende taak. Je klikt er doorheen (behalve bij een vraag, dan staan er
//! knoppen in), het pakt nooit de focus en het staat niet op screenshots, dus de AI ziet het niet.

use crate::engine::{Cmd, Shared, State, Status};
use crate::win;
use crossbeam_channel::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Zo lang blijft "klaar" groot staan nadat een taak af is; daarna alleen nog een klein balkje.
const READY_SHOWN: Duration = Duration::from_secs(6);
const WIDTH: i32 = 460;
const WIDTH_SMALL: i32 = 210;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Btn {
    Yes,
    No,
    Skip,
    Stop,
}

struct Look {
    status: Status,
    /// Klein balkje (niets bezig).
    small: bool,
    /// DPI-schaal × 100.
    scale: i32,
    buttons: Vec<(RECT, Btn)>,
}

static LOOK: Mutex<Option<Look>> = Mutex::new(None);
static CLICKED: Mutex<Option<(Btn, u64)>> = Mutex::new(None);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

fn accent(s: State) -> COLORREF {
    match s {
        State::Ready => rgb(70, 200, 120),
        State::Listening => rgb(235, 80, 80),
        State::Thinking => rgb(170, 140, 255),
        State::Busy => rgb(70, 160, 255),
        State::Asking => rgb(255, 180, 50),
    }
}

pub fn start(shared: Arc<Shared>, tx: Sender<Cmd>) {
    std::thread::spawn(move || unsafe { run(shared, tx) });
}

#[derive(Clone, Copy, PartialEq)]
enum Size {
    Hidden,
    Small,
    Full,
}

/// Hoe moet het balkje er nu uitzien?
fn wanted(shared: &Shared, s: &Status) -> Size {
    let (on, always) = {
        let c = shared.cfg.read().unwrap();
        (c.status_panel, c.status_always)
    };
    match s.state {
        // Een vraag altijd tonen: anders weet je niet waarop hij wacht
        State::Asking => Size::Full,
        _ if !on => Size::Hidden,
        State::Ready if shared.finished.lock().unwrap().as_ref().is_some_and(|(t, _)| t.elapsed() < READY_SHOWN) => Size::Full,
        State::Ready if always => Size::Small,
        State::Ready => Size::Hidden,
        _ => Size::Full,
    }
}

unsafe fn run(shared: Arc<Shared>, tx: Sender<Cmd>) {
    unsafe {
        let class = wide("SpeechControlPanel");
        let hinst = GetModuleHandleW(std::ptr::null());
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(proc);
        wc.hInstance = hinst;
        wc.lpszClassName = class.as_ptr();
        wc.hCursor = LoadCursorW(std::ptr::null_mut(), IDC_ARROW);
        RegisterClassW(&wc);
        let title = wide("SpeechControl status");
        let through = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let hwnd = CreateWindowExW(
            through,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            10,
            10,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            shared.log("The status panel could not be created".into());
            return;
        }
        SetLayeredWindowAttributes(hwnd, 0, 245, LWA_ALPHA);
        if !(cfg!(test) && std::env::var("SPRAAK_OVERLAY_VISIBLE").is_ok()) {
            SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
        let mut shown = false;
        let mut last: Option<(Status, Size)> = None;
        let mut on: HMONITOR = std::ptr::null_mut();
        let mut raised = Instant::now();
        loop {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if let Some((b, id)) = CLICKED.lock().unwrap().take() {
                let answer = |a: &str| {
                    shared.answer_question_id(id, a.into());
                };
                match b {
                    Btn::Yes => answer("yes"),
                    Btn::No => answer("no"),
                    Btn::Skip => answer(""),
                    Btn::Stop => {
                        let _ = tx.send(Cmd::StopAgent);
                    }
                }
            }
            let mut status = shared.status();
            let size = wanted(&shared, &status);
            if size == Size::Small {
                status.body.clear();
            }
            if size == Size::Hidden {
                if shown {
                    ShowWindow(hwnd, SW_HIDE);
                    shown = false;
                    last = None;
                }
                std::thread::sleep(Duration::from_millis(80));
                continue;
            }
            let look = (status, size);
            // Altijd op het scherm waar de muis nu is, ook als er verder niets verandert
            let here = mouse_monitor();
            if last.as_ref() != Some(&look) || here != on {
                on = here;
                let status = &look.0;
                let ex = if status.yes_no.is_some() { through & !WS_EX_TRANSPARENT } else { through };
                SetWindowLongW(hwnd, GWL_EXSTYLE, ex as i32);
                place(hwnd, status, size == Size::Small, here);
                if !shown {
                    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    shown = true;
                }
                InvalidateRect(hwnd, std::ptr::null(), 0);
                last = Some(look);
            } else if matches!(look.0.state, State::Busy | State::Thinking) {
                // Alleen de bewegende balk onderin
                let mut r: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut r);
                r.top = r.bottom - 12;
                InvalidateRect(hwnd, &r, 0);
            }
            if raised.elapsed() > Duration::from_secs(1) {
                SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                raised = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }
}

fn px(v: i32, scale: i32) -> i32 {
    v * scale / 100
}

unsafe fn font(size: i32, weight: i32, scale: i32) -> HFONT {
    unsafe {
        let mut lf: LOGFONTW = std::mem::zeroed();
        lf.lfHeight = -px(size, scale);
        lf.lfWeight = weight;
        lf.lfQuality = CLEARTYPE_QUALITY;
        for (d, s) in lf.lfFaceName.iter_mut().zip(wide("Segoe UI")) {
            *d = s;
        }
        CreateFontIndirectW(&lf)
    }
}

/// Het scherm waar de muis nu op staat.
fn mouse_monitor() -> HMONITOR {
    let (x, y) = win::cursor_pos();
    unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) }
}

/// Bepaal grootte en plek (midden onderin, boven de taakbalk) en bewaar wat er getekend moet worden.
unsafe fn place(hwnd: HWND, status: &Status, small: bool, monitor: HMONITOR) {
    unsafe {
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(monitor, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let scale = (dx as i32 * 100 / 96).max(100);
        let w = px(if small { WIDTH_SMALL } else { WIDTH }, scale);

        // Hoogte van de tekst meten
        let mut body_h = 0;
        if !status.body.is_empty() {
            let dc = GetDC(hwnd);
            let f = font(15, 400, scale);
            let old = SelectObject(dc, f);
            let mut r = RECT { left: 0, top: 0, right: w - px(32, scale), bottom: 0 };
            let t = wide(&status.body);
            DrawTextW(dc, t.as_ptr(), -1, &mut r, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
            SelectObject(dc, old);
            DeleteObject(f);
            ReleaseDC(hwnd, dc);
            body_h = r.bottom.min(px(110, scale)) + px(6, scale);
        }
        let mut h = px(if small { 30 } else { 42 }, scale) + body_h + if body_h > 0 { px(8, scale) } else { 0 };
        let mut buttons = Vec::new();
        if let Some(yes_no) = status.yes_no {
            let list: &[Btn] = if yes_no { &[Btn::Yes, Btn::No, Btn::Stop] } else { &[Btn::Skip, Btn::Stop] };
            let mut x = px(16, scale);
            for b in list {
                let bw = px(if *b == Btn::Stop { 100 } else { 84 }, scale);
                buttons.push((RECT { left: x, top: h, right: x + bw, bottom: h + px(30, scale) }, *b));
                x += bw + px(8, scale);
            }
            h += px(42, scale);
        }
        *LOOK.lock().unwrap() = Some(Look { status: status.clone(), small, scale, buttons });
        let area = mi.rcWork;
        let x = area.left + (area.right - area.left - w) / 2;
        let y = area.bottom - h - px(14, scale);
        SetWindowRgn(hwnd, CreateRoundRectRgn(0, 0, w + 1, h + 1, px(18, scale), px(18, scale)), 1);
        SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
    }
}

unsafe fn fill(dc: HDC, r: &RECT, c: COLORREF) {
    unsafe {
        let b = CreateSolidBrush(c);
        FillRect(dc, r, b);
        DeleteObject(b);
    }
}

unsafe fn paint(dc: HDC, w: i32, h: i32) {
    unsafe {
        let guard = LOOK.lock().unwrap();
        let Some(look) = guard.as_ref() else { return };
        let (s, scale) = (&look.status, look.scale);
        fill(dc, &RECT { left: 0, top: 0, right: w, bottom: h }, rgb(30, 31, 36));
        fill(dc, &RECT { left: 0, top: 0, right: px(5, scale), bottom: h }, accent(s.state));
        SetBkMode(dc, TRANSPARENT as i32);
        let text = |t: &str, r: RECT, size: i32, weight: i32, color: COLORREF, flags: DRAW_TEXT_FORMAT| {
            let f = font(size, weight, scale);
            let old = SelectObject(dc, f);
            SetTextColor(dc, color);
            let mut r = r;
            let t = wide(t);
            DrawTextW(dc, t.as_ptr(), -1, &mut r, flags | DT_NOPREFIX);
            SelectObject(dc, old);
            DeleteObject(f);
        };
        let left = px(16, scale);
        if look.small {
            text(&s.head, RECT { left, top: 0, right: w - px(8, scale), bottom: h }, 13, 600, accent(s.state), DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
            return;
        }
        // Meet de detailtekst zodat de kop niet onder de (rechts uitgelijnde) detailtekst loopt
        let measure = |t: &str, size: i32, weight: i32| -> i32 {
            let f = font(size, weight, scale);
            let old = SelectObject(dc, f);
            let mut sz: SIZE = std::mem::zeroed();
            let wt = wide(t);
            GetTextExtentPoint32W(dc, wt.as_ptr(), (wt.len() - 1) as i32, &mut sz);
            SelectObject(dc, old);
            DeleteObject(f);
            sz.cx
        };
        let head = RECT { left, top: 0, right: w - left, bottom: px(40, scale) };
        let detail_w = if s.detail.is_empty() { 0 } else { measure(&s.detail, 13, 400) + px(12, scale) };
        text(&s.head, RECT { right: (head.right - detail_w).max(left + px(40, scale)), ..head }, 17, 700, accent(s.state), DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        text(&s.detail, head, 13, 400, rgb(160, 163, 175), DT_SINGLELINE | DT_VCENTER | DT_RIGHT);
        if matches!(s.state, State::Busy | State::Thinking) {
            // Heen en weer lopend balkje: hij is echt nog bezig
            let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() % 2400).unwrap_or(0) as i32;
            let t = if ms < 1200 { ms } else { 2400 - ms };
            let bar = w / 4;
            let x = (w - bar) * t / 1200;
            fill(dc, &RECT { left: x, top: h - px(4, scale), right: x + bar, bottom: h }, accent(s.state));
        }
        if !s.body.is_empty() {
            let bottom = look.buttons.first().map(|b| b.0.top - px(4, scale)).unwrap_or(h);
            let body = RECT { left, top: px(38, scale), right: w - left, bottom };
            text(&s.body, body, 15, 400, rgb(235, 235, 240), DT_WORDBREAK | DT_END_ELLIPSIS);
        }
        for (r, b) in &look.buttons {
            let (label, color) = match b {
                Btn::Yes => ("Yes", rgb(35, 130, 75)),
                Btn::No => ("No", rgb(150, 50, 50)),
                Btn::Skip => ("Skip", rgb(70, 72, 82)),
                Btn::Stop => ("Stop task", rgb(70, 72, 82)),
            };
            fill(dc, r, color);
            text(label, *r, 14, 600, rgb(255, 255, 255), DT_SINGLELINE | DT_VCENTER | DT_CENTER);
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
            WM_ERASEBKGND => 1,
            WM_LBUTTONUP => {
                let (x, y) = ((lp & 0xffff) as i16 as i32, ((lp >> 16) & 0xffff) as i16 as i32);
                let hit = LOOK.lock().unwrap().as_ref().and_then(|l| {
                    let id = l.status.question_id?;
                    l.buttons
                        .iter()
                        .find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
                        .map(|b| (b.1, id))
                });
                if hit.is_some() {
                    *CLICKED.lock().unwrap() = hit;
                }
                0
            }
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let dc = BeginPaint(hwnd, &mut ps);
                let mut r: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut r);
                // Eerst in het geheugen tekenen, dan flikkert het niet
                let mem = CreateCompatibleDC(dc);
                let bmp = CreateCompatibleBitmap(dc, r.right, r.bottom);
                let old = SelectObject(mem, bmp);
                paint(mem, r.right, r.bottom);
                BitBlt(dc, 0, 0, r.right, r.bottom, mem, 0, 0, SRCCOPY);
                SelectObject(mem, old);
                DeleteObject(bmp);
                DeleteDC(mem);
                EndPaint(hwnd, &ps);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Question, QuestionOwner};

    /// Zet de muis (zonder te klikken) op elk scherm en kijkt of het statusvenster meekomt, in elke stand.
    #[test]
    #[ignore]
    fn follows_the_mouse() {
        win::set_dpi_aware();
        let sh = Arc::new(Shared::default());
        let (tx, _rx) = crossbeam_channel::unbounded();
        start(sh.clone(), tx);
        let title = wide("SpeechControl status");
        let class = wide("SpeechControlPanel");
        let find = || unsafe { FindWindowW(class.as_ptr(), title.as_ptr()) };
        let t = Instant::now();
        while find().is_null() && t.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let hwnd = find();
        let screens: Vec<_> = xcap::Monitor::all().unwrap().iter().map(|m| {
            (m.x().unwrap(), m.y().unwrap(), m.width().unwrap() as i32, m.height().unwrap() as i32)
        }).collect();
        let back = win::cursor_pos();
        let mut wrong = Vec::new();
        for name in ["ready", "busy", "question"] {
            match name {
                "busy" => sh.set_job(Some("Open Discord")),
                "question" => {
                    sh.set_question(Question { id: 0, text: "Do you mean Play?".into(), yes_no: true, owner: QuestionOwner::Agent, asked_at: Instant::now() });
                }
                _ => {}
            }
            std::thread::sleep(Duration::from_millis(150));
            for &(x, y, w, h) in screens.iter().chain(screens.first()) {
                win::set_cursor_pos(x + w / 2, y + h / 2);
                std::thread::sleep(Duration::from_millis(200));
                let mut r: RECT = unsafe { std::mem::zeroed() };
                unsafe { GetWindowRect(hwnd, &mut r) };
                let inside = r.left >= x && r.right <= x + w && r.top >= y && r.bottom <= y + h;
                let ok = inside && unsafe { IsWindowVisible(hwnd) } != 0;
                println!("  {name}: screen ({x}, {y}) {w}x{h} -> panel ({}, {})-({}, {}) {}", r.left, r.top, r.right, r.bottom, if ok { "ok" } else { "WRONG" });
                if !ok {
                    wrong.push((name, x, y));
                }
            }
        }
        win::set_cursor_pos(back.0, back.1);
        assert!(wrong.is_empty(), "{wrong:?}");
    }
}
