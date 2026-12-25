//! Toetsenbord- en muisacties: tekst typen/plakken, sneltoetsen, klikken, macro's.

use crate::config::{Config, InsertMethod, InsertTarget, MouseButton, Step};
use crate::{agent, history, vision, win};
use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use std::sync::Mutex;
use std::time::{Duration, Instant};

fn enigo() -> Result<Enigo, String> {
    Enigo::new(&Settings::default()).map_err(|e| format!("Input simulation not available: {e}"))
}

/// Waar we de vorige keer in een tekstveld hebben geklikt: (x, y, venster).
static LAST_CLICK: Mutex<Option<(i32, i32, isize)>> = Mutex::new(None);
/// Waar het programma zelf de muis heeft achtergelaten (na een klik van de AI of een toets).
static PLACED: Mutex<Option<(i32, i32)>> = Mutex::new(None);

/// De muis staat hier door het programma, niet door jou: tekst gaat dan naar het veld dat nu de
/// focus heeft, zonder nog eens op dezelfde plek te klikken (dat zou bijv. een tweede tabblad openen).
pub fn mark_placed() {
    *PLACED.lock().unwrap() = Some(win::cursor_pos());
}

/// Zorg dat het juiste tekstveld de focus heeft.
/// UnderMouse: klik in het veld onder de muis, maar alleen als de muis verplaatst is
/// of een ander venster actief is (zodat doortypen op dezelfde plek de cursor niet verzet).
/// Staat de muis boven SpeechControl zelf, dan gaat de tekst naar het laatst actieve venster.
pub fn focus_target(target: InsertTarget) -> Result<(), String> {
    win::wait_modifiers_released();
    let placed = *PLACED.lock().unwrap() == Some(win::cursor_pos());
    if target == InsertTarget::UnderMouse && !placed {
        if let Some(spot @ (x, y, root)) = win::window_under_cursor() {
            let mut last = LAST_CLICK.lock().unwrap();
            if win::foreground_window() != root || *last != Some(spot) {
                agent::test_guard(root)?;
                let mut e = enigo()?;
                win::set_cursor_pos(x, y);
                e.button(Button::Left, Direction::Click).map_err(|x| x.to_string())?;
                std::thread::sleep(Duration::from_millis(150));
                *last = Some(spot);
            }
            return Ok(());
        }
    }
    win::ensure_target_focus();
    Ok(())
}

pub fn insert_text(text: &str, method: InsertMethod, target: InsertTarget) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    focus_target(target)?;
    agent::test_guard(win::foreground_window())?;
    match method {
        InsertMethod::Type => enigo()?.text(text).map_err(|e| e.to_string()),
        InsertMethod::Paste => {
            let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
            let old = cb.get_text().ok();
            cb.set_text(text.to_string()).map_err(|e| e.to_string())?;
            std::thread::sleep(Duration::from_millis(40));
            press_combo("ctrl+v")?;
            std::thread::sleep(Duration::from_millis(250));
            if let Some(old) = old {
                let _ = cb.set_text(old);
            }
            Ok(())
        }
    }
}

/// Druk toetsen in het actieve venster (spraakopdracht "press enter").
pub fn press_in_target(combo: &str) -> Result<(), String> {
    win::wait_modifiers_released();
    win::ensure_target_focus();
    press_combo(combo)
}

/// Verplaatst deze combinatie de cursor naar een ander veld of venster (nieuw tabblad, startmenu, zoekbalk)?
fn moves_focus(combo: &str) -> bool {
    let c = combo.trim().to_lowercase();
    ["tab", "win", "f6"].iter().any(|k| c.split('+').any(|p| p.trim() == *k))
        || ["ctrl+t", "ctrl+n", "ctrl+l", "ctrl+f", "ctrl+k", "ctrl+e", "ctrl+w", "ctrl+shift+t", "ctrl+shift+n"].contains(&c.as_str())
}

/// Scroll waar de muis nu staat, in stukjes zodat elk programma het bijhoudt.
pub fn scroll_here(amount: i32) -> Result<(), String> {
    let mut e = enigo()?;
    let mut left = amount;
    while left != 0 {
        let n = left.clamp(-10, 10);
        e.scroll(n, Axis::Vertical).map_err(|x| x.to_string())?;
        left -= n;
        std::thread::sleep(Duration::from_millis(15));
    }
    Ok(())
}

