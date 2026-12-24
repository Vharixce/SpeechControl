//! De "motor" achter de knop: opnemen, transcriberen, tekst invoegen en commando's uitvoeren.
//! Draait in achtergrond-threads, zodat alles ook werkt als het venster geminimaliseerd is.

use crate::audio::{self, Recorder, SAMPLE_RATE};
use crate::commands::{self, Piece};
use crate::config::{Config, Mode};
use crate::realtime::{self, RtAudio};
use crate::speech::{self, SpeechCmd};
use crate::{agent, api, config, input, win};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

pub enum Cmd {
    Toggle,
    Stop,
    Cancel,
    /// Dicteer-sneltoets ingedrukt (true) of losgelaten (false).
    HotkeyDictate(bool),
    /// Voorlees-sneltoets: lees de geselecteerde tekst voor.
    HotkeyRead,
    Speak(String),
    StopSpeaking,
    /// Voer een spraakcommando uit (na 3 seconden, zodat je naar het juiste venster kunt).
    TestCommand(usize),
    /// Agent-sneltoets ingedrukt / losgelaten: opname waarvan de tekst een agent-taak is.
    HotkeyAgent(bool),
    /// Start de agent met een getypte taak (na 3 seconden).
    RunAgent(String),
    /// Test een AI-klik (na 3 seconden).
    AiClickTest(String),
    StopAgent,
}

#[derive(Default)]
pub struct Shared {
    pub cfg: RwLock<Config>,
    pub recording: AtomicBool,
    pub rec_started: Mutex<Option<Instant>>,
    pub pending: AtomicUsize,
    pub win_speaking: AtomicBool,
    pub api_speaking: AtomicBool,
    pub level: AtomicU32,
    pub last_text: Mutex<String>,
    pub log: Mutex<VecDeque<String>>,
    pub status: Mutex<String>,
    pub windows_voices: Mutex<Vec<String>>,
    pub ctx: OnceLock<eframe::egui::Context>,
}

impl Shared {
    pub fn log(&self, msg: String) {
        let line = format!("{}  {}", win::local_time(), msg);
        append_log_file(&line);
        {
            let mut l = self.log.lock().unwrap();
            l.push_back(line);
            while l.len() > 400 {
                l.pop_front();
            }
        }
        *self.status.lock().unwrap() = msg;
        self.repaint();
    }

    pub fn repaint(&self) {
        if let Some(c) = self.ctx.get() {
            c.request_repaint();
        }
    }

    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    pub fn speaking(&self) -> bool {
        self.win_speaking.load(Ordering::Relaxed) || self.api_speaking.load(Ordering::Relaxed)
    }
}

/// Logboek ook naar %APPDATA%\\SpeechControl\\log.txt (handig bij problemen).
fn append_log_file(line: &str) {
    use std::io::Write;
    static FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);
    let mut f = FILE.lock().unwrap();
    if f.is_none() {
        let path = config::app_dir().join("log.txt");
        // Begin opnieuw als het bestand groter dan 2 MB is
        let big = std::fs::metadata(&path).map(|m| m.len() > 2_000_000).unwrap_or(false);
        *f = std::fs::OpenOptions::new().create(true).append(!big).write(true).truncate(big).open(path).ok();
    }
    if let Some(file) = f.as_mut() {
        let _ = writeln!(file, "{line}");
    }
}

enum OutKind {
    Wav(Vec<u8>),
    Text(String),
}

struct OutJob {
    session: u64,
    kind: OutKind,
    /// Tekst is een agent-taak in plaats van dicteren.
    agent: bool,
}

const FRAME: usize = (SAMPLE_RATE as usize * 30) / 1000; // 30 ms

struct Session {
    id: u64,
    agent: bool,
    rec: Recorder,
    mode: Mode,
    frame_buf: Vec<f32>,
    all: Vec<f32>,
    seg: Vec<f32>,
    seg_voice_frames: usize,
    silence_ms: u32,
    had_voice: bool,
    last_voice: Instant,
    rt_tx: Option<Sender<RtAudio>>,
    rt_buf: Vec<f32>,
}

