//! AI-klik en agent (zoals OpenAI Skydive): screenshot -> vision-model -> actie -> controleren.

use crate::config::{Config, InsertTarget, MouseButton};
use crate::uia::{Source, UiElement};
use crate::{api, detect, history, input, vision, win};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use xcap::image::{RgbaImage, imageops};

/// Breedte waarop screenshots naar het model gaan.
const SEND_W: u32 = 1280;

pub static RUNNING: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);

pub fn request_stop() {
    STOP.store(true, Ordering::SeqCst);
}

pub fn is_running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

struct Shot {
    img: RgbaImage,
    /// Linkerbovenhoek van het scherm in schermcoördinaten.
    origin: (i32, i32),
}

/// Screenshot van het scherm waar het punt (x, y) op ligt.
fn capture_at(x: i32, y: i32) -> Result<Shot, String> {
    let m = match xcap::Monitor::from_point(x, y) {
        Ok(m) => m,
        Err(_) => xcap::Monitor::all()
            .map_err(|e| format!("Screenshot failed: {e}"))?
            .into_iter()
            .next()
            .ok_or("No screen found")?,
    };
    let img = m.capture_image().map_err(|e| format!("Screenshot failed: {e}"))?;
    Ok(Shot { img, origin: (m.x().unwrap_or(0), m.y().unwrap_or(0)) })
}

fn parse_json(s: &str) -> Option<Value> {
    let a = s.find('{')?;
    let b = s.rfind('}')?;
    serde_json::from_str(&s[a..=b]).ok()
}

