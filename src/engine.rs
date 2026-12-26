//! De "motor" achter de knop: opnemen, transcriberen, tekst invoegen en commando's uitvoeren.
//! Draait in achtergrond-threads, zodat alles ook werkt als het venster geminimaliseerd is.

use crate::audio::{self, Recorder, SAMPLE_RATE};
use crate::commands::{self, Carry, Piece};
use crate::config::{CommandDetection, Config, Mode};
use crate::direct::How;
use crate::realtime::{self, RtAudio};
use crate::speech::{self, SpeechCmd};
use crate::talk::{self, Job, Jobs, Talk};
use crate::{agent, api, config, input, plan, win};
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
    /// Antwoord op een vraag van de AI via een knop of het tekstveld (leeg = overslaan).
    Answer(String),
}

/// Vraag van de AI waar nu op gewacht wordt.
#[derive(Clone, Debug)]
pub struct Question {
    pub text: String,
    pub yes_no: bool,
}

/// Waar de AI nu mee bezig is.
#[derive(Clone, Debug)]
pub struct JobInfo {
    pub title: String,
    /// Laatste gedachte of melding.
    pub now: String,
    /// Stap en maximum bij een agent-taak.
    pub step: Option<(u32, u32)>,
    pub since: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// Niets te doen: de volgende taak kan.
    Ready,
    /// Jij praat, het programma neemt op.
    Listening,
    /// Spraak wordt omgezet naar tekst.
    Thinking,
    /// De AI voert iets uit.
    Busy,
    /// De AI wacht op jouw antwoord.
    Asking,
}