pub fn start(shared: Arc<Shared>) -> Sender<Cmd> {
    let (tx, rx) = unbounded::<Cmd>();
    let (out_tx, out_rx) = unbounded::<OutJob>();
    let speech_tx = speech::start(shared.clone());
    {
        let (sh, cmd_tx) = (shared.clone(), tx.clone());
        std::thread::spawn(move || output_worker(sh, out_rx, cmd_tx));
    }
    {
        let sh = shared.clone();
        let cmd_tx = tx.clone();
        std::thread::spawn(move || engine_thread(sh, rx, cmd_tx, out_tx, speech_tx));
    }
    tx
}

fn engine_thread(
    shared: Arc<Shared>,
    rx: Receiver<Cmd>,
    cmd_tx: Sender<Cmd>,
    out_tx: Sender<OutJob>,
    speech_tx: Sender<SpeechCmd>,
) {
    let mut session: Option<Session> = None;
    let mut next_id = 1u64;
    loop {
        let cmd = match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(c) => Some(c),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let cfg = shared.cfg.read().unwrap().clone();
        match cmd {
            Some(Cmd::Toggle) => {
                if session.is_some() {
                    stop_session(&shared, &cfg, session.take(), &out_tx, true);
                } else {
                    session = begin(&shared, &cfg, &mut next_id, &out_tx, &cmd_tx, false);
                }
            }
            Some(Cmd::HotkeyDictate(pressed)) => {
                if cfg.push_to_talk {
                    if pressed && session.is_none() {
                        session = begin(&shared, &cfg, &mut next_id, &out_tx, &cmd_tx, false);
                    } else if !pressed && session.is_some() {
                        stop_session(&shared, &cfg, session.take(), &out_tx, true);
                    }
                } else if pressed {
                    if session.is_some() {
                        stop_session(&shared, &cfg, session.take(), &out_tx, true);
                    } else {
                        session = begin(&shared, &cfg, &mut next_id, &out_tx, &cmd_tx, false);
                    }
                }
            }
            Some(Cmd::Stop) => {
                if session.is_some() {
                    stop_session(&shared, &cfg, session.take(), &out_tx, true);
                }
            }
            Some(Cmd::Cancel) => {
                if session.is_some() {
                    stop_session(&shared, &cfg, session.take(), &out_tx, false);
                    shared.log("Recording cancelled".into());
                }
            }
            Some(Cmd::HotkeyRead) => {
                if shared.speaking() {
                    let _ = speech_tx.send(SpeechCmd::Stop);
                } else {
                    let (sh, stx) = (shared.clone(), speech_tx.clone());
                    std::thread::spawn(move || match input::copy_selection() {
                        Ok(t) if !t.trim().is_empty() => {
                            let _ = stx.send(SpeechCmd::Speak(t));
                        }
                        Ok(_) => sh.log("No text selected to read aloud".into()),
                        Err(e) => sh.log(format!("Copy failed: {e}")),
                    });
                }
            }
            Some(Cmd::Speak(t)) => {
                let _ = speech_tx.send(SpeechCmd::Speak(t));
            }
            Some(Cmd::StopSpeaking) => {
                let _ = speech_tx.send(SpeechCmd::Stop);
            }
            Some(Cmd::TestCommand(i)) => {
                let sh = shared.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(3));
                    let cfg = sh.cfg.read().unwrap().clone();
                    if let Some(c) = cfg.commands.get(i) {
                        sh.log(format!("Testing command \"{}\"", c.phrase));
                        let mut log = |m: String| sh.log(m);
                        if let Err(e) = input::run_steps(&c.steps, &cfg, &mut log) {
                            sh.log(format!("Command failed: {e}"));
                        }
                    }
                });
            }
            Some(Cmd::HotkeyAgent(pressed)) => {
                if agent::is_running() {
                    if pressed {
                        agent::request_stop();
                        shared.log("Stopping the agent…".into());
                    }
                } else if cfg.push_to_talk {
                    if pressed && session.is_none() {
                        session = begin(&shared, &cfg, &mut next_id, &out_tx, &cmd_tx, true);
                    } else if !pressed && session.is_some() {
                        stop_session(&shared, &cfg, session.take(), &out_tx, true);
                    }
                } else if pressed {
                    if session.is_some() {
                        stop_session(&shared, &cfg, session.take(), &out_tx, true);
                    } else {
                        session = begin(&shared, &cfg, &mut next_id, &out_tx, &cmd_tx, true);
                    }
                }
            }
            Some(Cmd::RunAgent(task)) => {
                let (sh, ctx) = (shared.clone(), cmd_tx.clone());
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(3));
                    spawn_agent(sh, ctx, task);
                });
            }
            Some(Cmd::AiClickTest(instr)) => {
                let sh = shared.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(3));
                    let cfg = sh.cfg.read().unwrap().clone();
                    let mut log = |m: String| sh.log(m);
                    if let Err(e) = agent::ai_click(&cfg, &instr, config::MouseButton::Left, false, &mut log) {
                        sh.log(format!("AI click failed: {e}"));
                    }
                });
            }
            Some(Cmd::StopAgent) => {
                agent::request_stop();
                shared.log("Stopping the agent…".into());
            }
            None => {}
        }

        // Audio verwerken
        if let Some(s) = session.as_mut() {
            let auto_stop = process_audio(&shared, &cfg, s, &out_tx);
            if auto_stop {
                shared.log("Stopped after silence".into());
                stop_session(&shared, &cfg, session.take(), &out_tx, true);
            }
        }
    }
}