fn num(v: &Value, k: &str) -> Option<f64> {
    match v.get(k)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

/// Tekst voor een "type"-actie; modellen gebruiken soms een andere sleutelnaam.
fn type_text(v: &Value) -> String {
    for k in ["text_to_type", "text", "value", "content", "input", "string"] {
        let t = text(v, k);
        if !t.is_empty() {
            return t;
        }
    }
    let t = text(v, "type");
    if t != "type" { t } else { String::new() }
}

fn truthy(v: &Value, k: &str) -> bool {
    match v.get(k) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

const ASSISTANT_NOTE: &str = "A small window titled \"SpeechControl\" is the voice assistant itself: never interact with it.";

/// Coördinaten van het model (in het verkleinde beeld) naar lokale schermpixels.
fn to_local(v: &Value, scale: f32, shot: &Shot) -> Option<(i32, i32)> {
    let x = (num(v, "x")? as f32 * scale).round() as i32;
    let y = (num(v, "y")? as f32 * scale).round() as i32;
    Some((x.clamp(0, shot.img.width() as i32 - 1), y.clamp(0, shot.img.height() as i32 - 1)))
}

fn verify(cfg: &Config, before_marked: &RgbaImage, after: &RgbaImage, goal: &str) -> Result<(bool, String), String> {
    let prompt = format!(
        "Image 1 shows a computer screen BEFORE a mouse click; the red circle marks exactly where the click happened. \
         Image 2 shows the screen about one second AFTER the click. The goal was: \"{goal}\" (may be Dutch or English). \
         Judge whether the red circle is on the intended element and/or image 2 shows the expected result. \
         Answer with ONLY a JSON object: {{\"success\": true, \"reason\": \"short explanation\"}}."
    );
    let (b, _) = vision::scaled(before_marked, SEND_W);
    let (a, _) = vision::scaled(after, SEND_W);
    let ans = api::vision(cfg, &prompt, &[vision::jpeg(&b, 80), vision::jpeg(&a, 80)])?;
    let v = parse_json(&ans).ok_or_else(|| format!("Unclear verification answer: {ans}"))?;
    Ok((truthy(&v, "success"), text(&v, "reason")))
}

/// "click on ...": zoek het element, klik, en controleer met een tweede screenshot.
pub fn ai_click(cfg: &Config, instruction: &str, button: MouseButton, double: bool, log: &mut dyn FnMut(String)) -> Result<(), String> {
    let hid = history::start("AI click", instruction, cfg.save_screenshots);
    let r = ai_click_inner(cfg, instruction, button, double, log, hid);
    match &r {
        Ok(msg) => history::finish(hid, msg),
        Err(e) => history::finish(hid, &format!("✗ {e}")),
    }
    r.map(|m| log(m))
}

fn ai_click_inner(
    cfg: &Config,
    instruction: &str,
    button: MouseButton,
    double: bool,
    log: &mut dyn FnMut(String),
    hid: u64,
) -> Result<String, String> {
    win::wait_modifiers_released();
    let (cx, cy) = win::cursor_pos();
    let attempts = if cfg.ai_retry && cfg.ai_verify { 2 } else { 1 };
    let mut feedback = String::new();
    for attempt in 1..=attempts {
        log(format!("AI click: looking for \"{instruction}\"…"));
        let shot = capture_at(cx, cy)?;
        let (local, element) = match locate(cfg, &shot, instruction, &feedback, hid, attempt)? {
            Some(x) => x,
            None => {
                history::add_image(hid, &format!("Attempt {attempt}: screen (not found)"), &shot.img);
                return Err(format!("Not found on screen: \"{instruction}\""));
            }
        };
        let mut before = shot.img.clone();
        vision::draw_marker(&mut before, local.0, local.1);
        history::add_image(hid, &format!("Attempt {attempt}: before (red = click)"), &before);
        let (ax, ay) = (shot.origin.0 + local.0, shot.origin.1 + local.1);
        log(format!("Clicking \"{element}\" at ({ax}, {ay})"));
        input::click_at(ax, ay, button, double)?;
        if !cfg.ai_verify {
            return Ok(format!("✓ Clicked \"{element}\" (not verified)"));
        }
        std::thread::sleep(Duration::from_millis(1000));
        let after = capture_at(ax, ay)?;
        history::add_image(hid, &format!("Attempt {attempt}: after"), &after.img);
        let (ok, reason) = verify(cfg, &before, &after.img, &format!("click on {instruction}"))?;
        if ok {
            return Ok(format!("✓ Verified: {reason}"));
        }
        log(format!("✗ Verification failed: {reason}"));
        feedback = format!(
            "NOTE: a previous attempt clicked on \"{element}\", but that was wrong: {reason}. Choose a different, better matching element."
        );
    }
    Err("The click could not be verified".into())
}

/// Alleen in tests: weiger acties buiten het testvenster "TargetTest".
#[cfg(test)]
fn test_guard(h: isize) -> Result<(), String> {
    let mut buf = [0u16; 64];
    let n = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW(h as _, buf.as_mut_ptr(), 64) };
    let title = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
    if title == "TargetTest" { Ok(()) } else { Err(format!("TEST GUARD: refusing to act on window '{title}'")) }
}
#[cfg(not(test))]
fn test_guard(_h: isize) -> Result<(), String> {
    Ok(())
}

/// Vraag toestemming met een Windows-venster (Ja/Nee).
fn confirm(question: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_ICONQUESTION, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MessageBoxW,
    };
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (q, t) = (wide(question), wide("SpeechControl agent – confirm"));
    let r = unsafe {
        MessageBoxW(std::ptr::null_mut(), q.as_ptr(), t.as_ptr(), MB_YESNO | MB_ICONQUESTION | MB_TOPMOST | MB_SETFOREGROUND)
    };
    r == IDYES
}

/// Agent: voer een taak in meerdere stappen uit. Geeft een samenvatting terug.
pub fn run_agent(cfg: &Config, task: &str, log: &mut dyn FnMut(String)) -> Result<String, String> {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return Err("The agent is already running".into());
    }
    STOP.store(false, Ordering::SeqCst);
    let hid = history::start("Agent", task, cfg.save_screenshots);
    let r = agent_loop(cfg, task, log, hid);
    match &r {
        Ok(s) => history::finish(hid, &format!("✓ {s}")),
        Err(e) => history::finish(hid, &format!("✗ {e}")),
    }
    RUNNING.store(false, Ordering::SeqCst);
    r
}

