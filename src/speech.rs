//! Voorlezen (tekst naar spraak): Windows-stemmen of Mistral.
//!
//! Twee soorten: `Speak` (tekst voorlezen op verzoek, onderbreekt alles) en `Say` (de AI praat
//! tijdens het werken). `Say` gaat in een korte wachtrij: van gedachten blijft alleen de nieuwste
//! staan, zodat de stem nooit achterloopt op wat er op het scherm gebeurt.

use crate::config::{Config, TtsProvider};
use crate::engine::Shared;
use crate::{api, win};
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Gedachte tijdens het werken: mag vervallen als er iets nieuwers is.
    Thought,
    /// Vraag, probleem of resultaat: wordt altijd uitgesproken.
    Important,
}

pub enum SpeechCmd {
    Speak(String),
    /// De AI zegt iets. `done` wordt gesloten zodra het uitgesproken (of vervallen) is.
    Say { text: String, kind: Kind, done: Option<Sender<()>> },
    Stop,
}

/// Een gedachte die zo lang moest wachten is niet meer actueel.
const THOUGHT_MAX_AGE: Duration = Duration::from_secs(8);
/// Zo lang wacht de AI hooguit tot jij uitgepraat bent.
const POLITE_MAX: Duration = Duration::from_secs(10);

static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Verandert wanneer de gebruiker spraak stopt of een nieuwe voorleesactie die onderbreekt.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::SeqCst)
}

type WavReceiver = Receiver<Result<Vec<u8>, String>>;

struct Item {
    text: String,
    kind: Kind,
    /// Alleen om gesloten te worden als het item klaar is.
    done: Option<Sender<()>>,
    /// Audio die al opgehaald wordt (Mistral).
    wav: Option<WavReceiver>,
    at: Instant,
}

/// Wat er nu klinkt.
enum Now {
    Idle,
    Windows { _done: Option<Sender<()>> },
    Api { finished: Receiver<Result<(), String>>, done: Option<Sender<()>> },
}

pub fn start(shared: Arc<Shared>) -> Sender<SpeechCmd> {
    let (tx, rx) = unbounded();
    std::thread::spawn(move || speech_thread(shared, rx));
    tx
}

