//! Geschiedenis van alle screenshots (AI-klik, agent, plaatje zoeken).
//! Opslaan op schijf is optioneel; staat het uit, dan blijft alles alleen in het geheugen
//! en is het weg zodra het programma sluit.

use crate::{config, vision, win};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use xcap::image::RgbaImage;

#[derive(Clone)]
pub enum ImgSrc {
    Mem(Arc<Vec<u8>>),
    File(PathBuf),
}

#[derive(Clone)]
pub struct Image {
    pub label: String,
    pub src: ImgSrc,
}

#[derive(Clone)]
pub struct Entry {
    pub id: u64,
    pub when: String,
    pub title: String,
    pub detail: String,
    pub result: String,
    pub images: Vec<Image>,
    pub dir: Option<PathBuf>,
}

const MAX_ENTRIES: usize = 150;
static ENTRIES: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// Wordt opgehoogd bij elke wijziging, zodat het venster weet dat het moet verversen.
pub static VERSION: AtomicU64 = AtomicU64::new(0);

pub fn history_dir() -> PathBuf {
    config::app_dir().join("screenshots")
}

fn bump() {
    VERSION.fetch_add(1, Ordering::SeqCst);
}

fn write_info(e: &Entry) {
    if let Some(d) = &e.dir {
        let txt = format!("when: {}\ntitle: {}\ndetail: {}\nresult: {}\n", e.when, e.title, e.detail, e.result.replace('\n', " "));
        let _ = std::fs::write(d.join("info.txt"), txt);
    }
}

/// Begin een nieuw item. `save` = permanent op schijf opslaan.
pub fn start(title: &str, detail: &str, save: bool) -> u64 {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let (when, file_stamp) = win::local_stamp();
    let dir = if save {
        let d = history_dir().join(format!("{file_stamp}_{id:04}"));
        std::fs::create_dir_all(&d).ok().map(|_| d)
    } else {
        None
    };
    let e = Entry { id, when, title: title.into(), detail: detail.into(), result: "…".into(), images: vec![], dir };
    write_info(&e);
    let mut list = ENTRIES.lock().unwrap();
    list.push_front(e);
    list.truncate(MAX_ENTRIES);
    drop(list);
    bump();
    id
}

/// Verkleinen, JPEG maken en wegschrijven gebeurt op een achtergrondthread (op volgorde),
/// zodat een AI-klik of agentstap daar niet op hoeft te wachten.
enum Job {
    Image(u64, String, RgbaImage),
    Finish(u64, String),
}

fn worker() -> &'static std::sync::mpsc::Sender<Job> {
    static TX: std::sync::OnceLock<std::sync::mpsc::Sender<Job>> = std::sync::OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        std::thread::spawn(move || {
            for job in rx {
                match job {
                    Job::Image(id, label, img) => store_image(id, &label, &img),
                    Job::Finish(id, result) => store_finish(id, &result),
                }
            }
        });
        tx
    })
}

pub fn add_image(id: u64, label: &str, img: &RgbaImage) {
    if worker().send(Job::Image(id, label.into(), img.clone())).is_err() {
        store_image(id, label, img);
    }
}

fn store_image(id: u64, label: &str, img: &RgbaImage) {
    if !ENTRIES.lock().unwrap().iter().any(|e| e.id == id) {
        return;
    }
    let (small, _) = vision::scaled(img, 1600);
    let bytes = vision::jpeg(&small, 80);
    let mut list = ENTRIES.lock().unwrap();
    let Some(e) = list.iter_mut().find(|e| e.id == id) else { return };
    let src = match &e.dir {
        Some(d) => {
            let safe: String = label
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .take(40)
                .collect();
            let path = d.join(format!("{:02}_{safe}.jpg", e.images.len() + 1));
            match std::fs::write(&path, &bytes) {
                Ok(()) => ImgSrc::File(path),
                Err(_) => ImgSrc::Mem(Arc::new(bytes)),
            }
        }
        None => ImgSrc::Mem(Arc::new(bytes)),
    };
    e.images.push(Image { label: label.into(), src });
    drop(list);
    bump();
}

pub fn finish(id: u64, result: &str) {
    if worker().send(Job::Finish(id, result.into())).is_err() {
        store_finish(id, result);
    }
}

fn store_finish(id: u64, result: &str) {
    let mut list = ENTRIES.lock().unwrap();
    if let Some(e) = list.iter_mut().find(|e| e.id == id) {
        e.result = result.into();
        write_info(e);
    }
    drop(list);
    bump();
}

pub fn snapshot() -> Vec<Entry> {
    ENTRIES.lock().unwrap().iter().cloned().collect()
}

/// Laad eerder opgeslagen items van schijf (bij het opstarten).
pub fn load_saved() {
    let Ok(rd) = std::fs::read_dir(history_dir()) else { return };
    let mut dirs: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    dirs.reverse();
    let mut list = ENTRIES.lock().unwrap();
    for d in dirs.into_iter().take(MAX_ENTRIES) {
        let info = std::fs::read_to_string(d.join("info.txt")).unwrap_or_default();
        let get = |k: &str| {
            info.lines().find_map(|l| l.strip_prefix(&format!("{k}: ")).map(String::from)).unwrap_or_default()
        };
        let mut imgs: Vec<PathBuf> = std::fs::read_dir(&d)
            .map(|r| r.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jpg")).collect())
            .unwrap_or_default();
        imgs.sort();
        let images = imgs
            .into_iter()
            .map(|p| {
                let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                let label = stem.get(3..).unwrap_or(&stem).replace('_', " ");
                Image { label, src: ImgSrc::File(p) }
            })
            .collect();
        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        list.push_back(Entry {
            id,
            when: get("when"),
            title: get("title"),
            detail: get("detail"),
            result: get("result"),
            images,
            dir: Some(d),
        });
    }
    drop(list);
    bump();
}

/// Verwijder alle opgeslagen screenshots van schijf (en uit de lijst).
pub fn delete_saved() -> Result<(), String> {
    let d = history_dir();
    if d.exists() {
        std::fs::remove_dir_all(&d).map_err(|e| e.to_string())?;
    }
    ENTRIES.lock().unwrap().retain(|e| e.dir.is_none());
    bump();
    Ok(())
}

/// Wis alles (ook wat alleen in het geheugen staat).
pub fn clear_memory() {
    ENTRIES.lock().unwrap().retain(|e| e.dir.is_some());
    bump();
}