fn begin(
    shared: &Arc<Shared>,
    cfg: &Config,
    next_id: &mut u64,
    out_tx: &Sender<OutJob>,
    cmd_tx: &Sender<Cmd>,
    agent: bool,
) -> Option<Session> {
    // Een agent-taak wordt altijd als geheel opgenomen
    let mut cfg = cfg.clone();
    if agent {
        cfg.mode = Mode::Batch;
    }
    let cfg = &cfg;
    if cfg.beeps {
        win::beep(880, 70);
        std::thread::sleep(Duration::from_millis(90));
    }
    let rec = match Recorder::start(&cfg.input_device) {
        Ok(r) => r,
        Err(e) => {
            shared.log(e);
            return None;
        }
    };
    let id = *next_id;
    *next_id += 1;
    let mut rt_tx = None;
    if cfg.mode == Mode::Realtime {
        let (atx, arx) = unbounded::<RtAudio>();
        rt_tx = Some(atx);
        let (sh, otx, ctx, c) = (shared.clone(), out_tx.clone(), cmd_tx.clone(), cfg.clone());
        std::thread::spawn(move || {
            let sh2 = sh.clone();
            let r = realtime::run(
                &c,
                arx,
                |text| {
                    let _ = otx.send(OutJob { session: id, kind: OutKind::Text(text), agent: false });
                },
                |m| sh2.log(m),
            );
            if let Err(e) = r {
                sh.log(e);
                let _ = ctx.send(Cmd::Cancel);
            }
        });
    }
    shared.recording.store(true, Ordering::SeqCst);
    *shared.rec_started.lock().unwrap() = Some(Instant::now());
    let mode_name = match cfg.mode {
        Mode::Batch => "transcribe after recording",
        Mode::LivePause => "live per pause",
        Mode::Realtime => "realtime",
    };
    shared.log(if agent { "Agent: speak your task…".into() } else { format!("Recording started ({mode_name})") });
    Some(Session {
        id,
        agent,
        rec,
        mode: cfg.mode,
        frame_buf: Vec::new(),
        all: Vec::new(),
        seg: Vec::new(),
        seg_voice_frames: 0,
        silence_ms: 0,
        had_voice: false,
        last_voice: Instant::now(),
        rt_tx,
        rt_buf: Vec::new(),
    })
}

fn send_wav(shared: &Shared, out_tx: &Sender<OutJob>, session: u64, agent: bool, samples: &[f32]) {
    shared.pending.fetch_add(1, Ordering::SeqCst);
    let _ = out_tx.send(OutJob { session, kind: OutKind::Wav(audio::to_wav(samples)), agent });
    shared.repaint();
}