/// Zet een nieuw item in de wachtrij en laat vervallen wat daardoor niet meer actueel is.
fn enqueue(queue: &mut VecDeque<Item>, item: Item) {
    queue.retain(|q| q.kind != Kind::Thought);
    queue.push_back(item);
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
    let mut queue: VecDeque<Item> = VecDeque::new();
    let mut now = Now::Idle;
    let mut win_speaking = false;
    loop {
        let idle = queue.is_empty() && matches!(now, Now::Idle) && !win_speaking;
        match rx.recv_timeout(Duration::from_millis(if idle { 150 } else { 30 })) {
            Ok(SpeechCmd::Stop) => {
                silence(&shared, tts.as_mut());
                queue.clear();
                now = Now::Idle;
            }
            Ok(SpeechCmd::Speak(text)) => {
                let gen_now = silence(&shared, tts.as_mut());
                queue.clear();
                now = Now::Idle;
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
                    TtsProvider::Mistral => {
                        shared.api_speaking.store(true, Ordering::SeqCst);
                        let sh = shared.clone();
                        std::thread::spawn(move || speak_api(sh, cfg, text, gen_now));
                    }
                }
            }
            Ok(SpeechCmd::Say { text, kind, done }) => {
                let cfg = shared.cfg.read().unwrap().clone();
                // Alvast ophalen, dan is er zo min mogelijk stilte als het aan de beurt is
                let wav = (cfg.tts_provider == TtsProvider::Mistral).then(|| spawn_fetch(cfg.clone(), text.clone()));
                enqueue(&mut queue, Item { text, kind, done, wav, at: Instant::now() });
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(_) => return,
        }

        // Windows-stem bezig?
        let speaking = tts.as_ref().and_then(|t| t.is_speaking().ok()).unwrap_or(false);
        if speaking != win_speaking {
            win_speaking = speaking;
            shared.win_speaking.store(speaking, Ordering::SeqCst);
            shared.set_voice(speaking);
            shared.repaint();
        }

        // Is het huidige item klaar?
        let mut failed = None;
        match &mut now {
            Now::Idle => {}
            Now::Windows { .. } => {
                if !speaking {
                    now = Now::Idle;
                }
            }
            Now::Api { finished, done } => match finished.try_recv() {
                Ok(Ok(())) => now = Now::Idle,
                Ok(Err(e)) => {
                    failed = Some((e, done.take()));
                    now = Now::Idle;
                }
                Err(crossbeam_channel::TryRecvError::Empty) => {}
                Err(_) => now = Now::Idle,
            },
        }
        if let Some((e, done)) = failed {
            mistral_failed(&shared, e, done);
        }

        // Volgende item starten
        if !matches!(now, Now::Idle) || speaking || shared.api_speaking.load(Ordering::SeqCst) {
            continue;
        }
        while queue.front().is_some_and(|i| i.kind == Kind::Thought && i.at.elapsed() > THOUGHT_MAX_AGE) {
            queue.pop_front();
        }
        let Some(front) = queue.front() else { continue };
        // Netjes wachten tot jij uitgepraat bent
        if shared.user_is_talking() && front.at.elapsed() < POLITE_MAX {
            continue;
        }
        let Some(item) = queue.pop_front() else { continue };
        let Item { text, done, wav, .. } = item;
        let cfg = shared.cfg.read().unwrap().clone();
        // Kies opnieuw bij afspelen: een wachtrij die onder een andere provider is
        // opgebouwd mag nooit de inmiddels gekozen stem omzeilen.
        let wav = select_wav(cfg.tts_provider, wav, || spawn_fetch(cfg.clone(), text.clone()));
        match wav {
            Some(wav) => {
                let (tx, finished) = bounded(1);
                let (sh, generation) = (shared.clone(), GENERATION.load(Ordering::SeqCst));
                std::thread::spawn(move || {
                    let r = match wav.recv_timeout(Duration::from_secs(12)) {
                        Ok(Ok(wav)) => {
                            play(&sh, &wav, generation);
                            Ok(())
                        }
                        Ok(Err(e)) => Err(e),
                        Err(_) => Err("no answer in time".to_string()),
                    };
                    let _ = tx.send(r);
                });
                now = Now::Api { finished, done };
            }
            None => {
                if let Some(t) = tts.as_mut() {
                    match speak_windows(t, &cfg, &text) {
                        Ok(()) => now = Now::Windows { _done: done },
                        Err(e) => shared.log(format!("Voice failed: {e}")),
                    }
                }
            }
        }
    }
}

/// Een Mistral-fout mag nooit stilletjes een Windows-stem starten. Door `done` te laten
/// vallen wordt een wachtende agent- of chatvraag juist wél verder geholpen.
fn mistral_failed(shared: &Shared, error: String, done: Option<Sender<()>>) {
    shared.log(format!("Mistral voice failed: {error}"));
    drop(done);
}

/// Stop alles wat nu klinkt; geeft de nieuwe generatie terug.
fn silence(shared: &Shared, tts: Option<&mut tts::Tts>) -> u64 {
    let g = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    win::stop_sound();
    if let Some(t) = tts {
        let _ = t.stop();
    }
    shared.api_speaking.store(false, Ordering::SeqCst);
    shared.set_voice(false);
    g
}

/// Speel een stuk af en houd bij dat de stem klinkt (dan luistert de microfoon niet mee).
fn play(shared: &Shared, wav: &[u8], generation: u64) {
    if GENERATION.load(Ordering::SeqCst) != generation {
        return;
    }
    // Tests: alles echt, maar zonder geluid
    #[cfg(test)]
    let wav = &{
        let mut w = wav.to_vec();
        w.iter_mut().skip(44).for_each(|b| *b = 0);
        w
    }[..];
    shared.set_voice(true);
    win::play_wav_sync(wav);
    if GENERATION.load(Ordering::SeqCst) == generation {
        shared.set_voice(false);
    }
}

