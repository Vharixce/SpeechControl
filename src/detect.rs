//! Alles wat je op een scherm kunt aanklikken, uit drie bronnen:
//! 1. Windows UI Automation (exacte namen en posities),
//! 2. tekst die met OCR op het scherm gelezen wordt,
//! 3. iconen/knoppen zonder naam, gevonden met beeldanalyse.
//! Dezelfde lijst wordt gebruikt door de AI-klik, de agent en de live overlay.

use crate::uia::{self, Source, UiElement};
use crate::{ocr, vision, win};
use xcap::image::{RgbaImage, imageops};

type Rect = (i32, i32, i32, i32);

const MAX_ELEMENTS: usize = 520;
/// Maximaal aantal Windows-elementen, zodat er plek blijft voor tekst en iconen.
const MAX_WINDOWS: usize = 380;
const MAX_ICONS: usize = 120;

fn area(r: Rect) -> i64 {
    r.2.max(0) as i64 * r.3.max(0) as i64
}

fn overlap(a: Rect, b: Rect) -> i64 {
    let w = (a.0 + a.2).min(b.0 + b.2) - a.0.max(b.0);
    let h = (a.1 + a.3).min(b.1 + b.3) - a.1.max(b.1);
    if w <= 0 || h <= 0 { 0 } else { w as i64 * h as i64 }
}

/// Ligt `r` voor minstens `frac` binnen een bestaand element dat hooguit `ratio` keer zo groot is?
fn covered(r: Rect, els: &[UiElement], frac: f32, ratio: i64, only: Option<Source>) -> bool {
    let a = area(r).max(1);
    els.iter().any(|e| {
        only.is_none_or(|s| e.source == s)
            && overlap(r, e.rect) as f32 >= frac * a as f32
            && area(e.rect) <= a.saturating_mul(ratio)
    })
}

/// Alle elementen op het scherm van `img` (linkerbovenhoek `origin`).
/// `extra`: ook tekst (OCR) en iconen zoeken.
pub fn screen_elements(img: &RgbaImage, origin: (i32, i32), extra: bool) -> Vec<UiElement> {
    let screen = (origin.0, origin.1, img.width() as i32, img.height() as i32);
    let mut els = uia::elements(&uia::candidate_windows(screen), screen).unwrap_or_default();
    if extra {
        add_visual(&mut els, img, 1.0, img, origin, 10, 72, 40.0);
    } else {
        els.truncate(MAX_ELEMENTS);
    }
    els
}

/// Verdeel één globaal elementbudget eerlijk over de monitoren die iets vonden.
fn merge_monitor_elements(groups: Vec<Vec<UiElement>>) -> Vec<UiElement> {
    let groups: Vec<_> = groups.into_iter().filter(|g| !g.is_empty()).collect();
    if groups.is_empty() {
        return Vec::new();
    }
    let quota = (MAX_ELEMENTS / groups.len()).max(1);
    groups
        .into_iter()
        .flat_map(|els| els.into_iter().take(quota))
        .take(MAX_ELEMENTS)
        .collect()
}

/// Elementen op een composiet van meerdere monitoren. Elke monitor wordt apart
/// bijgesneden, zodat UIA, OCR en de elementlimieten per scherm geldig blijven.
/// `monitors` bevat globale schermrechthoeken (x, y, breedte, hoogte).
pub fn screen_elements_multi(
    img: &RgbaImage,
    origin: (i32, i32),
    extra: bool,
    monitors: &[(i32, i32, i32, i32)],
) -> Vec<UiElement> {
    if monitors.len() <= 1 {
        return screen_elements(img, origin, extra);
    }
    let mut groups = Vec::new();
    for &(x, y, w, h) in monitors {
        let (rx, ry) = (x - origin.0, y - origin.1);
        if rx < 0
            || ry < 0
            || w <= 0
            || h <= 0
            || rx.saturating_add(w) > img.width() as i32
            || ry.saturating_add(h) > img.height() as i32
        {
            continue;
        }
        let crop = imageops::crop_imm(img, rx as u32, ry as u32, w as u32, h as u32).to_image();
        groups.push(screen_elements(&crop, (x, y), extra));
    }
    if groups.iter().all(Vec::is_empty) {
        screen_elements(img, origin, extra)
    } else {
        merge_monitor_elements(groups)
    }
}