/// Geeft true terug als er automatisch gestopt moet worden.
fn process_audio(shared: &Shared, cfg: &Config, s: &mut Session, out_tx: &Sender<OutJob>) -> bool {
    let new = s.rec.drain();
    if new.is_empty() {
        return false;
    }
    s.frame_buf.extend_from_slice(&new);
    let mut peak = 0.0f32;
    let mut pos = 0;
    while s.frame_buf.len() - pos >= FRAME {
        let frame = &s.frame_buf[pos..pos + FRAME];
        pos += FRAME;
        let r = audio::rms(frame);
        peak = peak.max(r);
        let voice = r > cfg.vad_threshold;
        if voice {
            s.had_voice = true;
            s.last_voice = Instant::now();
            s.silence_ms = 0;
        } else {
            s.silence_ms = s.silence_ms.saturating_add(30);
        }
        match s.mode {
            Mode::Batch => s.all.extend_from_slice(frame),
            Mode::LivePause => {
                s.seg.extend_from_slice(frame);
                if voice {
                    s.seg_voice_frames += 1;
                }
                let sr = SAMPLE_RATE as usize;
                if s.seg_voice_frames == 0 && s.seg.len() > sr / 2 {
                    // Alleen stilte: bewaar de laatste 0,3 s als aanloop
                    let keep = s.seg.len() - sr * 3 / 10;
                    s.seg.drain(..keep);
                } else if (s.seg_voice_frames >= 6 && s.silence_ms >= cfg.pause_ms) || s.seg.len() > sr * 28 {
                    let seg = std::mem::take(&mut s.seg);
                    if s.seg_voice_frames >= 6 {
                        send_wav(shared, out_tx, s.id, s.agent, &seg);
                    }
                    s.seg_voice_frames = 0;
                }
            }
            Mode::Realtime => {
                s.rt_buf.extend_from_slice(frame);
                if s.rt_buf.len() >= SAMPLE_RATE as usize / 10 {
                    if let Some(tx) = &s.rt_tx {
                        let _ = tx.send(RtAudio::Pcm(audio::to_pcm16(&s.rt_buf)));
                    }
                    s.rt_buf.clear();
                }
            }
        }
    }
    s.frame_buf.drain(..pos);
    shared.level.store(peak.to_bits(), Ordering::Relaxed);
    shared.repaint();
    cfg.auto_stop_silence_s > 0.0 && s.had_voice && s.last_voice.elapsed().as_secs_f32() > cfg.auto_stop_silence_s
}

fn stop_session(shared: &Shared, cfg: &Config, s: Option<Session>, out_tx: &Sender<OutJob>, keep: bool) {
    let Some(mut s) = s else { return };
    // Laatste stukje audio ophalen
    std::thread::sleep(Duration::from_millis(60));
    let rest = s.rec.drain();
    s.frame_buf.extend_from_slice(&rest);
    let tail = std::mem::take(&mut s.frame_buf);
    drop(s.rec);
    shared.recording.store(false, Ordering::SeqCst);
    shared.level.store(0f32.to_bits(), Ordering::Relaxed);
    *shared.rec_started.lock().unwrap() = None;
    if cfg.beeps {
        win::beep(520, 70);
    }
    if !keep {
        if let Some(tx) = s.rt_tx {
            let _ = tx.send(RtAudio::End);
        }
        shared.repaint();
        return;
    }
    match s.mode {
        Mode::Batch => {
            s.all.extend_from_slice(&tail);
            if s.had_voice {
                shared.log(format!("Transcribing ({:.1} s of audio)…", s.all.len() as f32 / SAMPLE_RATE as f32));
                send_wav(shared, out_tx, s.id, s.agent, &s.all);
            } else {
                shared.log("No speech heard (is the microphone on? See also the threshold in Settings)".into());
            }
        }
        Mode::LivePause => {
            s.seg.extend_from_slice(&tail);
            if s.seg_voice_frames >= 3 {
                send_wav(shared, out_tx, s.id, s.agent, &s.seg);
            }
            shared.log("Recording stopped".into());
        }
        Mode::Realtime => {
            s.rt_buf.extend_from_slice(&tail);
            if let Some(tx) = s.rt_tx {
                if !s.rt_buf.is_empty() {
                    let _ = tx.send(RtAudio::Pcm(audio::to_pcm16(&s.rt_buf)));
                }
                let _ = tx.send(RtAudio::End);
            }
            shared.log("Recording stopped".into());
        }
    }
    shared.repaint();
}