/// Kopieer de huidige selectie (Ctrl+C) en geef de tekst terug.
pub fn copy_selection() -> Result<String, String> {
    win::wait_modifiers_released();
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    let old = cb.get_text().ok();
    let _ = cb.set_text(String::new());
    press_combo("ctrl+c")?;
    let mut text = String::new();
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(600) {
        std::thread::sleep(Duration::from_millis(50));
        if let Ok(t) = cb.get_text() {
            if !t.is_empty() {
                text = t;
                break;
            }
        }
    }
    if let Some(old) = old {
        let _ = cb.set_text(old);
    }
    Ok(text)
}

fn parse_key(name: &str) -> Result<Key, String> {
    let n = name.trim().to_lowercase();
    let k = match n.as_str() {
        "ctrl" | "control" => Key::Control,
        "shift" => Key::Shift,
        "alt" => Key::Alt,
        "win" | "windows" | "super" | "meta" | "cmd" => Key::Meta,
        "enter" | "return" => Key::Return,
        "tab" => Key::Tab,
        "esc" | "escape" => Key::Escape,
        "space" | "spatie" => Key::Space,
        "backspace" => Key::Backspace,
        "delete" | "del" => Key::Delete,
        "insert" | "ins" => Key::Insert,
        "up" | "omhoog" => Key::UpArrow,
        "down" | "omlaag" => Key::DownArrow,
        "left" | "links" => Key::LeftArrow,
        "right" | "rechts" => Key::RightArrow,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" | "pgup" => Key::PageUp,
        "pagedown" | "pgdn" => Key::PageDown,
        "printscreen" | "prtsc" => Key::PrintScr,
        "pause" => Key::Pause,
        "capslock" => Key::CapsLock,
        "volumeup" => Key::VolumeUp,
        "volumedown" => Key::VolumeDown,
        "mute" => Key::VolumeMute,
        "playpause" => Key::MediaPlayPause,
        "next" => Key::MediaNextTrack,
        "prev" | "previous" => Key::MediaPrevTrack,
        // VK_OEM_PLUS / VK_OEM_MINUS: "ctrl+plus" om in te zoomen
        "plus" | "=" => Key::Other(0xBB),
        "minus" | "-" => Key::Other(0xBD),
        _ => {
            if let Some(num) = n.strip_prefix('f').and_then(|r| r.parse::<u32>().ok()) {
                if (1..=24).contains(&num) {
                    // VK_F1 = 0x70
                    return Ok(Key::Other(0x70 + num - 1));
                }
            }
            let mut chars = n.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_alphanumeric() => {
                    // Virtuele toetscode (werkt ook samen met Ctrl/Alt)
                    Key::Other(c.to_ascii_uppercase() as u32)
                }
                (Some(c), None) => Key::Unicode(c),
                _ => return Err(format!("Unknown key: '{name}'")),
            }
        }
    };
    Ok(k)
}

/// Druk een combinatie zoals "ctrl+shift+s". Meerdere combinaties scheiden met komma's.
pub fn press_combo(spec: &str) -> Result<(), String> {
    let mut e = enigo()?;
    agent::test_guard(win::foreground_window())?;
    for combo in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let keys = combo.split('+').map(parse_key).collect::<Result<Vec<_>, _>>()?;
        let (last, mods) = keys.split_last().ok_or("empty key combination")?;
        for m in mods {
            e.key(*m, Direction::Press).map_err(|x| x.to_string())?;
        }
        let r = e.key(*last, Direction::Click).map_err(|x| x.to_string());
        for m in mods.iter().rev() {
            let _ = e.key(*m, Direction::Release);
        }
        r?;
        if moves_focus(combo) {
            mark_placed();
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    Ok(())
}

pub fn validate_combo(spec: &str) -> Result<(), String> {
    for combo in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        for k in combo.split('+') {
            parse_key(k)?;
        }
    }
    Ok(())
}

/// Scroll met het muiswiel op (x, y). Positief = omlaag.
pub fn scroll_at(x: i32, y: i32, amount: i32) -> Result<(), String> {
    let mut e = enigo()?;
    win::set_cursor_pos(x, y);
    std::thread::sleep(Duration::from_millis(40));
    e.scroll(amount, Axis::Vertical).map_err(|x| x.to_string())
}