/// Momentopname voor het statusvenster en de bovenbalk.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub state: State,
    pub head: String,
    /// Stap en verstreken tijd, bijv. "step 3 of 15 · 0:12".
    pub detail: String,
    pub body: String,
    /// Bij een vraag: ja/nee-knoppen (true) of een open vraag (false).
    pub yes_no: Option<bool>,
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
    pub speech: OnceLock<Sender<SpeechCmd>>,
    /// Er klinkt nu een stem uit de speakers.
    voice_on: AtomicBool,
    voice_ended: Mutex<Option<Instant>>,
    /// Laatste moment dat jij tijdens een opname te horen was.
    user_voice: Mutex<Option<Instant>>,
    pub question: Mutex<Option<Question>>,
    pub answer: Mutex<Option<String>>,
    /// De AI luistert nu naar je antwoord.
    pub your_turn: AtomicBool,
    pub job: Mutex<Option<JobInfo>>,
    /// Laatste melding van de vorige taak, en wanneer die klaar was.
    pub finished: Mutex<Option<(Instant, String)>>,
    pub jobs: Mutex<Jobs>,
    /// Zet een spatie voor de volgende getypte tekst (die sluit aan op de vorige).
    need_space: AtomicBool,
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

    /// Korte uitkomst van een spraakopdracht: in het logboek, en even in het statusvenster.
    pub fn note(&self, msg: String) {
        *self.finished.lock().unwrap() = Some((Instant::now(), msg.clone()));
        self.log(msg);
    }

    /// Is de AI bezig, of staat er nog iets in de wachtrij?
    fn ai_busy(&self) -> bool {
        self.jobs.lock().unwrap().running || self.job.lock().unwrap().is_some()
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
        self.voice_on.load(Ordering::Relaxed) || self.win_speaking.load(Ordering::Relaxed) || self.api_speaking.load(Ordering::Relaxed)
    }

    pub fn set_voice(&self, on: bool) {
        if self.voice_on.swap(on, Ordering::SeqCst) && !on {
            *self.voice_ended.lock().unwrap() = Some(Instant::now());
        }
        self.repaint();
    }

    /// Moet het dicteren de microfoon nu negeren? Tijdens een stem uit de speakers (met wat nagalm),
    /// en zolang de AI op een antwoord wacht (dat luistert met een eigen opname).
    pub fn mic_muted(&self, cfg: &Config) -> bool {
        let echo = || self.voice_ended.lock().unwrap().is_some_and(|t| t.elapsed() < Duration::from_millis(300));
        self.question.lock().unwrap().is_some() || (cfg.mute_while_talking && (self.voice_on.load(Ordering::SeqCst) || echo()))
    }

    /// Ben je midden in een zin? Dan wacht de AI met praten.
    pub fn user_is_talking(&self) -> bool {
        self.recording.load(Ordering::SeqCst)
            && self.user_voice.lock().unwrap().is_some_and(|t| t.elapsed() < Duration::from_millis(900))
    }

    pub fn waiting(&self) -> usize {
        self.jobs.lock().unwrap().waiting.len()
    }

    /// Begin (Some) of einde (None) van iets dat de AI uitvoert.
    pub fn set_job(&self, title: Option<&str>) {
        let old = std::mem::replace(
            &mut *self.job.lock().unwrap(),
            title.map(|t| JobInfo { title: talk::short(t, 120), now: String::new(), step: None, since: Instant::now() }),
        );
        if title.is_none() {
            *self.finished.lock().unwrap() = Some((Instant::now(), old.map(|j| j.now).unwrap_or_default()));
        }
        self.repaint();
    }

    pub fn status(&self) -> Status {
        let status = |state, head: &str, body: String| Status { state, head: head.into(), detail: String::new(), body, yes_no: None };
        if let Some(q) = self.question.lock().unwrap().clone() {
            let head = if self.your_turn.load(Ordering::SeqCst) { "Your turn – speak now" } else { "Question for you" };
            return Status { yes_no: Some(q.yes_no), ..status(State::Asking, head, q.text) };
        }
        let waiting = self.waiting();
        if let Some(j) = self.job.lock().unwrap().clone() {
            let head = if waiting > 0 { format!("Busy – {waiting} more waiting") } else { "Busy – please wait".into() };
            let s = j.since.elapsed().as_secs();
            let time = format!("{}:{:02}", s / 60, s % 60);
            let detail = match j.step {
                Some((n, max)) => format!("step {n} of max {max} · {time}"),
                None => time,
            };
            return Status { detail, ..status(State::Busy, &head, if j.now.is_empty() { j.title } else { j.now }) };
        }
        if self.pending.load(Ordering::SeqCst) > 0 {
            return status(State::Thinking, "Working out what you said…", String::new());
        }
        let last = self.finished.lock().unwrap().clone();
        let last = last.filter(|(t, _)| t.elapsed() < Duration::from_secs(12)).map(|(_, m)| m).unwrap_or_default();
        if self.recording.load(Ordering::SeqCst) {
            return status(State::Listening, "Listening – ready for the next task", last);
        }
        status(State::Ready, "Ready for the next task", last)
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
    /// Wanneer je dit stuk begon en eindigde met praten.
    spoken: (Instant, Instant),
}

/// Praat je binnen deze tijd door na "write …", dan kan het bij dezelfde tekst horen.
const KEEP_WRITING: Duration = Duration::from_secs(4);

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
    /// Begin van de spraak in dit stuk.
    seg_start: Instant,
    silence_ms: u32,
    had_voice: bool,
    last_voice: Instant,
    /// Laatste keer dat de VU-meter in de UI ververst is (max ~10x/s, anders rebuildt de hele UI ~50x/s).
    meter_drawn: Instant,
    rt_tx: Option<Sender<RtAudio>>,
    rt_buf: Vec<f32>,
}