fn agent_loop(cfg: &Config, task: &str, log: &mut dyn FnMut(String), hid: u64) -> Result<String, String> {
    win::wait_modifiers_released();
    let (cx, cy) = win::cursor_pos();
    let mut past: Vec<String> = Vec::new();
    log(format!("Agent started: \"{task}\""));
    for step in 1..=cfg.agent_max_steps.max(1) {
        if STOP.load(Ordering::SeqCst) {
            return Err("Stopped by you".into());
        }
        let shot = capture_at(cx, cy)?;
        let (small, scale) = vision::scaled(&shot.img, SEND_W);
        let previous = if past.is_empty() { "none".to_string() } else { past.join("\n") };
        let prompt = format!(
            "You are a computer-use agent that controls a Windows PC with mouse and keyboard for the user.\n\
             The user's task (may be Dutch or English): \"{task}\"\n\
             You see a screenshot of the current screen, exactly {w}x{h} pixels; coordinates are pixels in THIS image, origin top-left. {ASSISTANT_NOTE}\n\
             Previous actions (step {step} of max {max}):\n{previous}\n\n\
             First check on the screenshot whether the previous action worked. Then decide the single next action.\n\
             Answer with ONLY one JSON object, exactly in one of these forms:\n\
             {{\"thought\": \"...\", \"action\": \"click\", \"target\": \"precise visual description of the element, e.g. the blue Send arrow button at the bottom right of the chat panel\", \"sensitive\": false}}\n\
             (\"action\" may also be \"double_click\" or \"right_click\")\n\
             {{\"thought\": \"...\", \"action\": \"type\", \"text_to_type\": \"the exact text to type\", \"sensitive\": false}}\n\
             {{\"thought\": \"...\", \"action\": \"key\", \"keys\": \"ctrl+a\", \"sensitive\": false}}   (e.g. enter, tab, ctrl+s, alt+tab, win, backspace)\n\
             {{\"thought\": \"...\", \"action\": \"scroll\", \"x\": 640, \"y\": 400, \"amount\": 5, \"sensitive\": false}}   (amount in wheel notches, positive = down)\n\
             {{\"thought\": \"...\", \"action\": \"wait\", \"ms\": 1000}}\n\
             {{\"thought\": \"...\", \"action\": \"done\", \"summary\": \"what was achieved\"}}\n\
             {{\"thought\": \"...\", \"action\": \"fail\", \"reason\": \"why it cannot be done\"}}\n\
             \"thought\" is one short sentence in the user's language. \"sensitive\" is true if the action sends a message or email, \
             posts, buys, pays, deletes, or cannot be undone.\n\
             Tips: typing goes into the focused field, so click the field first. To replace existing text: click the field, \
             press ctrl+a, then type. If an action did not work, try a different approach instead of repeating it.\n\
             Do exactly one action per answer. When the task is complete, answer done.",
            w = small.width(),
            h = small.height(),
            max = cfg.agent_max_steps
        );
        let ans = api::vision(cfg, &prompt, &[vision::jpeg(&small, 85)])?;
        let v = parse_json(&ans).ok_or_else(|| format!("The AI gave no usable answer: {ans}"))?;
        let action = text(&v, "action").to_lowercase();
        let thought = text(&v, "thought");
        if STOP.load(Ordering::SeqCst) {
            return Err("Stopped by you".into());
        }

        let sensitive = truthy(&v, "sensitive");
        let describe = match action.as_str() {
            "click" | "double_click" | "right_click" => format!("{action} on \"{}\"", text(&v, "target")),
            "type" => format!("type \"{}\"", type_text(&v)),
            "key" => format!("press {}", text(&v, "keys")),
            other => other.to_string(),
        };
        log(format!("Step {step}: {thought} → {describe}"));
        if sensitive && cfg.agent_confirm && !confirm(&format!("The agent wants to:\n\n{describe}\n\nTask: {task}\n\nAllow this?")) {
            history::add_image(hid, &format!("Step {step}: refused – {describe}"), &shot.img);
            return Err(format!("You refused: {describe}"));
        }

        match action.as_str() {
            "click" | "double_click" | "right_click" => {
                let target = text(&v, "target");
                let local = match locate(cfg, &shot, &target, "", hid, step)? {
                    Some((p, _)) => p,
                    None => {
                        past.push(format!("{step}. tried to {describe} but could not find it on screen"));
                        continue;
                    }
                };
                let mut marked = shot.img.clone();
                vision::draw_marker(&mut marked, local.0, local.1);
                history::add_image(hid, &format!("Step {step}: {describe}"), &marked);
                let (ax, ay) = (shot.origin.0 + local.0, shot.origin.1 + local.1);
                let button = if action == "right_click" { MouseButton::Right } else { MouseButton::Left };
                test_guard(win::root_at(ax, ay))?;
                input::click_at(ax, ay, button, action == "double_click")?;
                past.push(format!("{step}. {describe}"));
            }
            "type" => {
                history::add_image(hid, &format!("Step {step}: {describe}"), &shot.img);
                test_guard(win::foreground_window())?;
                let t = type_text(&v);
                if t.is_empty() {
                    past.push(format!("{step}. type action WITHOUT text (nothing typed) – put the text in \"text_to_type\""));
                    continue;
                }
                input::insert_text(&t, cfg.insert_method, InsertTarget::LastWindow)?;
                past.push(format!("{step}. {describe}"));
            }
            "key" => {
                history::add_image(hid, &format!("Step {step}: {describe}"), &shot.img);
                win::ensure_target_focus();
                test_guard(win::foreground_window())?;
                input::press_combo(&text(&v, "keys"))?;
                past.push(format!("{step}. {describe}"));
            }
            "scroll" => {
                history::add_image(hid, &format!("Step {step}: scroll"), &shot.img);
                let local = to_local(&v, scale, &shot).unwrap_or((shot.img.width() as i32 / 2, shot.img.height() as i32 / 2));
                let amount = num(&v, "amount").unwrap_or(3.0) as i32;
                input::scroll_at(shot.origin.0 + local.0, shot.origin.1 + local.1, amount)?;
                past.push(format!("{step}. scroll {amount}"));
            }
            "wait" => {
                let ms = num(&v, "ms").unwrap_or(1000.0).clamp(100.0, 10000.0) as u64;
                std::thread::sleep(Duration::from_millis(ms));
                past.push(format!("{step}. wait {ms} ms"));
            }
            "done" => {
                history::add_image(hid, &format!("Step {step}: done"), &shot.img);
                let s = text(&v, "summary");
                return Ok(if s.is_empty() { "Done".into() } else { s });
            }
            "fail" => {
                history::add_image(hid, &format!("Step {step}: failed"), &shot.img);
                return Err(text(&v, "reason"));
            }
            other => return Err(format!("Unknown action from the AI: {other}")),
        }
        // Even wachten tot het scherm bijgewerkt is
        std::thread::sleep(Duration::from_millis(900));
    }
    Err(format!("Stopped after {} steps without finishing", cfg.agent_max_steps))
}