/// Voeg tekst en iconen toe die nog niet in `els` staan.
/// `ocr_img`: beeld van het gebied vanaf `origin`, vergroot met factor `zoom` (kleine tekst leest beter).
/// `blob_img`: hetzelfde gebied op ware grootte. `min`/`max`/`thresh`: zie `vision::find_blobs`.
#[allow(clippy::too_many_arguments)]
pub fn add_visual(
    els: &mut Vec<UiElement>,
    ocr_img: &RgbaImage,
    zoom: f32,
    blob_img: &RgbaImage,
    origin: (i32, i32),
    min: i32,
    max: i32,
    thresh: f32,
) {
    let (texts, blobs) =
        rayon::join(|| ocr::recognize(ocr_img).unwrap_or_default(), || vision::find_blobs(blob_img, min, max, thresh));
    let own = |r: Rect| win::is_own_window(win::root_at(r.0 + r.2 / 2, r.1 + r.3 / 2));
    let texts: Vec<(String, Rect)> = texts
        .into_iter()
        .map(|t| {
            let r = (
                origin.0 + (t.rect.0 as f32 / zoom) as i32,
                origin.1 + (t.rect.1 as f32 / zoom) as i32,
                ((t.rect.2 as f32 / zoom).ceil() as i32).max(1),
                ((t.rect.3 as f32 / zoom).ceil() as i32).max(1),
            );
            (t.text, r)
        })
        .collect();
    drop_stale(els, &texts);
    // Vensters vooraan in de lijst zijn het belangrijkst (actief venster eerst)
    let mut n_win = 0;
    els.retain(|e| {
        if e.source != Source::Windows {
            return true;
        }
        n_win += 1;
        n_win <= MAX_WINDOWS
    });
    for (text, r) in texts {
        // Al bekend als (ongeveer even groot) Windows-element, bijv. een knop met deze tekst
        let same_name = els.iter().any(|e| {
            e.source == Source::Windows && overlap(r, e.rect) as f32 >= 0.6 * area(r) as f32 && similar(&e.name, &text)
        });
        if own(r) || same_name || covered(r, els, 0.6, 10, None) {
            continue;
        }
        els.push(UiElement { name: text.chars().take(60).collect(), kind: "text", rect: r, source: Source::Text });
    }
    let mut icons = 0;
    for b in blobs {
        let r = (origin.0 + b.0, origin.1 + b.1, b.2, b.3);
        if own(r)
            || covered(r, els, 0.5, i64::MAX, Some(Source::Text))
            || covered(r, els, 0.3, 12, None)
        {
            continue;
        }
        els.push(UiElement { name: String::new(), kind: "icon", rect: r, source: Source::Icon });
        icons += 1;
        if icons >= MAX_ICONS {
            break;
        }
    }
    els.truncate(MAX_ELEMENTS);
}

/// Woorden (kleine letters, alleen letters/cijfers, minstens 3 tekens en minstens één letter).
fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .map(|w| w.to_lowercase())
        .filter(|w| w.chars().count() >= 3 && w.chars().any(|c| c.is_alphabetic()))
        .collect()
}

/// Lijken de naam van een element en de gelezen tekst op elkaar? (OCR maakt soms kleine fouten.)
fn similar(name: &str, text: &str) -> bool {
    let squash = |s: &str| s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let (n, t) = (squash(name), squash(text));
    if n.is_empty() || t.is_empty() {
        return false;
    }
    words(text).iter().any(|w| n.contains(w.as_str()))
        || words(name).iter().any(|w| t.contains(w.as_str()))
        || n.chars().zip(t.chars()).take_while(|(a, b)| a == b).count() >= 4
}

/// Sommige programma's (bijv. Verkenner met tabbladen) melden ook elementen die niet te zien zijn.
/// Leest de OCR op die plek duidelijk iets anders dan de naam, dan is het element niet echt zichtbaar.
fn drop_stale(els: &mut Vec<UiElement>, texts: &[(String, Rect)]) {
    els.retain(|e| {
        if e.source != Source::Windows
            || e.name.is_empty()
            || !matches!(e.kind, "listitem" | "treeitem" | "dataitem" | "text" | "link" | "menuitem" | "tab" | "headeritem")
        {
            return true;
        }
        let inside: Vec<&String> = texts
            .iter()
            .filter(|(_, r)| {
                let (cx, cy) = (r.0 + r.2 / 2, r.1 + r.3 / 2);
                cx >= e.rect.0 && cy >= e.rect.1 && cx < e.rect.0 + e.rect.2 && cy < e.rect.1 + e.rect.3
            })
            .map(|(t, _)| t)
            .collect();
        inside.is_empty() || inside.iter().any(|t| similar(&e.name, t))
    });
}