pub fn start(shared: Arc<Shared>) -> Sender<Cmd> {
    let (tx, rx) = unbounded::<Cmd>();
    let (out_tx, out_rx) = unbounded::<OutJob>();
    let speech_tx = speech::start(shared.clone());
    let _ = shared.speech.set(speech_tx.clone());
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
        // Niets te doen deze ronde (geen opdracht, geen opname): dan is een Config-clone niet nodig
        if cmd.is_none() && session.is_none() {
            continue;
        }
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
                        if let Err(e) = run_command(&sh, &cfg, c) {
                            sh.log(format!("Command failed: {e}"));
                        }
                    }
                });
            }
            Some(Cmd::HotkeyAgent(pressed)) => {
                if agent::is_running() {
                    if pressed {
                        talk::stop_all(&shared);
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
                let sh = shared.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(3));
                    talk::submit(&sh, Job::Task(task));
                });
            }
            Some(Cmd::AiClickTest(instr)) => {
                let sh = shared.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(3));
                    talk::submit(&sh, Job::Click(instr, How::Left));
                });
            }
            Some(Cmd::StopAgent) => talk::stop_all(&shared),
            Some(Cmd::Answer(a)) => {
                if shared.question.lock().unwrap().is_some() {
                    *shared.answer.lock().unwrap() = Some(a);
                }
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
    // Jij gaat praten: de AI houdt meteen zijn mond (anders zou de microfoon gedempt zijn)
    if shared.speaking() && shared.question.lock().unwrap().is_none() {
        if let Some(tx) = shared.speech.get() {
            let _ = tx.send(SpeechCmd::Stop);
        }
    }
    *shared.user_voice.lock().unwrap() = None;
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
                    let now = Instant::now();
                    let _ = otx.send(OutJob { session: id, kind: OutKind::Text(text), agent: false, spoken: (now, now) });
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
        seg_start: Instant::now(),
        silence_ms: 0,
        had_voice: false,
        last_voice: Instant::now(),
        meter_drawn: Instant::now(),
        rt_tx,
        rt_buf: Vec::new(),
    })
}

fn send_wav(shared: &Shared, out_tx: &Sender<OutJob>, session: u64, agent: bool, samples: &[f32], spoken: (Instant, Instant)) {
    shared.pending.fetch_add(1, Ordering::SeqCst);
    let _ = out_tx.send(OutJob { session, kind: OutKind::Wav(audio::to_wav(samples)), agent, spoken });
    shared.repaint();
}