fn output_worker(shared: Arc<Shared>, rx: Receiver<OutJob>, cmd_tx: Sender<Cmd>) {
    let mut last_session = 0u64;
    let mut need_space = false;
    // "commando"/"schrijf" aan het eind van het vorige stuk (zelfde opname) geldt voor het volgende stuk.
    let mut carry = commands::Carry::None;
    for job in rx {
        let cfg = shared.cfg.read().unwrap().clone();
        let text = match job.kind {
            OutKind::Text(t) => Some(t),
            OutKind::Wav(wav) => {
                let r = api::transcribe(&cfg, wav);
                shared.pending.fetch_sub(1, Ordering::SeqCst);
                match r {
                    Ok(t) => Some(t),
                    Err(e) => {
                        shared.log(format!("Transcription failed: {e}"));
                        None
                    }
                }
            }
        };
        shared.repaint();
        let Some(text) = text else { continue };
        if text.trim().is_empty() {
            continue;
        }
        if job.agent {
            shared.log(format!("Agent task: {text}"));
            spawn_agent(shared.clone(), cmd_tx.clone(), text.trim().to_string());
            continue;
        }
        if job.session != last_session {
            last_session = job.session;
            need_space = false;
            carry = commands::Carry::None;
        }
        {
            let mut lt = shared.last_text.lock().unwrap();
            if need_space && !lt.is_empty() {
                lt.push(' ');
            } else {
                lt.clear();
            }
            lt.push_str(&text);
        }
        shared.log(format!("Recognised: {text}"));

        let mut judge = |seg: &str, occ: &[commands::Occurrence]| -> Option<Vec<usize>> {
            match api::vision(&cfg, &commands::ai_prompt(seg, occ), &[]) {
                Ok(answer) => {
                    let r = commands::parse_ai_answer(&answer, occ.len());
                    if let Some(chosen) = &r {
                        for (k, o) in occ.iter().enumerate() {
                            let as_cmd = if chosen.contains(&k) { "command" } else { "text" };
                            shared.log(format!("AI guess: \"{}\" → {as_cmd}", &seg[o.start..o.end]));
                        }
                    }
                    r
                }
                Err(e) => {
                    shared.log(format!("AI guess failed ({e}), using the phrases"));
                    None
                }
            }
        };
        let (pieces, next) = commands::parse_from(&text, &cfg, carry, &mut judge);
        carry = next;
        match carry {
            commands::Carry::Command => shared.log("Waiting for the command…".into()),
            commands::Carry::Write => shared.log("Waiting for the text to write…".into()),
            commands::Carry::None => {}
        }
        for piece in pieces {
            let r = match piece {
                Piece::Text(t) => {
                    let mut s = String::new();
                    if need_space {
                        s.push(' ');
                    }
                    s.push_str(&t);
                    if cfg.trailing_space {
                        s.push(' ');
                    }
                    need_space = !cfg.trailing_space;
                    input::insert_text(&s, cfg.insert_method, cfg.insert_target)
                }
                Piece::Send => {
                    need_space = false;
                    shared.log("→ sent".into());
                    input::focus_target(cfg.insert_target).and_then(|_| input::press_combo(&cfg.send_keys))
                }
                Piece::Stop => {
                    let _ = cmd_tx.send(Cmd::Stop);
                    Ok(())
                }
                Piece::AiClick(instr) => {
                    need_space = false;
                    let mut log = |m: String| shared.log(m);
                    agent::ai_click(&cfg, &instr, config::MouseButton::Left, false, &mut log)
                }
                Piece::Unknown(what) => {
                    shared.log(format!("Unknown command: \"{what}\""));
                    win::beep(300, 150);
                    Ok(())
                }
                Piece::Agent(task) => {
                    need_space = false;
                    spawn_agent(shared.clone(), cmd_tx.clone(), task);
                    Ok(())
                }
                Piece::Command(i) => {
                    need_space = false;
                    match cfg.commands.get(i) {
                        Some(c) => {
                            shared.log(format!("→ command \"{}\"", c.phrase));
                            let mut log = |m: String| shared.log(m);
                            input::run_steps(&c.steps, &cfg, &mut log)
                        }
                        None => Ok(()),
                    }
                }
            };
            if let Err(e) = r {
                shared.log(format!("Error: {e}"));
            }
        }
    }
}

/// Start de agent in een eigen thread; leest het resultaat eventueel voor.
fn spawn_agent(shared: Arc<Shared>, cmd_tx: Sender<Cmd>, task: String) {
    std::thread::spawn(move || {
        let cfg = shared.cfg.read().unwrap().clone();
        let mut log = |m: String| shared.log(m);
        let (msg, ok) = match agent::run_agent(&cfg, &task, &mut log) {
            Ok(summary) => (summary, true),
            Err(e) => (e, false),
        };
        shared.log(format!("Agent {}: {msg}", if ok { "finished" } else { "stopped" }));
        if cfg.beeps {
            if ok { win::beep(990, 90) } else { win::beep(300, 200) }
        }
        if cfg.agent_speak && !msg.is_empty() {
            let _ = cmd_tx.send(Cmd::Speak(msg));
        }
    });
}
