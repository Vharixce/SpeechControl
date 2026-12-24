//! Voorlezen (tekst naar spraak): Windows-stemmen, Mistral of OpenAI.

use crate::config::{Config, TtsProvider};
use crate::engine::Shared;
use crate::{api, win};
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub enum SpeechCmd {
    Speak(String),
    Stop,
}

static GENERATION: AtomicU64 = AtomicU64::new(0);

pub fn start(shared: Arc<Shared>) -> Sender<SpeechCmd> {
    let (tx, rx) = unbounded();
    std::thread::spawn(move || speech_thread(shared, rx));
    tx
}

fn speech_thread(shared: Arc<Shared>, rx: Receiver<SpeechCmd>) {
    let mut tts = match tts::Tts::default() {
        Ok(t) => Some(t),
        Err(e) => {
            shared.log(format!("Windows speech not available: {e}"));
            None
        }
    };
    if let Some(t) = &tts {
        if let Ok(voices) = t.voices() {
            let names = voices.iter().map(|v| format!("{} ({})", v.name(), v.language())).collect();
            *shared.windows_voices.lock().unwrap() = names;
        }
    }
    let mut win_speaking = false;
    loop {
        match rx.recv_timeout(Duration::from_millis(150)) {
            Ok(SpeechCmd::Stop) => {
                GENERATION.fetch_add(1, Ordering::SeqCst);
                win::stop_sound();
                if let Some(t) = tts.as_mut() {
                    let _ = t.stop();
                }
                shared.api_speaking.store(false, Ordering::SeqCst);
            }
            Ok(SpeechCmd::Speak(text)) => {
                let gen_now = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
                win::stop_sound();
                if let Some(t) = tts.as_mut() {
                    let _ = t.stop();
                }
                let cfg = shared.cfg.read().unwrap().clone();
                match cfg.tts_provider {
                    TtsProvider::Windows => match tts.as_mut() {
                        Some(t) => {
                            if let Err(e) = speak_windows(t, &cfg, &text) {
                                shared.log(format!("Reading aloud failed: {e}"));
                            }
                        }
                        None => shared.log("Windows speech is not available on this PC".into()),
                    },
                    _ => {
                        let sh = shared.clone();
                        std::thread::spawn(move || speak_api(sh, cfg, text, gen_now));
                    }
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(_) => return,
        }
        let now = tts.as_ref().and_then(|t| t.is_speaking().ok()).unwrap_or(false);
        if now != win_speaking {
            win_speaking = now;
            shared.win_speaking.store(now, Ordering::SeqCst);
            shared.repaint();
        }
    }
}

fn speak_windows(t: &mut tts::Tts, cfg: &Config, text: &str) -> Result<(), String> {
    if let Ok(voices) = t.voices() {
        let chosen = if cfg.windows_voice.is_empty() {
            // Geen stem gekozen: neem een stem die bij de ingestelde taal past
            let lang = cfg.language.trim().to_lowercase();
            voices.iter().find(|v| !lang.is_empty() && v.language().to_string().to_lowercase().starts_with(&lang))
        } else {
            voices.iter().find(|v| format!("{} ({})", v.name(), v.language()) == cfg.windows_voice)
        };
        if let Some(v) = chosen {
            let _ = t.set_voice(v);
        }
    }
    let rate = (t.normal_rate() * cfg.tts_rate).clamp(t.min_rate(), t.max_rate());
    let _ = t.set_rate(rate);
    t.speak(text, true).map_err(|e| e.to_string())?;
    Ok(())
}

/// Splits lange tekst op zinsgrenzen in stukken van maximaal `max` tekens.
fn chunks(text: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut sentence = String::new();
    for c in text.chars() {
        sentence.push(c);
        if matches!(c, '.' | '!' | '?' | '\n') {
            if cur.len() + sentence.len() > max && !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            cur.push_str(&sentence);
            sentence.clear();
        }
    }
    if cur.len() + sentence.len() > max && !cur.is_empty() {
        out.push(std::mem::take(&mut cur));
    }
    cur.push_str(&sentence);
    out.push(cur);
    // Te lange "zinnen" (zonder punten) hard opknippen op spaties
    out.into_iter()
        .flat_map(|s| {
            if s.len() <= max {
                return vec![s];
            }
            let mut parts = Vec::new();
            let mut p = String::new();
            for w in s.split_inclusive(' ') {
                if p.len() + w.len() > max && !p.is_empty() {
                    parts.push(std::mem::take(&mut p));
                }
                p.push_str(w);
            }
            parts.push(p);
            parts
        })
        .filter(|s| !s.trim().is_empty())
        .collect()
}

fn speak_api(shared: Arc<Shared>, cfg: Config, text: String, generation: u64) {
    let max = if cfg.tts_provider == TtsProvider::Mistral { 1200 } else { 3000 };
    let parts = chunks(&text, max);
    let (tx, rx) = unbounded::<Vec<u8>>();
    // Ophalen loopt vooruit op het afspelen, zodat er weinig pauze tussen stukken zit.
    let sh = shared.clone();
    std::thread::spawn(move || {
        for p in parts {
            if GENERATION.load(Ordering::SeqCst) != generation {
                return;
            }
            let r = match cfg.tts_provider {
                TtsProvider::Mistral => api::mistral_speech(&cfg, p.trim()),
                _ => api::openai_speech(&cfg, p.trim()),
            };
            match r {
                Ok(wav) => {
                    if tx.send(win::fix_wav_header(wav)).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    sh.log(format!("Reading aloud failed: {e}"));
                    return;
                }
            }
        }
    });
    shared.api_speaking.store(true, Ordering::SeqCst);
    shared.repaint();
    for wav in rx {
        if GENERATION.load(Ordering::SeqCst) != generation {
            break;
        }
        win::play_wav_sync(&wav);
    }
    if GENERATION.load(Ordering::SeqCst) == generation {
        shared.api_speaking.store(false, Ordering::SeqCst);
        shared.repaint();
    }
}