/// Geeft true terug als er automatisch gestopt moet worden.
fn process_audio(shared: &Shared, cfg: &Config, s: &mut Session, out_tx: &Sender<OutJob>) -> bool {
    let new = s.rec.drain();
    if new.is_empty() {
        return false;
    }
    s.frame_buf.extend_from_slice(&new);
    // De AI praat of wacht op een antwoord: niet meeluisteren, anders typt hij zijn eigen woorden
    // (of voert hij ze als commando uit).
    let muted = shared.mic_muted(cfg);
    if muted {
        s.last_voice = Instant::now();
        if s.mode == Mode::Batch {
            s.frame_buf.clear();
            shared.level.store(0f32.to_bits(), Ordering::Relaxed);
            return false;
        }
        s.frame_buf.fill(0.0);
    }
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
            *shared.user_voice.lock().unwrap() = Some(s.last_voice);
            s.silence_ms = 0;
        } else {
            s.silence_ms = s.silence_ms.saturating_add(30);
        }
        match s.mode {
            Mode::Batch => {
                s.all.extend_from_slice(frame);
                // Begrens het geheugen bij heel lange opnames (f32-samples: ~230 MB per uur)
                if s.all.len() > SAMPLE_RATE as usize * 60 * 60 {
                    shared.log("Stopped: recording reached the 60-minute limit (After recording mode)".into());
                    return true;
                }
            }
            Mode::LivePause => {
                s.seg.extend_from_slice(frame);
                if voice {
                    if s.seg_voice_frames == 0 {
                        s.seg_start = s.last_voice;
                    }
                    s.seg_voice_frames += 1;
                }
                let sr = SAMPLE_RATE as usize;
                if s.seg_voice_frames == 0 && s.seg.len() > sr / 2 {
                    // Alleen stilte: bewaar de laatste 0,3 s als aanloop
                    let keep = s.seg.len() - sr * 3 / 10;
                    s.seg.drain(..keep);
                } else if s.silence_ms >= cfg.pause_ms && s.seg_voice_frames > 0 {
                    // Pauze na spraak: het stuk is af. Hele korte stukjes (< 3 frames) zijn
                    // waarschijnlijk ruis; die gooien we weg in plaats van ze eindeloos te bewaren.
                    let seg = std::mem::take(&mut s.seg);
                    if s.seg_voice_frames >= 3 {
                        send_wav(shared, out_tx, s.id, s.agent, &seg, (s.seg_start, s.last_voice));
                    } else {
                        shared.log("Short utterance dropped (too quiet or too short)".into());
                    }
                    s.seg_voice_frames = 0;
                } else if s.seg.len() > sr * 28 && !voice {
                    // Te lang stuk: alleen op een stilteframe afkappen, nooit midden in een woord.
                    let seg = std::mem::take(&mut s.seg);
                    if s.seg_voice_frames >= 3 {
                        send_wav(shared, out_tx, s.id, s.agent, &seg, (s.seg_start, s.last_voice));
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
    // Max ~10x per seconde verversen voor de VU-meter; de 80 ms-timer in de UI houdt hem ook bij.
    if s.meter_drawn.elapsed() >= Duration::from_millis(100) {
        s.meter_drawn = Instant::now();
        shared.repaint();
    }
    // Alleen in de live-standen automatisch stoppen: bij "after recording" is pauzeren juist de bedoeling.
    s.mode != Mode::Batch
        && cfg.auto_stop_silence_s > 0.0 && s.had_voice && s.last_voice.elapsed().as_secs_f32() > cfg.auto_stop_silence_s
}

fn stop_session(shared: &Shared, cfg: &Config, s: Option<Session>, out_tx: &Sender<OutJob>, keep: bool) {
    let Some(mut s) = s else { return };
    // Laatste stukje audio ophalen
    std::thread::sleep(Duration::from_millis(60));
    let rest = s.rec.drain();
    s.frame_buf.extend_from_slice(&rest);
    let tail = std::mem::take(&mut s.frame_buf);
    // De staart door dezelfde VAD halen, anders telt korte spraak op het eind niet mee
    // (bij push-to-talk valt een kort woord vaak volledig in deze staart).
    for chunk in tail.chunks(FRAME) {
        if audio::rms(chunk) > cfg.vad_threshold {
            s.had_voice = true;
            s.seg_voice_frames += 1;
            s.last_voice = Instant::now();
        }
    }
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
                send_wav(shared, out_tx, s.id, s.agent, &s.all, (s.seg_start, s.last_voice));
            } else {
                shared.log("No speech heard (is the microphone on? See also the threshold in Settings)".into());
            }
        }
        Mode::LivePause => {
            s.seg.extend_from_slice(&tail);
            if s.seg_voice_frames >= 3 {
                send_wav(shared, out_tx, s.id, s.agent, &s.seg, (s.seg_start, s.last_voice));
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
    // "commando"/"schrijf" aan het eind van het vorige stuk (zelfde opname) geldt voor het volgende stuk.
    let mut carry = Carry::None;
    // Tekst die net na het schrijfwoord getypt is, en wanneer je daarmee ophield
    let mut writing: Option<(Instant, String)> = None;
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
        if job.session < last_session {
            // Te late tekst van een eerdere opname (bijv. een realtime-delta na "End"): niet meer
            // typen en vooral niet de staat van de huidige opname resetten
            continue;
        }
        if job.agent {
            shared.log(format!("Agent task: {text}"));
            talk::submit(&shared, Job::Task(text.trim().to_string()));
            continue;
        }
        if job.session != last_session {
            last_session = job.session;
            shared.need_space.store(false, Ordering::SeqCst);
            carry = Carry::None;
            writing = None;
        }
        {
            let mut lt = shared.last_text.lock().unwrap();
            if shared.need_space.load(Ordering::SeqCst) && !lt.is_empty() {
                lt.push(' ');
            } else {
                lt.clear();
            }
            lt.push_str(&text);
        }
        shared.log(format!("Recognised: {text}"));

        let before = writing.take().filter(|(end, _)| job.spoken.0.saturating_duration_since(*end) < KEEP_WRITING).map(|w| w.1);
        let (pieces, next) = if cfg.command_detection == CommandDetection::Commands {
            let mut ask = |q: &str| -> Option<String> {
                shared.pending.fetch_add(1, Ordering::SeqCst);
                shared.repaint();
                let model = Some(cfg.mistral_command_model.trim()).filter(|m| !m.is_empty()).or(cfg.check_model());
                let mut r = api::vision_with(&cfg, model, q, &[]);
                if r.is_err() && model != cfg.check_model() {
                    r = api::vision_with(&cfg, cfg.check_model(), q, &[]);
                }
                shared.pending.fetch_sub(1, Ordering::SeqCst);
                r.map_err(|e| shared.log(format!("AI could not work out the command: {e}"))).ok()
            };
            plan::parse(&text, &cfg, carry, before.as_deref(), &mut ask)
        } else {
            commands::parse_from(&text, &cfg, carry, &mut |seg, occ| judge(&shared, &cfg, seg, occ))
        };
        if carry == Carry::Write && next == Carry::None {
            shared.log("Writing mode off – say \"type\" to start typing again".into());
        }
        carry = next;
        match carry {
            Carry::Command => shared.log("Waiting for the command…".into()),
            Carry::Write => shared.log("Waiting for the text to write…".into()),
            Carry::None => {}
        }
        if let Some(Piece::Text(t)) = pieces.last() {
            writing = Some((job.spoken.1, format!("{} {t}", before.unwrap_or_default()).trim().to_string()));
        }

        // Vragen en stoppen kan altijd meteen; de rest wacht als de AI nog bezig is, anders gaat het door elkaar
        let now = |p: &Piece| match p {
            Piece::Agent(_) | Piece::Stop | Piece::Unknown(_) | Piece::Ignored(_) => true,
            _ => cfg.command_detection != CommandDetection::Commands && !matches!(p, Piece::AiClick(..)),
        };
        if shared.ai_busy() && !pieces.iter().all(now) {
            let (stop, rest): (Vec<_>, Vec<_>) = pieces.into_iter().partition(|p| *p == Piece::Stop);
            talk::submit(&shared, Job::Steps(text.trim().to_string(), rest));
            if !stop.is_empty() {
                let _ = cmd_tx.send(Cmd::Stop);
            }
            continue;
        }
        if pieces.contains(&Piece::Stop) {
            let _ = cmd_tx.send(Cmd::Stop);
        }
        run_pieces(&shared, &cfg, pieces);
    }
}

/// Laat de AI per gevonden zin beslissen of die als commando bedoeld was (stand "Guess with AI").
fn judge(shared: &Shared, cfg: &Config, seg: &str, occ: &[commands::Occurrence]) -> Option<Vec<usize>> {
    match api::vision(&cfg.for_vision(), &commands::ai_prompt(seg, occ), &[]) {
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
}

/// Voer de stappen van één zin na elkaar uit.
pub fn run_pieces(shared: &Arc<Shared>, cfg: &Config, pieces: Vec<Piece>) {
    // "select everything, press backspace, write hello": alles in hetzelfde veld, dus eerst dat veld activeren
    let keys = pieces.iter().take_while(|p| matches!(p, Piece::Keys(_) | Piece::Command(_))).count();
    if keys > 0 && matches!(pieces.get(keys), Some(Piece::Text(_))) {
        if let Err(e) = input::focus_target(cfg.insert_target) {
            shared.log(format!("Error: {e}"));
        }
    }
    for piece in pieces {
        let typed = matches!(piece, Piece::Text(_) | Piece::Stop | Piece::Unknown(_) | Piece::Ignored(_));
        if !typed {
            shared.need_space.store(false, Ordering::SeqCst);
        }
        let r = match piece {
            Piece::Text(t) => {
                let mut s = String::new();
                if shared.need_space.load(Ordering::SeqCst) {
                    s.push(' ');
                }
                s.push_str(&t);
                if cfg.trailing_space {
                    s.push(' ');
                }
                shared.need_space.store(!cfg.trailing_space, Ordering::SeqCst);
                input::insert_text(&s, cfg.insert_method, cfg.insert_target)
            }
            Piece::Send => {
                shared.note("→ sent".into());
                input::focus_target(cfg.insert_target).and_then(|_| input::press_combo(&cfg.send_keys))
            }
            // Afgehandeld door de aanroeper: het stoppen wacht niet op de rest
            Piece::Stop => Ok(()),
            Piece::Keys(combo) => {
                shared.note(format!("→ pressed {combo}"));
                input::press_in_target(&combo)
            }
            Piece::Scroll(n) => {
                shared.note(format!("→ scrolled {}", if n < 0 { "up" } else { "down" }));
                input::scroll_here(n)
            }
            Piece::ClickHere(how) => {
                shared.note("→ clicked at the mouse".into());
                let ((x, y), (button, double)) = (win::cursor_pos(), how.button());
                input::click_at(x, y, button, double)
            }
            Piece::AiClick(instr, how) => {
                talk::click(shared, cfg, &instr, how);
                Ok(())
            }
            Piece::Unknown(what) => {
                shared.note(format!("I don't know how to do this: \"{what}\""));
                win::beep(300, 150);
                Ok(())
            }
            Piece::Ignored(what) => {
                shared.note(format!("Not a command, so nothing done: \"{}\". Say \"type …\" to type.", talk::short(&what, 60)));
                Ok(())
            }
            Piece::Agent(task) => {
                talk::submit(shared, Job::Task(task));
                Ok(())
            }
            Piece::Command(i) => match cfg.commands.get(i) {
                Some(c) => {
                    shared.note(format!("→ command \"{}\"", c.phrase));
                    run_command(shared, cfg, c)
                }
                None => Ok(()),
            },
        };
        if let Err(e) = r {
            shared.log(format!("Error: {e}"));
        }
    }
}

/// Voer een eigen spraakcommando uit; met een AI-klik erin praat de AI mee en zie je de status.
fn run_command(shared: &Arc<Shared>, cfg: &Config, c: &config::VoiceCommand) -> Result<(), String> {
    let about = c.steps.iter().find_map(|s| match s {
        config::Step::AiClick { instruction, .. } => Some(instruction.as_str()),
        _ => None,
    });
    let host = Talk::new(shared, cfg, about.unwrap_or(&c.phrase));
    if about.is_some() {
        shared.set_job(Some(&c.phrase));
    }
    let r = input::run_steps(&c.steps, cfg, &host);
    if about.is_some() {
        if let Err(e) = &r {
            agent::Host::tell(&host, e);
        }
        shared.set_job(None);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Voert gesproken zinnen echt uit in het venster "TargetTest" (form4.ps1): een tekstvak op (350, 250) en een knop op (175, 440).
    /// De bewaking in input.rs weigert elk ander venster. `SPRAAK_FORM` = bestand waarin het venster zijn inhoud schrijft.
    #[test]
    #[ignore]
    fn steps_in_test_window() {
        win::set_dpi_aware();
        let state = || {
            std::thread::sleep(Duration::from_millis(700));
            std::fs::read_to_string(std::env::var("SPRAAK_FORM").unwrap()).unwrap().replace("\r\n", "\n")
        };
        let sh = Arc::new(Shared::default());
        let mut cfg = Config { talk: config::TalkLevel::Off, beeps: false, ..Config::default() };
        cfg.commands[1].phrase = "select everything".into();
        let say = |text: &str| {
            let (p, _) = plan::parse(text, &cfg, Carry::None, None, &mut |_| panic!("needs the AI"));
            println!("  {text:?} -> {p:?}");
            run_pieces(&sh, &cfg, p);
        };
        win::set_cursor_pos(350, 250);
        std::thread::sleep(Duration::from_millis(200));
        crate::agent::test_guard(win::root_under_cursor()).unwrap();
        say("Select everything, press backspace, and then write feet pics, and then press enter.");
        assert_eq!(state(), "0|feet pics\n");
        say("Write second line");
        say("Press enter.");
        assert_eq!(state(), "0|feet pics\nsecond line\n");
        say("Backspace twee keer.");
        assert_eq!(state(), "0|feet pics\nsecond lin");
        // Na een klik van het programma mag de tekst erna niet nog eens op de knop klikken (dat maakte een tweede tabblad)
        input::click_at(175, 440, config::MouseButton::Left, false).unwrap();
        say("Write done");
        assert_eq!(state(), "1|feet pics\nsecond lindone");
        println!("{}", sh.log.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n"));
    }
}