/// Laat het model een cel kiezen in een genummerd raster over `region` (lokale pixels van `shot`).
/// `region` wordt eerst vergroot tot ongeveer SEND_W breed, zodat kleine knoppen goed zichtbaar zijn.
/// Geeft de gekozen cel terug als (x, y, b, h) in lokale pixels.
fn grid_pick(
    cfg: &Config,
    shot: &Shot,
    region: (i32, i32, i32, i32),
    cols: u32,
    rows: u32,
    instruction: &str,
    feedback: &str,
    zoomed: bool,
) -> Result<Option<((f32, f32, f32, f32), String, RgbaImage)>, String> {
    let (rx, ry, rw, rh) = region;
    let crop = imageops::crop_imm(&shot.img, rx as u32, ry as u32, rw as u32, rh as u32).to_image();
    let f = SEND_W as f32 / rw as f32;
    let view = imageops::resize(&crop, SEND_W, ((rh as f32 * f).round() as u32).max(1), imageops::FilterType::Triangle);
    let overlay = vision::grid_overlay(&view, cols, rows);
    let what = if zoomed { "a zoomed-in part of a computer screen" } else { "a screenshot of a computer screen" };
    let prompt = format!(
        "The image is {what} with a magenta grid of {cols} columns x {rows} rows on top. Every cell has its number \
         in its top-left corner (1 to {n}, row by row, starting top-left).\n\
         Target: \"{instruction}\" (the description may be Dutch or English). {ASSISTANT_NOTE}\n{feedback}\n\
         Find the target and answer which cell contains the CENTER of the target. \
         Answer with ONLY a JSON object: {{\"found\": true, \"cell\": 17, \"element\": \"short description of what you found\"}} \
         or {{\"found\": false, \"reason\": \"...\"}}.",
        n = cols * rows
    );
    let ans = api::vision(cfg, &prompt, &[vision::jpeg(&overlay, 85)])?;
    let v = parse_json(&ans).ok_or_else(|| format!("The AI gave no usable answer: {ans}"))?;
    if !truthy(&v, "found") {
        return Ok(None);
    }
    let Some(cell) = num(&v, "cell").map(|c| c as u32) else { return Ok(None) };
    let Some((cx, cy, cw, ch)) = vision::grid_cell(view.width(), view.height(), cols, rows, cell) else { return Ok(None) };
    let local = (rx as f32 + cx / f, ry as f32 + cy / f, cw / f, ch / f);
    Ok(Some((local, text(&v, "element"), overlay)))
}