fn spawn_fetch(cfg: Config, text: String) -> WavReceiver {
    let (tx, rx) = bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send(fetch(&cfg, &text));
    });
    rx
}

fn select_wav(provider: TtsProvider, prefetched: Option<WavReceiver>, fetch: impl FnOnce() -> WavReceiver) -> Option<WavReceiver> {
    match provider {
        TtsProvider::Windows => None,
        TtsProvider::Mistral => Some(prefetched.unwrap_or_else(fetch)),
    }
}

fn fetch(cfg: &Config, text: &str) -> Result<Vec<u8>, String> {
    api::mistral_speech(cfg, text.trim()).map(win::fix_wav_header)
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
    let max = 1200;
    let parts = chunks(&text, max);
    let (tx, rx) = unbounded::<Vec<u8>>();
    // Ophalen loopt vooruit op het afspelen, zodat er weinig pauze tussen stukken zit.
    let sh = shared.clone();
    std::thread::spawn(move || {
        for p in parts {
            if GENERATION.load(Ordering::SeqCst) != generation {
                return;
            }
            match fetch(&cfg, &p) {
                Ok(wav) => {
                    if tx.send(wav).is_err() {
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
    shared.repaint();
    for wav in rx {
        if GENERATION.load(Ordering::SeqCst) != generation {
            break;
        }
        play(&shared, &wav, generation);
    }
    if GENERATION.load(Ordering::SeqCst) == generation {
        shared.api_speaking.store(false, Ordering::SeqCst);
        shared.repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(text: &str, kind: Kind) -> Item {
        Item { text: text.into(), kind, done: None, wav: None, at: Instant::now() }
    }

    #[test]
    fn only_newest_thought_waits() {
        let mut q = VecDeque::new();
        for (t, k) in [
            ("oude gedachte", Kind::Thought),
            ("nieuwe gedachte", Kind::Thought),
            ("niet gevonden", Kind::Important),
            ("vraag", Kind::Important),
            ("laatste gedachte", Kind::Thought),
        ] {
            enqueue(&mut q, item(t, k));
        }
        let left: Vec<_> = q.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(left, ["niet gevonden", "vraag", "laatste gedachte"]);
    }

    #[test]
    fn provider_switch_never_uses_stale_audio() {
        let called = std::cell::Cell::new(false);
        let (_tx, rx) = bounded(1);
        let selected = select_wav(TtsProvider::Mistral, None, || {
            called.set(true);
            rx
        });
        assert!(selected.is_some(), "Mistral must fetch audio missing from an old Windows queue item");
        assert!(called.get());

        let (_tx, rx) = bounded(1);
        let selected = select_wav(TtsProvider::Mistral, Some(rx), || panic!("prefetched Mistral audio must be reused"));
        assert!(selected.is_some());

        let (_tx, rx) = bounded(1);
        let selected = select_wav(TtsProvider::Windows, Some(rx), || panic!("Windows must not fetch Mistral audio"));
        assert!(selected.is_none(), "only the Windows provider may enter the Windows playback branch");
    }

    #[test]
    fn mistral_failure_does_not_use_windows_and_releases_waiters() {
        let shared = Shared::default();
        let (done_tx, done_rx) = bounded(1);
        mistral_failed(&shared, "test error".into(), Some(done_tx));
        assert!(done_rx.recv().is_err(), "dropping done must release the waiting agent or chat");
        let logs = shared.log.lock().unwrap();
        assert!(logs.iter().any(|line| line.contains("Mistral voice failed: test error")));
        assert!(!logs.iter().any(|line| line.contains("using the Windows voice")));
    }
}
