//! Windows UI Automation: lijst van klikbare elementen met hun exacte positie en naam
//! (zoals "Send (Enter)", "Voice dictation"). Veel nauwkeuriger dan een AI pixels laten schatten.

use crate::win;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::*;

/// Waar een element vandaan komt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Gemeld door Windows (UI Automation): exacte naam en positie.
    Windows,
    /// Tekst gevonden met OCR.
    Text,
    /// Icoon/knop gevonden met beeldanalyse (geen naam).
    Icon,
}

#[derive(Clone, Debug)]
pub struct UiElement {
    pub name: String,
    pub kind: &'static str,
    /// x, y, breedte, hoogte in schermcoördinaten
    pub rect: (i32, i32, i32, i32),
    pub source: Source,
}

impl UiElement {
    pub fn center(&self) -> (i32, i32) {
        (self.rect.0 + self.rect.2 / 2, self.rect.1 + self.rect.3 / 2)
    }
}

fn kind_name(id: i32) -> Option<&'static str> {
    Some(match id {
        50000 => "button",
        50002 => "checkbox",
        50003 => "combobox",
        50004 => "edit",
        50005 => "link",
        50006 => "image",
        50007 => "listitem",
        50011 => "menuitem",
        50013 => "radio",
        50015 => "slider",
        50016 => "spinner",
        50020 => "text",
        50025 => "custom",
        50026 => "group",
        50019 => "tab",
        50024 => "treeitem",
        50029 => "dataitem",
        50030 => "document",
        50031 => "splitbutton",
        50035 => "header",
        50036 => "headeritem",
        _ => return None,
    })
}

/// Vensters om te doorzoeken: eerst het actieve venster, het laatst gebruikte, het venster onder de muis
/// en de taakbalk; daarna de andere zichtbare vensters op dit scherm (van voor naar achter).
pub fn candidate_windows(screen: (i32, i32, i32, i32)) -> Vec<isize> {
    let mut v = Vec::new();
    let center = win::root_at(screen.0 + screen.2 / 2, screen.1 + screen.3 / 2);
    let first = [win::foreground_window(), win::last_external(), win::root_under_cursor(), center, win::taskbar()];
    for h in first.into_iter().chain(win::visible_windows(screen)) {
        if h != 0 && !win::is_own_window(h) && !v.contains(&h) {
            v.push(h);
        }
        if v.len() >= 10 {
            break;
        }
    }
    v
}

/// Vensters die al eens gevraagd zijn (Chromium-boom staat dan aan; niet opnieuw wachten).
static WOKEN: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<isize>>> =
    std::sync::LazyLock::new(Default::default);

/// Alle zichtbare, klikbare elementen binnen `screen` (x, y, b, h).
pub fn elements(hwnds: &[isize], screen: (i32, i32, i32, i32)) -> Result<Vec<UiElement>, String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let uia: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(|e| format!("UI Automation: {e}"))?;
        let cache = uia.CreateCacheRequest().map_err(|e| e.to_string())?;
        for p in [UIA_NamePropertyId, UIA_ControlTypePropertyId, UIA_BoundingRectanglePropertyId, UIA_IsOffscreenPropertyId] {
            let _ = cache.AddProperty(p);
        }
        let cond = uia
            .CreatePropertyCondition(UIA_IsControlElementPropertyId, &VARIANT::from(true))
            .map_err(|e| e.to_string())?;
        let mut out: Vec<UiElement> = Vec::new();
        for (wi, &h) in hwnds.iter().enumerate() {
            let Ok(root) = uia.ElementFromHandle(HWND(h as _)) else { continue };
            let mut arr = root.FindAllBuildCache(TreeScope_Descendants, &cond, &cache).ok();
            // Chromium/Electron-apps (VS Code, Chrome…) zetten hun boom pas aan na de eerste vraag
            // (alleen bij de belangrijkste vensters even wachten)
            let first_time = WOKEN.lock().map(|mut w| w.insert(h)).unwrap_or(false);
            if wi < 3 && first_time && arr.as_ref().and_then(|a| a.Length().ok()).unwrap_or(0) < 15 {
                std::thread::sleep(std::time::Duration::from_millis(700));
                arr = root.FindAllBuildCache(TreeScope_Descendants, &cond, &cache).ok();
            }
            let Some(arr) = arr else { continue };
            let n = arr.Length().unwrap_or(0);
            for i in 0..n {
                let Ok(e) = arr.GetElement(i) else { continue };
                let Some(kind) = e.CachedControlType().ok().and_then(|t| kind_name(t.0)) else { continue };
                if e.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(true) {
                    continue;
                }
                let Ok(r) = e.CachedBoundingRectangle() else { continue };
                let (w, hgt) = (r.right - r.left, r.bottom - r.top);
                if w < 4 || hgt < 4 || w > screen.2 || hgt > screen.3 {
                    continue;
                }
                let name = e.CachedName().map(|b| b.to_string()).unwrap_or_default();
                let name: String = name.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
                if name.is_empty() && !matches!(kind, "edit" | "document") {
                    continue;
                }
                // Groepen/custom-elementen alleen als ze klein zijn (anders zijn het vaak hele panelen)
                if matches!(kind, "group" | "custom") && (w as i64 * hgt as i64) * 33 > screen.2 as i64 * screen.3 as i64 {
                    continue;
                }
                let el = UiElement { name, kind, rect: (r.left, r.top, w, hgt), source: Source::Windows };
                let (cx, cy) = el.center();
                // Binnen dit scherm en niet bedekt door een ander venster
                if cx < screen.0 || cy < screen.1 || cx >= screen.0 + screen.2 || cy >= screen.1 + screen.3 {
                    continue;
                }
                if win::root_at(cx, cy) != h {
                    continue;
                }
                if out.iter().any(|o| o.rect == el.rect && o.name == el.name) {
                    continue;
                }
                // Cellen binnen een lijstregel (Verkenner, details-weergave): de regel zelf is genoeg
                if kind == "dataitem"
                    && out.iter().any(|o| {
                        matches!(o.kind, "listitem" | "treeitem")
                            && cx >= o.rect.0
                            && cy >= o.rect.1
                            && cx < o.rect.0 + o.rect.2
                            && cy < o.rect.1 + o.rect.3
                    })
                {
                    continue;
                }
                // Tekst binnen een knop/link met dezelfde naam is dubbel
                if kind == "text"
                    && out.iter().any(|o| {
                        o.kind != "text"
                            && cx >= o.rect.0
                            && cy >= o.rect.1
                            && cx < o.rect.0 + o.rect.2
                            && cy < o.rect.1 + o.rect.3
                            && (o.name.contains(&el.name) || o.rect.2 * o.rect.3 < el.rect.2 * el.rect.3 * 3)
                    })
                {
                    continue;
                }
                out.push(el);
            }
        }
        out.truncate(900);
        Ok(out)
    }
}