/// Gebied rond een cel, `margin` cel-groottes extra aan elke kant, binnen het scherm.
fn around(shot: &Shot, cell: (f32, f32, f32, f32), margin: f32) -> (i32, i32, i32, i32) {
    let (w, h) = (shot.img.width() as f32, shot.img.height() as f32);
    let (x, y, cw, ch) = cell;
    let x0 = (x - cw * margin).max(0.0);
    let y0 = (y - ch * margin).max(0.0);
    let x1 = (x + cw * (1.0 + margin)).min(w);
    let y1 = (y + ch * (1.0 + margin)).min(h);
    // Minimaal 120 px zodat er context zichtbaar blijft
    let (mut rw, mut rh) = ((x1 - x0).max(1.0), (y1 - y0).max(1.0));
    let (mut rx, mut ry) = (x0, y0);
    if rw < 120.0 {
        rx = (rx - (120.0 - rw) / 2.0).clamp(0.0, (w - 120.0).max(0.0));
        rw = 120.0f32.min(w);
    }
    if rh < 80.0 {
        ry = (ry - (80.0 - rh) / 2.0).clamp(0.0, (h - 80.0).max(0.0));
        rh = 80.0f32.min(h);
    }
    (rx as i32, ry as i32, rw as i32, rh as i32)
}

/// Laat het model een genummerd vak kiezen. `els` in schermcoördinaten; `to_view` zet een rechthoek om
/// naar pixels van `view` (het beeld dat het model ziet). Geeft (index, beschrijving) en het gemarkeerde beeld.
#[allow(clippy::too_many_arguments)]
fn marks_pick(
    cfg: &Config,
    view: &RgbaImage,
    els: &[UiElement],
    to_view: &dyn Fn((i32, i32, i32, i32)) -> (i32, i32, i32, i32),
    zoomed: bool,
    instruction: &str,
    feedback: &str,
) -> Result<(Option<(usize, String)>, RgbaImage), String> {
    let mut marked = view.clone();
    let mut list = String::new();
    let (t, sc) = if zoomed { (2, 2) } else { (1, 1) };
    for (i, e) in els.iter().enumerate() {
        let (x, y, w, h) = to_view(e.rect);
        vision::draw_box_ex(&mut marked, x, y, w.max(2), h.max(2), i + 1, vision::source_color(e.source), t, sc);
        list.push_str(&format!("{}: {} at ({}, {})\n", i + 1, detect::describe(e), x + w / 2, y + h / 2));
    }
    let what = if zoomed { "zoomed-in part of the screen" } else { "screenshot" };
    let matches = detect::name_matches(els, instruction, 8);
    let hint = if matches.is_empty() {
        String::new()
    } else {
        let m: Vec<String> = matches.iter().map(|&i| format!("{}: {}", i + 1, detect::describe(&els[i]))).collect();
        format!("Boxes whose name contains words from the target (check these first, but they can be wrong):\n{}\n\n", m.join("\n"))
    };
    let prompt = format!(
        "The {what} ({}x{} px) shows numbered boxes around things that can be clicked. Blue boxes are elements that \
         Windows reports (with their names), yellow boxes are text read from the screen, magenta boxes are icons or \
         buttons found visually (no name: look at the image to see what they are).\n\
         List (number: type \"name\" at (x, y) center in image pixels):\n{list}\n{hint}\
         Target to click: \"{instruction}\" (may be Dutch or English; e.g. \"stuur knop\" = send button). {ASSISTANT_NOTE}\n{feedback}\n\
         Pick the box that best matches the target, using both the names and the image. Names often differ from \
         the user's words (a microphone button may be called \"Start recording\" or \"Voice dictation\", a send button \
         may be an arrow icon). Elements of type \"text\" (and yellow boxes) are only labels or titles: when the target \
         is an icon, button or tab, choose the button/tab/icon itself, not a text label or panel title that merely \
         contains the same words. Answer with ONLY a JSON object: {{\"found\": true, \"id\": 12, \"element\": \"short description\"}} \
         or {{\"found\": false, \"reason\": \"...\"}} if none of the boxes is the target.",
        view.width(),
        view.height()
    );
    let ans = api::vision(cfg, &prompt, &[vision::jpeg(&marked, 85)])?;
    let v = parse_json(&ans).ok_or_else(|| format!("The AI gave no usable answer: {ans}"))?;
    if !truthy(&v, "found") {
        return Ok((None, marked));
    }
    let Some(id) = num(&v, "id").map(|i| i as usize) else { return Ok((None, marked)) };
    let Some(e) = els.get(id.wrapping_sub(1)) else { return Ok((None, marked)) };
    let mut desc = detect::describe(e);
    let said = text(&v, "element");
    if e.source == Source::Icon && !said.is_empty() {
        desc = format!("icon ({said})");
    }
    Ok((Some((id - 1, desc)), marked))
}