pub fn click_at(x: i32, y: i32, button: MouseButton, double: bool) -> Result<(), String> {
    agent::test_guard(win::root_at(x, y))?;
    let mut e = enigo()?;
    win::set_cursor_pos(x, y);
    // Een kleine beweging via enigo zodat apps de muis echt "zien" bewegen
    let _ = e.move_mouse(0, 0, Coordinate::Rel);
    std::thread::sleep(Duration::from_millis(40));
    let b = match button {
        MouseButton::Left => Button::Left,
        MouseButton::Right => Button::Right,
        MouseButton::Middle => Button::Middle,
    };
    e.button(b, Direction::Click).map_err(|x| x.to_string())?;
    if double {
        std::thread::sleep(Duration::from_millis(60));
        e.button(b, Direction::Click).map_err(|x| x.to_string())?;
    }
    mark_placed();
    Ok(())
}

/// Voer de stappen van een spraakcommando uit.
pub fn run_steps(steps: &[Step], cfg: &Config, host: &dyn agent::Host) -> Result<(), String> {
    let method = cfg.insert_method;
    win::wait_modifiers_released();
    win::ensure_target_focus();
    for step in steps {
        match step {
            Step::Keys { keys } => press_combo(keys)?,
            Step::Type { text } => insert_text(text, method, InsertTarget::LastWindow)?,
            Step::Click { x, y, button, double } => click_at(*x, *y, *button, *double)?,
            Step::Wait { ms } => std::thread::sleep(Duration::from_millis(*ms as u64)),
            Step::AiClick { instruction, button, double } => agent::ai_click(cfg, instruction, *button, *double, host)?,
            Step::ClickImage { path, threshold, button, double, timeout_ms } => {
                let template = vision::load_template(path)?;
                let start = Instant::now();
                loop {
                    let hit = vision::find_on_screen(&template)?;
                    let found = hit.as_ref().is_some_and(|h| h.score >= *threshold);
                    let give_up = !found && start.elapsed().as_millis() >= *timeout_ms as u128;
                    if found || give_up {
                        // Bewaar de screenshot in de geschiedenis
                        let hid = history::start("Image click", path, cfg.save_screenshots);
                        if let Some(h) = &hit {
                            let mut img = h.shot.clone();
                            if found {
                                vision::draw_marker(&mut img, h.x - h.origin.0, h.y - h.origin.1);
                            }
                            history::add_image(hid, if found { "screen (red = click)" } else { "screen (not found)" }, &img);
                        }
                        let score = hit.as_ref().map(|h| h.score * 100.0).unwrap_or(0.0);
                        if found {
                            let h = hit.unwrap();
                            history::finish(hid, &format!("✓ Found at ({}, {}), match {score:.0}%", h.x, h.y));
                            host.log(format!("Image found at ({}, {}), match {score:.0}%", h.x, h.y));
                            click_at(h.x, h.y, *button, *double)?;
                            break;
                        }
                        history::finish(hid, &format!("✗ Not found (best match {score:.0}%)"));
                        return Err(format!("Image not found on screen (best match {score:.0}%): {path}"));
                    }
                    std::thread::sleep(Duration::from_millis(300));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs the test window from the dev notes (a text box at 100,100 – 600,400).
    #[test]
    #[ignore]
    fn types_into_field_under_mouse() {
        win::set_dpi_aware();
        std::thread::sleep(Duration::from_secs(3));
        win::set_cursor_pos(350, 250);
        // Safety: only type if the test window really is under the mouse
        let (_, _, root) = win::window_under_cursor().expect("no window under mouse");
        let mut buf = [0u16; 64];
        let n = unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW(root as _, buf.as_mut_ptr(), 64)
        };
        let title = String::from_utf16_lossy(&buf[..n as usize]);
        assert_eq!(title, "TargetTest", "test window is not under the mouse, refusing to type");
        insert_text("Hello under the mouse", InsertMethod::Type, InsertTarget::UnderMouse).unwrap();
        // Mouse not moved: must continue at the caret, not click again
        insert_text(" and more.", InsertMethod::Type, InsertTarget::UnderMouse).unwrap();
        press_combo("enter").unwrap();
        insert_text("Pasted line", InsertMethod::Paste, InsertTarget::UnderMouse).unwrap();
    }
}
