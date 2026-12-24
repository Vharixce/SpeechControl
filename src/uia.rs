//! Windows UI Automation: lijst van klikbare elementen met hun exacte positie en naam
//! (zoals "Send (Enter)", "Voice dictation"). Veel nauwkeuriger dan een AI pixels laten schatten.

use crate::win;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::*;

#[derive(Clone, Debug)]
pub struct UiElement {
    pub name: String,
    pub kind: &'static str,
    /// x, y, breedte, hoogte in schermcoördinaten
    pub rect: (i32, i32, i32, i32),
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
        50019 => "tab",
        50024 => "treeitem",
        50029 => "dataitem",
        50030 => "document",
        50031 => "splitbutton",
        50035 => "header",
        _ => return None,
    })
}

/// Vensters om te doorzoeken: het actieve venster, het laatst gebruikte, het venster onder de muis
/// en de taakbalk.
pub fn candidate_windows(screen: (i32, i32, i32, i32)) -> Vec<isize> {
    let mut v = Vec::new();
    let center = win::root_at(screen.0 + screen.2 / 2, screen.1 + screen.3 / 2);
    for h in [win::foreground_window(), win::last_external(), win::root_under_cursor(), center, win::taskbar()] {
        if h != 0 && !win::is_own_window(h) && !v.contains(&h) {
            v.push(h);
        }
    }
    v
}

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
        for &h in hwnds {
            let Ok(root) = uia.ElementFromHandle(HWND(h as _)) else { continue };
            let mut arr = root.FindAllBuildCache(TreeScope_Descendants, &cond, &cache).ok();
            // Chromium/Electron-apps (VS Code, Chrome…) zetten hun boom pas aan na de eerste vraag
            if arr.as_ref().and_then(|a| a.Length().ok()).unwrap_or(0) < 15 {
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
                let el = UiElement { name, kind, rect: (r.left, r.top, w, hgt) };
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
                out.push(el);
            }
        }
        out.truncate(300);
        Ok(out)
    }
}