/// Methode 1: kies uit alles wat op het hele scherm gevonden is (Windows-elementen, tekst, iconen).
fn screen_pick(
    cfg: &Config,
    shot: &Shot,
    els: &[UiElement],
    instruction: &str,
    feedback: &str,
    hid: u64,
    attempt: u32,
) -> Result<Option<((i32, i32), String)>, String> {
    if els.len() < 3 {
        return Ok(None);
    }
    let (small, s) = vision::scaled(&shot.img, SEND_W);
    let o = shot.origin;
    let to_view = move |r: (i32, i32, i32, i32)| {
        (((r.0 - o.0) as f32 / s) as i32, ((r.1 - o.1) as f32 / s) as i32, (r.2 as f32 / s) as i32, (r.3 as f32 / s) as i32)
    };
    let (hit, marked) = marks_pick(cfg, &small, els, &to_view, false, instruction, feedback)?;
    history::add_image(hid, &format!("Attempt {attempt}: everything found on screen"), &marked);
    Ok(hit.map(|(i, d)| {
        let (cx, cy) = els[i].center();
        ((cx - o.0, cy - o.1), d)
    }))
}

/// Methode 2 ("fijner kijken"): vergroot het gebied `region` (lokale pixels) en zoek daar opnieuw naar
/// tekst en iconen, nu ook kleine. Windows-elementen in dat gebied doen ook mee.
#[allow(clippy::too_many_arguments)]
fn zoom_pick(
    cfg: &Config,
    shot: &Shot,
    region: (i32, i32, i32, i32),
    screen_els: &[UiElement],
    instruction: &str,
    feedback: &str,
    hid: u64,
    attempt: u32,
) -> Result<Option<((i32, i32), String)>, String> {
    let (rx, ry, rw, rh) = region;
    let crop = imageops::crop_imm(&shot.img, rx as u32, ry as u32, rw as u32, rh as u32).to_image();
    let f = (SEND_W as f32 / rw as f32).clamp(1.0, 4.0);
    let view = imageops::resize(
        &crop,
        (rw as f32 * f).round() as u32,
        (rh as f32 * f).round() as u32,
        imageops::FilterType::CatmullRom,
    );
    let origin = (shot.origin.0 + rx, shot.origin.1 + ry);
    let inside = |e: &&UiElement| {
        let (cx, cy) = e.center();
        e.source == Source::Windows && cx >= origin.0 && cy >= origin.1 && cx < origin.0 + rw && cy < origin.1 + rh
    };
    let mut els: Vec<UiElement> = screen_els.iter().filter(inside).cloned().collect();
    detect::add_visual(&mut els, &view, f, &crop, origin, 6, 72, 28.0);
    if els.is_empty() {
        return Ok(None);
    }
    let to_view = move |r: (i32, i32, i32, i32)| {
        (
            ((r.0 - origin.0) as f32 * f) as i32,
            ((r.1 - origin.1) as f32 * f) as i32,
            (r.2 as f32 * f) as i32,
            (r.3 as f32 * f) as i32,
        )
    };
    let (hit, marked) = marks_pick(cfg, &view, &els, &to_view, true, instruction, feedback)?;
    history::add_image(hid, &format!("Attempt {attempt}: looking closer"), &marked);
    Ok(hit.map(|(i, d)| {
        let (cx, cy) = els[i].center();
        ((cx - shot.origin.0, cy - shot.origin.1), d)
    }))
}