/// Elementen waarvan de naam woorden uit de opdracht bevat, beste eerst (index, score).
/// Helpt het model in een lange lijst ("Cargo.toml in de Verkenner" -> tekst "Cargo.toml").
/// Woorden die mensen zeggen (Nederlands/Engels) -> namen die knoppen in Windows vaak hebben.
/// Kleinere modellen leggen dat verband zelf minder goed ("zoek icoon" -> "Search", "tandwiel" -> "Manage").
const SYNONYMS: &[(&[&str], &[&str])] = &[
    (&["zoek", "zoeken", "vergrootglas", "magnifying", "search", "find"], &["search", "find"]),
    (&["instellingen", "settings", "gear", "tandwiel", "cog", "manage"], &["settings", "manage", "preferences"]),
    (&["verstuur", "versturen", "stuur", "verzend", "verzenden", "send", "submit"], &["send", "submit"]),
    (&["sluit", "sluiten", "kruisje", "close"], &["close"]),
    (&["play", "afspelen", "uitvoeren", "run", "start", "starten"], &["run", "play", "start"]),
    (&["microfoon", "microphone", "dicteer", "dicteren", "dictation"], &["microphone", "voice", "dictation", "record"]),
    (&["terug", "back"], &["back"]),
    (&["vooruit", "forward"], &["forward"]),
    (&["vernieuw", "vernieuwen", "refresh", "reload"], &["refresh", "reload"]),
    (&["opslaan", "save"], &["save"]),
    (&["nieuw", "nieuwe", "toevoegen", "plus", "add", "new"], &["new", "add"]),
    (&["verwijder", "verwijderen", "prullenbak", "delete", "trash"], &["delete", "remove", "trash"]),
    (&["bestanden", "verkenner", "explorer", "files"], &["explorer", "files"]),
    (&["minimaliseer", "minimaliseren", "minimize"], &["minimize"]),
    (&["maximaliseer", "maximaliseren", "maximize"], &["maximize", "restore"]),
    (&["volume", "luidspreker", "speaker", "geluid", "sound"], &["volume", "speakers", "sound"]),
    (&["meer", "opties", "puntjes", "dots", "more", "options"], &["more", "options", "actions"]),
    (&["annuleer", "annuleren", "cancel"], &["cancel"]),
    (&["kopieer", "kopiëren", "copy"], &["copy"]),
    (&["plak", "plakken", "paste"], &["paste"]),
    (&["bijlage", "paperclip", "attach"], &["attach"]),
    (&["extensies", "extensions"], &["extensions"]),
];

pub fn name_matches(els: &[UiElement], instruction: &str, max: usize) -> Vec<usize> {
    let squash = |s: &str| s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let ws = words(instruction);
    // Synoniemen tellen mee alsof ze een woord van 4 letters zijn (dus net genoeg voor een hint).
    let mut extra: Vec<String> = Vec::new();
    for (said, names) in SYNONYMS {
        if ws.iter().any(|w| said.contains(&w.as_str())) {
            for n in names.iter().map(|n| n.to_string()) {
                if !ws.contains(&n) && !extra.contains(&n) {
                    extra.push(n);
                }
            }
        }
    }
    let mut scored: Vec<(usize, usize)> = els
        .iter()
        .enumerate()
        .filter(|(_, e)| !e.name.is_empty())
        .map(|(i, e)| {
            let n = squash(&e.name);
            // Langere woorden tellen zwaarder ("cargotoml" meer dan "het")
            let own: usize = ws.iter().filter(|w| n.contains(w.as_str())).map(|w| w.chars().count().pow(2)).sum();
            let syn: usize = extra.iter().filter(|w| n.contains(w.as_str())).map(|w| w.chars().count().pow(2).max(16)).sum();
            (i, own + syn)
        })
        .filter(|(_, s)| *s >= 16)
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1));
    scored.into_iter().take(max).map(|(i, _)| i).collect()
}