/// Zoek een element:
/// 1. tussen alles wat op het scherm gevonden is (Windows-elementen, tekst via OCR, iconen);
/// 2. niet gevonden: raster om het gebied te bepalen, daar inzoomen en fijner zoeken naar tekst en iconen;
/// 3. nog steeds niet: verder inzoomen met het raster.
///
/// Geeft (lokaal punt, beschrijving) terug, of None als het niet gevonden is.
fn locate(
    cfg: &Config,
    shot: &Shot,
    instruction: &str,
    feedback: &str,
    hid: u64,
    attempt: u32,
) -> Result<Option<((i32, i32), String)>, String> {
    let els = detect::screen_elements(&shot.img, shot.origin, cfg.screen_ocr);
    if let Some(hit) = screen_pick(cfg, shot, &els, instruction, feedback, hid, attempt)? {
        return Ok(Some(hit));
    }
    let full = (0, 0, shot.img.width() as i32, shot.img.height() as i32);
    let Some((cell, element, ov)) = grid_pick(cfg, shot, full, 12, 8, instruction, feedback, false)? else {
        return Ok(None);
    };
    history::add_image(hid, &format!("Attempt {attempt}: grid 1"), &ov);
    let target = if element.is_empty() { instruction.to_string() } else { format!("{instruction} ({element})") };
    if cfg.screen_ocr {
        if let Some(hit) = zoom_pick(cfg, shot, around(shot, cell, 1.0), &els, &target, feedback, hid, attempt)? {
            return Ok(Some(hit));
        }
    }
    let mut best = cell;
    // Verder inzoomen rond de gekozen cel
    for (stage, (cols, rows)) in [(2, (8u32, 6u32)), (3, (6, 5))] {
        let region = around(shot, best, 1.0);
        match grid_pick(cfg, shot, region, cols, rows, &target, "", true)? {
            Some((c, _, ov)) => {
                history::add_image(hid, &format!("Attempt {attempt}: grid {stage}"), &ov);
                best = c;
            }
            None => break,
        }
    }
    let center = ((best.0 + best.2 / 2.0) as i32, (best.1 + best.3 / 2.0) as i32);
    Ok(Some((center, element)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Multi-step agent on the TargetTest window; test_guard blocks anything outside it.
    #[test]
    #[ignore]
    fn agent_on_test_window() {
        win::set_dpi_aware();
        let mut cfg = Config::load();
        cfg.agent_confirm = false;
        cfg.agent_max_steps = 8;
        cfg.save_screenshots = false;
        std::thread::sleep(Duration::from_secs(2));
        win::set_cursor_pos(300, 300);
        let mut log = |m: String| println!("  log: {m}");
        let r = run_agent(&cfg, "In het venster TargetTest: vervang de tekst in het tekstvak door 'Groetjes van de agent' en klik daarna op Send", &mut log);
        println!("agent result: {r:?}");
    }

    /// Real click on the TargetTest window (dev notes). Refuses to click outside it.
    #[test]
    #[ignore]
    fn click_send_in_test_window() {
        win::set_dpi_aware();
        let cfg = Config::load();
        std::thread::sleep(Duration::from_secs(2));
        let shot = capture_at(300, 300).unwrap();
        let r = locate(&cfg, &shot, "the Send button in the TargetTest window", "", 0, 1).unwrap();
        println!("located: {r:?}");
        let ((x, y), _) = r.expect("not found");
        let (ax, ay) = (shot.origin.0 + x, shot.origin.1 + y);
        let root = win::root_at(ax, ay);
        let mut buf = [0u16; 64];
        let n = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW(root as _, buf.as_mut_ptr(), 64) };
        assert_eq!(String::from_utf16_lossy(&buf[..n as usize]), "TargetTest", "point is not in the test window, refusing to click");
        let mut before = shot.img.clone();
        vision::draw_marker(&mut before, x, y);
        input::click_at(ax, ay, MouseButton::Left, false).unwrap();
        std::thread::sleep(Duration::from_millis(1000));
        let after = capture_at(ax, ay).unwrap();
        println!("verify: {:?}", verify(&cfg, &before, &after.img, "click on the Send button in the TargetTest window"));
    }

    /// "Look closer" alone: no Windows elements, only zoomed OCR + icons. Never clicks.
    #[test]
    #[ignore]
    fn zoom_pick_on_real_screen() {
        win::set_dpi_aware();
        let mut cfg = Config::load();
        cfg.mistral_vision_model = "mistral-large-latest".into();
        let shot = capture_at(10, 10).unwrap();
        let (w, h) = (shot.img.width() as i32, shot.img.height() as i32);
        let dir = std::env::var("SPRAAK_TEST_DIR").unwrap();
        let cases = [
            ("het luidspreker (volume) icoon in de taakbalk", (w - 420, h - 60, 420, 60)),
            ("het vergrootglas (Search) icoon in de linkerbalk", (0, 40, 120, 300)),
            ("de Commit knop", (40, 100, 420, 120)),
        ];
        for (i, (t, region)) in cases.iter().enumerate() {
            let r = zoom_pick(&cfg, &shot, *region, &[], t, "", 0, 1).unwrap();
            println!("{t:?} in {region:?} -> {r:?}");
            if let Some(((x, y), _)) = r {
                let mut img = shot.img.clone();
                vision::draw_marker(&mut img, x, y);
                let crop = imageops::crop_imm(&img, region.0 as u32, region.1 as u32, region.2 as u32, region.3 as u32).to_image();
                crop.save(format!("{dir}/zoom_{i}.png")).unwrap();
            }
        }
    }

    /// Measures Mistral latency: sequential vs. several requests at once with ONE key. Never clicks.
    #[test]
    #[ignore]
    fn parallel_latency() {
        use std::time::Instant;
        win::set_dpi_aware();
        let cfg = Config::load();
        let shot = capture_at(10, 10).unwrap();
        let full = (0, 0, shot.img.width() as i32, shot.img.height() as i32);
        let call = |i: usize| {
            let t = Instant::now();
            let r = grid_pick(&cfg, &shot, full, 12, 8, "the Search (magnifying glass) icon", "", false);
            let ok = match &r {
                Ok(Some(_)) => "found".to_string(),
                Ok(None) => "not found".to_string(),
                Err(e) => format!("ERROR {}", e.chars().take(120).collect::<String>()),
            };
            println!("    req {i}: {:>5} ms  {ok}", t.elapsed().as_millis());
            t.elapsed().as_millis()
        };
        let t = Instant::now();
        let els = detect::screen_elements(&shot.img, shot.origin, true);
        println!("detect: {} elements in {} ms", els.len(), t.elapsed().as_millis());
        call(0); // warm up connection
        println!("sequential x3:");
        let t = Instant::now();
        for i in 1..=3 {
            call(i);
        }
        println!("  total {} ms", t.elapsed().as_millis());
        for n in [2usize, 3, 4] {
            std::thread::sleep(Duration::from_secs(2));
            println!("parallel x{n}:");
            let t = Instant::now();
            std::thread::scope(|s| {
                let hs: Vec<_> = (0..n).map(|i| s.spawn(move || call(i + 1))).collect();
                for h in hs {
                    h.join().unwrap();
                }
            });
            println!("  total {} ms", t.elapsed().as_millis());
        }
        std::thread::sleep(Duration::from_secs(2));
        println!("detect overlapped with one request:");
        let t = Instant::now();
        std::thread::scope(|s| {
            let a = s.spawn(|| call(1));
            let b = s.spawn(|| detect::screen_elements(&shot.img, shot.origin, true).len());
            a.join().unwrap();
            b.join().unwrap();
        });
        println!("  total {} ms", t.elapsed().as_millis());
    }

    /// Only locates (never clicks). Saves marked screenshots to $SPRAAK_TEST_DIR.
    #[test]
    #[ignore]
    fn locate_on_real_screen() {
        win::set_dpi_aware();
        let mut cfg = Config::load();
        if let Ok(m) = std::env::var("SPRAAK_VISION_MODEL") {
            cfg.mistral_vision_model = m;
        }
        let dir = std::env::var("SPRAAK_TEST_DIR").unwrap();
        let shot = capture_at(10, 10).unwrap();
        let items: Vec<String> = std::env::var("SPRAAK_TARGETS").unwrap().split('|').map(String::from).collect();
        for (i, t) in items.iter().enumerate() {
            let start = std::time::Instant::now();
            let r = locate(&cfg, &shot, t, "", 0, 1).unwrap();
            println!("{t:?} -> {r:?} in {:?}", start.elapsed());
            if let Some(((x, y), _)) = r {
                let mut img = shot.img.clone();
                vision::draw_marker(&mut img, x, y);
                img.save(format!("{dir}/locate_{i}.png")).unwrap();
            }
        }
    }
}