/// Korte beschrijving voor de lijst die het model krijgt.
pub fn describe(e: &UiElement) -> String {
    match e.source {
        Source::Icon => "icon (no name)".to_string(),
        Source::Text => format!("text \"{}\"", e.name),
        Source::Windows => format!("{} \"{}\"", e.kind, e.name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_elements() {
        assert!(similar("Cargo.toml", "Cargo.toml"));
        assert!(similar("SpeechControl.exe", "SpeechContro1.exe"));
        assert!(!similar("0 signal-2026-04-13-133843_002.mp4", "src"));
        assert!(!similar("0 signal-2026-04-13-133843_002.mp4", "24-12-2026 23:30"));
        let mk = |name: &str, y| UiElement { name: name.into(), kind: "listitem", rect: (0, y, 400, 20), source: Source::Windows };
        let mut els = vec![mk("Cargo.toml", 0), mk("0 signal-2026.mp4", 40), mk("icon only", 80)];
        let texts = vec![("Cargo.toml".to_string(), (10, 2, 60, 14)), ("src".to_string(), (10, 42, 20, 14))];
        drop_stale(&mut els, &texts);
        let names: Vec<_> = els.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Cargo.toml", "icon only"]);
    }

    #[test]
    fn synonym_hints() {
        let mk = |name: &str| UiElement { name: name.into(), kind: "button", rect: (0, 0, 20, 20), source: Source::Windows };
        let els = vec![mk("Manage"), mk("Search (Ctrl+Shift+F)"), mk("Run Code (Ctrl+Alt+N)"), mk("Send message"), mk("Terminal")];
        let names = |q: &str| name_matches(&els, q, 8).into_iter().map(|i| els[i].name.clone()).collect::<Vec<_>>();
        assert_eq!(names("het tandwiel icoon linksonder"), ["Manage"]);
        assert_eq!(names("het zoek icoon (vergrootglas)"), ["Search (Ctrl+Shift+F)"]);
        assert_eq!(names("the play button"), ["Run Code (Ctrl+Alt+N)"]);
        assert_eq!(names("de verstuur knop"), ["Send message"]);
        assert!(names("de blauwe knop").is_empty());
    }

    #[test]
    fn coverage_rules() {
        let button = UiElement { name: "Send".into(), kind: "button", rect: (100, 100, 60, 24), source: Source::Windows };
        let els = vec![button];
        // Tekst "Send" binnen de knop: gedekt
        assert!(covered((110, 104, 40, 16), &els, 0.6, 6, None));
        // Tekst ergens anders: niet gedekt
        assert!(!covered((300, 104, 40, 16), &els, 0.6, 6, None));
        // Klein stukje binnen een enorm element (document): niet gedekt
        let doc = UiElement { name: String::new(), kind: "document", rect: (0, 0, 1000, 800), source: Source::Windows };
        assert!(!covered((50, 50, 16, 16), &[doc], 0.3, 12, None));
        // Iconen gebruiken i64::MAX als ratio; dat mag niet overlopen bij overlap.
        let label = UiElement { name: "label".into(), kind: "text", rect: (100, 100, 40, 16), source: Source::Text };
        assert!(covered((110, 104, 20, 8), &[label], 0.5, i64::MAX, Some(Source::Text)));
    }

    #[test]
    fn merged_element_cap_is_global_and_fair() {
        let element = |monitor| UiElement {
            name: format!("element {monitor}"),
            kind: "button",
            rect: (monitor, 0, 10, 10),
            source: Source::Windows,
        };
        let groups = (0..3)
            .map(|monitor| (0..MAX_ELEMENTS).map(|_| element(monitor)).collect::<Vec<_>>())
            .collect();
        let merged = merge_monitor_elements(groups);
        assert_eq!(merged.len(), 519, "three monitors share the global budget");
        for monitor in 0..3 {
            assert_eq!(merged.iter().filter(|e| e.rect.0 == monitor).count(), 173);
        }
    }

    /// Detecteert op het echte scherm (klikt niets) en bewaart een plaatje met vakken in $SPRAAK_TEST_DIR.
    #[test]
    #[ignore]
    fn detect_real_screen() {
        win::set_dpi_aware();
        let (cx, cy) = win::cursor_pos();
        let m = xcap::Monitor::from_point(cx, cy).unwrap();
        let img = m.capture_image().unwrap();
        let origin = (m.x().unwrap(), m.y().unwrap());
        let screen = (origin.0, origin.1, img.width() as i32, img.height() as i32);
        let _ = uia::elements(&uia::candidate_windows(screen), screen);
        let t = std::time::Instant::now();
        let base = uia::elements(&uia::candidate_windows(screen), screen).unwrap();
        let t_uia = t.elapsed();
        let t2 = std::time::Instant::now();
        let texts = ocr::recognize(&img).unwrap();
        let t_ocr = t2.elapsed();
        let t3 = std::time::Instant::now();
        let blobs = vision::find_blobs(&img, 10, 72, 40.0);
        let t_blob = t3.elapsed();
        let all = screen_elements(&img, origin, true);
        let count = |s: Source| all.iter().filter(|e| e.source == s).count();
        println!(
            "uia {} in {t_uia:?}; ocr {} pieces in {t_ocr:?}; blobs {} in {t_blob:?}",
            base.len(),
            texts.len(),
            blobs.len()
        );
        println!(
            "merged: {} windows, {} text, {} icons",
            count(Source::Windows),
            count(Source::Text),
            count(Source::Icon)
        );
        let q = std::env::var("SPRAAK_FIND").unwrap_or_default().to_lowercase();
        for (i, e) in all.iter().enumerate() {
            if !q.is_empty() && (e.name.to_lowercase().contains(&q) || e.rect.0 - origin.0 < 50) {
                println!("  #{} {} {:?} {:?}", i + 1, e.kind, e.name, e.rect);
            }
        }
        let mut marked = img.clone();
        for (i, e) in all.iter().enumerate() {
            let r = e.rect;
            vision::draw_box_ex(&mut marked, r.0 - origin.0, r.1 - origin.1, r.2, r.3, i + 1, vision::source_color(e.source), 2, 2);
        }
        let dir = std::env::var("SPRAAK_TEST_DIR").unwrap();
        marked.save(format!("{dir}/detect.png")).unwrap();
    }
}
