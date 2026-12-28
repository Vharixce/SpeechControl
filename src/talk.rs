//! Praten met de gebruiker tijdens AI-klikken en agent-taken: gedachten uitspreken, vragen stellen
//! en naar het antwoord luisteren. Ook de wachtrij met taken en de vraag "ben je nog bezig?".

use crate::agent::{self, Host, Reply};
use crate::audio::{self, Recorder, SAMPLE_RATE};
use crate::commands::Piece;
use crate::config::{Config, STOP_AGENT, TalkLevel};
use crate::direct::How;
use crate::engine::{self, JobInfo, Question, QuestionOwner, Shared};
use crate::speech::{self, Kind, SpeechCmd};
use crate::{api, chat, input, win};
use crossbeam_channel::{RecvTimeoutError, bounded};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- taal

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Nl,
    En,
}

const NL: &[&str] = &[
    "de", "het", "een", "en", "van", "naar", "op", "ik", "je", "jij", "mijn", "niet", "dat", "die", "dit", "met", "voor",
    "klik", "zoek", "zet", "maak", "doe", "stuur", "typ", "schrijf", "ga", "terug", "knop", "venster", "graag", "hoe", "wat",
    "waar", "kan", "wil", "ben", "nog", "klaar", "bezig", "sluit", "aan", "uit", "bij", "ook", "maar", "nee", "ja", "nieuw",
    "nieuwe", "oké", "hé",
];
const EN: &[&str] = &[
    "the", "a", "an", "and", "of", "to", "on", "you", "my", "not", "that", "this", "with", "for", "click", "search", "find",
    "set", "make", "do", "send", "write", "go", "back", "button", "window", "please", "how", "what", "where", "can", "want",
    "are", "still", "done", "busy", "close", "off", "also", "but", "no", "yes", "new", "it", "your",
];

/// Laatst herkende taal (0 = nog onbekend), voor korte zinnen zonder herkenbare woorden.
static LAST: AtomicU8 = AtomicU8::new(0);

pub(crate) fn plain(s: &str) -> String {
    let t: String = s.to_lowercase().chars().map(|c| if c.is_alphanumeric() || c == '\'' { c } else { ' ' }).collect();
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Lang {
    fn guess(text: &str) -> Option<Lang> {
        let p = plain(text);
        let count = |list: &[&str]| p.split(' ').filter(|w| list.contains(w)).count();
        match count(NL).cmp(&count(EN)) {
            std::cmp::Ordering::Greater => Some(Lang::Nl),
            std::cmp::Ordering::Less => Some(Lang::En),
            std::cmp::Ordering::Equal => None,
        }
    }

    /// Taal van de opdracht; bij twijfel de vorige taal of de ingestelde dicteertaal.
    pub fn of(text: &str, cfg: &Config) -> Lang {
        let l = Lang::guess(text).unwrap_or_else(|| match LAST.load(Ordering::Relaxed) {
            1 => Lang::Nl,
            2 => Lang::En,
            _ if cfg.language.trim().eq_ignore_ascii_case("nl") => Lang::Nl,
            _ => Lang::En,
        });
        LAST.store(if l == Lang::Nl { 1 } else { 2 }, Ordering::Relaxed);
        l
    }

    pub fn pick<'a>(self, nl: &'a str, en: &'a str) -> &'a str {
        if self == Lang::Nl { nl } else { en }
    }

    pub fn name(self) -> &'static str {
        self.pick("informal Dutch (je/jij, never u)", "English")
    }

    fn code(self) -> &'static str {
        self.pick("nl", "en")
    }
}

// ---------------------------------------------------------------- antwoorden begrijpen

const YES: &[&str] = &[
    "ja", "jawel", "jazeker", "jep", "yes", "yep", "yeah", "yup", "oké", "oke", "ok", "okay", "prima", "goed", "akkoord", "sure",
    "zeker", "correct", "klopt", "graag", "mag",
];
const YES_PHRASES: &[&str] = &["doe maar", "ga door", "ga je gang", "go ahead", "do it", "that's right"];
const NO: &[&str] = &[
    "nee", "neen", "nope", "no", "nah", "niet", "geen", "not", "don't", "dont", "stop", "wacht", "wait", "annuleer", "cancel", "never",
];
const STOP: &[&str] = &[
    "stop", "stop maar", "stoppen", "stop ermee", "hou op", "annuleer", "annuleren", "cancel", "stop it", "laat maar",
    "never mind", "nevermind",
];

/// "stop", "stop task", "laat maar", "cancel": de hele zin is een stopverzoek.
pub fn is_stop(text: &str) -> bool {
    let p = plain(text);
    STOP.contains(&p.as_str()) || STOP_AGENT.split(',').any(|phrase| plain(phrase) == p)
}

fn configured_stop_word(p: &str, cfg: &Config) -> bool {
    cfg.stop_word.split(',').any(|phrase| {
        let phrase = plain(phrase);
        !phrase.is_empty() && phrase == p
    })
}

/// Ook het exact ingestelde stopwoord geldt in dicteren, vragen en chat.
pub fn is_stop_with_config(text: &str, cfg: &Config) -> bool {
    let p = plain(text);
    is_stop(text) || configured_stop_word(&p, cfg)
}

/// Deze zinnen stoppen naast de AI ook de actieve dicteeropname.
/// Beide productnamen blijven geldig, zodat een stop na de hernoeming nooit mist.
pub fn is_recording_stop(text: &str, cfg: &Config) -> bool {
    let p = plain(text);
    matches!(p.as_str(), "stop speech control" | "stop speechcontrol" | "stop voice control" | "stop voicecontrol")
        || configured_stop_word(&p, cfg)
}

/// Ja/nee herkennen. Bewust streng, want hiermee geef je toestemming: een "nee"-woord wint altijd,
/// en een langere zin ("ja maar verander eerst…") telt als uitleg en niet als ja.
pub fn yes_no(text: &str) -> Option<bool> {
    let p = plain(text);
    let words: Vec<&str> = p.split(' ').collect();
    if words.iter().any(|w| NO.contains(w)) {
        return if words.len() <= 4 { Some(false) } else { None };
    }
    let yes = words.iter().any(|w| YES.contains(w)) || YES_PHRASES.iter().any(|f| p.contains(f));
    (yes && words.len() <= 4).then_some(true)
}

/// "ben je nog bezig?", "ben je klaar?", "are you done?"
pub fn is_status_question(text: &str) -> bool {
    const ASK: &[&str] = &[
        "ben je klaar", "ben je al klaar", "ben je nog bezig", "ben je bezig", "wat ben je aan het doen", "wat doe je", "hoe ver ben je",
        "are you done", "are you ready", "are you busy", "are you still busy", "what are you doing", "how far are you",
    ];
    let p = plain(text);
    let n = p.split(' ').count();
    (n <= 8 && ASK.iter().any(|a| p.contains(a))) || p == "status"
}

/// Kort een tekst in voor het uitspreken (op een woordgrens).
pub fn short(text: &str, max: usize) -> String {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= max {
        return t;
    }
    let cut: String = t.chars().take(max).collect();
    format!("{}…", cut.rsplit_once(' ').map(|(a, _)| a).unwrap_or(&cut))
}

// ---------------------------------------------------------------- de stem van de agent

/// Koppelt de agent aan de stem, de microfoon en het statusvenster.
pub struct Talk {
    shared: Arc<Shared>,
    cfg: Config,
    lang: Lang,
    owner: QuestionOwner,
}

enum Heard {
    Audio(Vec<f32>),
    Reply(Reply),
    Nothing,
}

impl Talk {
    /// `about` = de opdracht; bepaalt in welke taal de AI praat.
    pub fn new(shared: &Arc<Shared>, cfg: &Config, about: &str) -> Self {
        Self::with_owner(shared, cfg, about, QuestionOwner::Agent)
    }

    fn new_chat(shared: &Arc<Shared>, cfg: &Config, about: &str) -> Self {
        Self::with_owner(shared, cfg, about, QuestionOwner::Chat)
    }

    fn with_owner(shared: &Arc<Shared>, cfg: &Config, about: &str, owner: QuestionOwner) -> Self {
        Self { shared: shared.clone(), cfg: cfg.clone(), lang: Lang::of(about, cfg), owner }
    }

    fn say(&self, text: &str, kind: Kind, done: Option<crossbeam_channel::Sender<()>>) {
        if let Some(tx) = self.shared.speech.get() {
            let _ = tx.send(SpeechCmd::Say { text: short(text, 400), kind, done });
        }
    }

    fn set_now(&self, text: &str) {
        if let Some(j) = self.shared.job.lock().unwrap().as_mut() {
            j.now = short(text, 220);
        }
        self.shared.repaint();
    }

    /// Antwoord via een knop of het tekstveld, of een stopverzoek.
    fn clicked(&self, yes_no: bool) -> Option<Reply> {
        if agent::stopped() {
            return Some(Reply::Stopped);
        }
        let a = self.shared.take_answer(self.owner)?;
        Some(if a.trim().is_empty() { Reply::Silent } else { interpret_with_config(&a, yes_no, &self.cfg) })
    }

    /// Spreek de vraag uit. Met demping wachten we op het einde; met een headset
    /// kan de antwoordmicrofoon meteen meeluisteren en de stem onderbreken.
    fn speak_question(&self, text: &str, yes_no: bool) -> Option<Reply> {
        if self.cfg.talk == TalkLevel::Off {
            return None;
        }
        let (tx, rx) = bounded::<()>(1);
        let generation = speech::generation();
        self.say(text, Kind::Important, Some(tx));
        if self.voice_barge_in() {
            return None;
        }
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(45) {
            match rx.recv_timeout(Duration::from_millis(40)) {
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    if speech::generation() != generation {
                        return Some(if agent::stopped() { Reply::Stopped } else { Reply::Silent });
                    }
                    break; // uitgesproken
                }
                Ok(()) => break,
            }
            if speech::generation() != generation {
                return Some(if agent::stopped() { Reply::Stopped } else { Reply::Silent });
            }
            if let Some(r) = self.clicked(yes_no) {
                self.hush();
                return Some(r);
            }
        }
        None
    }

    fn hush(&self) {
        if let Some(tx) = self.shared.speech.get() {
            let _ = tx.send(SpeechCmd::Stop);
        }
    }

    fn voice_barge_in(&self) -> bool {
        !self.cfg.mute_while_talking || self.cfg.dictation_barge_in
    }

    /// Luister met een eigen opname naar het antwoord tot de ingestelde stilte-drempel is bereikt.
    fn listen(&self, yes_no: bool, silence_s: f32) -> Heard {
        if self.cfg.mute_while_talking && !self.voice_barge_in() {
            let speech_wait = Instant::now();
            while self.shared.speaking() && speech_wait.elapsed() < Duration::from_secs(2) {
                std::thread::sleep(Duration::from_millis(20));
            }
            if self.shared.speaking() {
                return Heard::Nothing;
            }
            std::thread::sleep(Duration::from_millis(150)); // nagalm van de stem
        }
        let speaking = self.shared.speaking();
        if !cfg!(test) && !speaking {
            win::beep(1000, 70);
        }
        if self.cfg.mute_while_talking && !self.voice_barge_in() && !speaking {
            std::thread::sleep(Duration::from_millis(220)); // met demping de piep en nagalm niet opnemen
        }
        let mut rec = match Recorder::start(&self.cfg.input_device) {
            Ok(r) => Some(r),
            Err(e) => {
                self.shared.log(format!("{e} – answer with the buttons instead"));
                None
            }
        };
        self.shared.your_turn.store(true, Ordering::SeqCst);
        self.shared.repaint();
        const FRAME: usize = SAMPLE_RATE as usize * 30 / 1000;
        let (mut buf, mut all): (Vec<f32>, Vec<f32>) = (Vec::new(), Vec::new());
        let (mut voice, mut quiet) = (0u32, 0u32); // frames van 30 ms
        let mut start = Instant::now();
        // Zonder microfoon alleen op een klik wachten, dan met meer tijd
        let patience = Duration::from_secs(if rec.is_some() { 12 } else { 60 });
        let mut interrupted = false;
        let heard = loop {
            if let Some(r) = self.clicked(yes_no) {
                break Heard::Reply(r);
            }
            if self.cfg.mute_while_talking && !self.voice_barge_in() && self.shared.speaking() {
                // Nooit de stem van een ander programma of voorleesactie als antwoord herkennen.
                if let Some(r) = rec.as_mut() {
                    let _ = r.drain();
                }
                buf.clear();
                all.clear();
                voice = 0;
                quiet = 0;
                start = Instant::now();
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            if let Some(r) = rec.as_mut() {
                buf.extend(r.drain());
            }
            let mut pos = 0;
            let mut restart = false;
            while buf.len() - pos >= FRAME {
                let f = &buf[pos..pos + FRAME];
                pos += FRAME;
                let level = audio::rms(f);
                self.shared.level.store(level.to_bits(), Ordering::Relaxed);
                if level > self.cfg.vad_threshold {
                    if self.voice_barge_in() && !interrupted && self.shared.speaking() {
                        // Headset: jouw stem onderbreekt de AI. Gooi de audio vóór die
                        // onderbreking weg en luister daarna naar het volledige antwoord.
                        self.hush();
                        interrupted = true;
                        restart = true;
                        break;
                    }
                    voice += 1;
                    quiet = 0;
                } else {
                    quiet += 1;
                }
                all.extend_from_slice(f);
            }
            if restart {
                buf.clear();
                all.clear();
                voice = 0;
                quiet = 0;
                start = Instant::now();
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            buf.drain(..pos);
            // "ja" is kort: 4 frames (0,12 s) is genoeg
            if voice >= 4 && (quiet >= silence_frames(silence_s) || start.elapsed() > Duration::from_secs(40)) {
                break Heard::Audio(all);
            }
            if voice < 4
                && start.elapsed() > patience
                && (!self.shared.speaking() || start.elapsed() > Duration::from_secs(120))
            {
                break Heard::Nothing;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        self.shared.your_turn.store(false, Ordering::SeqCst);
        self.shared.level.store(0f32.to_bits(), Ordering::Relaxed);
        self.shared.repaint();
        heard
    }

    /// Wacht op een antwoord dat de bestaande dicteeropname via output_worker aanlevert.
    fn wait_for_dictation_answer(&self, yes_no: bool) -> Reply {
        self.shared.your_turn.store(true, Ordering::SeqCst);
        self.shared.repaint();
        let start = Instant::now();
        let reply = loop {
            if let Some(reply) = self.clicked(yes_no) {
                break reply;
            }
            if start.elapsed() >= Duration::from_secs(60) {
                break Reply::Silent;
            }
            std::thread::sleep(Duration::from_millis(40));
        };
        self.shared.your_turn.store(false, Ordering::SeqCst);
        self.shared.repaint();
        if reply != Reply::Silent {
            self.hush();
        }
        reply
    }

    fn ask_inner(&self, question: &str, yes_no: bool) -> Reply {
        let mut text = question.to_string();
        for round in 0..2 {
            if let Some(r) = self.speak_question(&text, yes_no) {
                return r;
            }
            match self.listen(yes_no, 1.2) {
                Heard::Reply(r) => return r,
                Heard::Audio(samples) => {
                    if let Some(r) = self.clicked(yes_no) {
                        return r;
                    }
                    let cfg = answer_cfg(&self.cfg, self.lang, yes_no);
                    let transcribed = api::transcribe(&cfg, audio::to_wav(&samples));
                    // Een getypt antwoord of stop tijdens de HTTP-call wint van de oudere audio.
                    if let Some(r) = self.clicked(yes_no) {
                        return r;
                    }
                    match transcribed {
                        Ok(t) if plain(&t).chars().any(|c| c.is_alphanumeric()) => {
                            self.shared.log(format!("You answered: {}", t.trim()));
                            let r = interpret_with_config(&t, yes_no, &self.cfg);
                            // Iets onduidelijks van één of twee woorden op een ja/nee-vraag: nog eens vragen
                            let unclear = yes_no && matches!(r, Reply::Text(_)) && t.split_whitespace().count() <= 2;
                            if !unclear || round > 0 {
                                return r;
                            }
                        }
                        Ok(_) => {}
                        Err(e) => self.shared.log(format!("Transcription failed: {e}")),
                    }
                }
                Heard::Nothing => {}
            }
            text = format!("{} {question}", self.lang.pick("Ik heb je niet verstaan.", "I didn't catch that."));
        }
        Reply::Silent
    }

    fn ask_dictating_inner(&self, question: &str, yes_no: bool) -> Reply {
        let mut text = question.to_string();
        for round in 0..2 {
            if let Some(reply) = self.speak_question(&text, yes_no) {
                return reply;
            }
            let reply = self.wait_for_dictation_answer(yes_no);
            if reply != Reply::Silent {
                return reply;
            }
            if round == 0 {
                text = format!("{} {question}", self.lang.pick("Ik heb je niet verstaan.", "I didn't catch that."));
            }
        }
        Reply::Silent
    }

    /// Chatantwoorden mogen langer zijn dan de korte agent-meldingen.
    fn say_chat(&self, text: &str, done: Option<crossbeam_channel::Sender<()>>) {
        if let Some(tx) = self.shared.speech.get() {
            let _ = tx.send(SpeechCmd::Say { text: short(text, 4000), kind: Kind::Important, done });
        }
    }

    /// Een chatantwoord wordt altijd voorgelezen, ook terwijl een dicteeropname nog openstaat
    /// (bij Live per pause blijft die sessie open; voorheen viel het antwoord dan stilletjes weg).
    /// De spraakthread wacht zelf netjes tot je uitgepraat bent, zodat de stem je niet midden in
    /// een zin onderbreekt. Met luidsprekers en barge-in uit dempt mute_while_talking de microfoon
    /// tijdens het voorlezen; met een headset mag barge-in de stem onderbreken.
    fn speak_chat_answer(&self, text: &str) {
        let sh = &self.shared;
        if agent::stopped() {
            return;
        }
        if sh.recording.load(Ordering::SeqCst) {
            sh.log("Chat answer is read aloud while dictation is still active".into());
        }
        self.say_chat(text, None);
    }

    /// Wacht tot de enige vraagslot vrij is; zo openen agent en chat nooit twee microfoons tegelijk.
    fn claim_question(&self, question: Question) -> bool {
        let start = Instant::now();
        loop {
            if agent::stopped() {
                return false;
            }
            if self.shared.set_question(question.clone()) {
                return true;
            }
            if start.elapsed() >= Duration::from_secs(180) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Spreek een chatantwoord en luister daarna naar één vervolgbericht.
    /// Getypt antwoord en stop gaan via dezelfde vraagstatus als bij de agent.
    fn chat_follow_up(&self, answer: &str) -> Reply {
        let sh = &self.shared;
        if !sh.dictating() {
            let wait_start = Instant::now();
            while sh.recording.load(Ordering::SeqCst) && wait_start.elapsed() < Duration::from_secs(8) {
                std::thread::sleep(Duration::from_millis(30));
            }
            if sh.recording.load(Ordering::SeqCst) {
                sh.log("Chat follow-up skipped because another recording is still active".into());
                return Reply::Silent;
            }
        }
        let question = Question {
            id: 0,
            text: "Your turn — speak or type a follow-up".into(),
            yes_no: false,
            owner: QuestionOwner::Chat,
            asked_at: Instant::now(),
        };
        if !self.claim_question(question) {
            return if agent::stopped() { Reply::Stopped } else { Reply::Silent };
        }
        let dictating = sh.dictating();
        if sh.recording.load(Ordering::SeqCst) && !dictating {
            sh.clear_question(QuestionOwner::Chat);
            sh.log("Chat follow-up skipped because another recording is active".into());
            sh.repaint();
            return Reply::Silent;
        }
        sh.repaint();
        let r = self.chat_follow_up_inner(answer, dictating);
        sh.clear_question(QuestionOwner::Chat);
        sh.repaint();
        r
    }

    fn chat_follow_up_inner(&self, answer: &str, dictating: bool) -> Reply {
        if self.cfg.chat_speak && !answer.trim().is_empty() && !agent::stopped() {
            let (tx, rx) = bounded::<()>(1);
            let spoken = short(answer, 4000);
            let generation = speech::generation();
            self.say_chat(&spoken, Some(tx));
            if self.cfg.mute_while_talking && !self.voice_barge_in() {
                let start = Instant::now();
                // Met demping wordt een lang antwoord uitgelezen; een headset kan onderbreken.
                let timeout = Duration::from_secs(60 + spoken.chars().count() as u64 / 10);
                loop {
                    if speech::generation() != generation {
                        // Stop speaking breekt alleen het voorlezen af; een continu gesprek luistert daarna verder.
                        break;
                    }
                    match rx.recv_timeout(Duration::from_millis(40)) {
                        Ok(()) => break,
                        Err(RecvTimeoutError::Disconnected) => break,
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                    if let Some(r) = self.clicked(false) {
                        self.hush();
                        return r;
                    }
                    if agent::stopped() {
                        self.hush();
                        return Reply::Stopped;
                    }
                    if start.elapsed() >= timeout {
                        self.hush();
                        return Reply::Silent;
                    }
                }
            }
        }
        if agent::stopped() {
            return Reply::Stopped;
        }
        if dictating {
            return self.wait_for_dictation_answer(false);
        }
        match self.listen(false, self.cfg.chat_silence_s) {
            Heard::Reply(r) => r,
            Heard::Audio(samples) => {
                if let Some(r) = self.clicked(false) {
                    return r;
                }
                let cfg = answer_cfg(&self.cfg, self.lang, false);
                let transcribed = api::transcribe(&cfg, audio::to_wav(&samples));
                if let Some(r) = self.clicked(false) {
                    return r;
                }
                match transcribed {
                    Ok(t) if plain(&t).chars().any(|c| c.is_alphanumeric()) => {
                        self.shared.log("Chat follow-up received".into());
                        interpret_with_config(&t, false, &self.cfg)
                    }
                    Ok(_) => Reply::Silent,
                    Err(e) => {
                        self.shared.log(format!("Transcription failed: {e}"));
                        Reply::Silent
                    }
                }
            }
            Heard::Nothing => Reply::Silent,
        }
    }
}

/// Aantal VAD-frames van 30 ms dat bij de ingestelde stilte hoort.
fn silence_frames(seconds: f32) -> u32 {
    (seconds.clamp(0.1, 30.0) * 1000.0 / 30.0).ceil() as u32
}

/// Instellingen om een antwoord te herkennen: de taal is al bekend (bij één woord is die lastig te
/// raden), en bij ja/nee ook de verwachte woorden.
fn answer_cfg(cfg: &Config, lang: Lang, yes_no: bool) -> Config {
    let mut c = cfg.clone();
    if c.language.trim().is_empty() {
        c.language = lang.code().into();
    }
    if yes_no {
        c.context_words = lang.pick("ja, hoor, nee, stop", "yes, no, stop").into();
    }
    c
}

fn interpret(text: &str, want_yes_no: bool) -> Reply {
    if is_stop(text) {
        return Reply::Stopped;
    }
    if want_yes_no {
        match yes_no(text) {
            Some(true) => return Reply::Yes,
            Some(false) => return Reply::No,
            None => {}
        }
    }
    Reply::Text(text.trim().to_string())
}

fn interpret_with_config(text: &str, want_yes_no: bool, cfg: &Config) -> Reply {
    if is_stop_with_config(text, cfg) {
        Reply::Stopped
    } else {
        interpret(text, want_yes_no)
    }
}

impl Host for Talk {
    fn log(&self, msg: String) {
        self.shared.log(msg);
    }

    fn lang(&self) -> Lang {
        self.lang
    }

    fn step(&self, n: u32, max: u32) {
        if let Some(j) = self.shared.job.lock().unwrap().as_mut() {
            j.step = Some((n, max));
        }
        self.shared.repaint();
    }

    fn plan(&self, text: &str) {
        if let Some(j) = self.shared.job.lock().unwrap().as_mut() {
            j.plan = text.to_string();
        }
        self.shared.log(format!("Plan:\n{text}"));
        self.shared.repaint();
    }

    fn think(&self, text: &str) {
        self.set_now(text);
        if self.cfg.talk == TalkLevel::All && !text.trim().is_empty() {
            self.say(text, Kind::Thought, None);
        }
    }

    fn tell(&self, text: &str) {
        self.set_now(text);
        if self.cfg.talk != TalkLevel::Off && !text.trim().is_empty() {
            self.say(text, Kind::Important, None);
        }
    }

    fn ask(&self, question: &str, yes_no: bool) -> Reply {
        let sh = &self.shared;
        sh.log(format!("AI asks: {question}"));
        // Laat je eerst uitpraten; een lopende dicteeropname levert daarna het antwoord.
        let t = Instant::now();
        while sh.user_is_talking() && t.elapsed() < Duration::from_secs(8) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let claimed = self.claim_question(Question { id: 0, text: question.into(), yes_no, owner: QuestionOwner::Agent, asked_at: Instant::now() });
        let r = if !claimed {
            if agent::stopped() { Reply::Stopped } else { Reply::Silent }
        } else if sh.recording.load(Ordering::SeqCst) && !sh.dictating() {
            sh.clear_question(QuestionOwner::Agent);
            sh.log("Agent question skipped because another recording is active".into());
            Reply::Silent
        } else {
            sh.repaint();
            let r = if sh.dictating() {
                self.ask_dictating_inner(question, yes_no)
            } else {
                self.ask_inner(question, yes_no)
            };
            if r == Reply::Stopped {
                stop_all(sh);
            }
            sh.clear_question(QuestionOwner::Agent);
            r
        };
        sh.log(match &r {
            Reply::Yes => "Answer: yes".into(),
            Reply::No => "Answer: no".into(),
            Reply::Text(t) => format!("Answer: {t}"),
            Reply::Silent => "No answer".into(),
            Reply::Stopped => "Stopped by you".into(),
        });
        r
    }
}

// ---------------------------------------------------------------- taken en wachtrij

#[derive(Clone, Debug, PartialEq)]
pub enum Job {
    /// Taak in meerdere stappen.
    Task(String),
    /// Eén klik, die moest wachten tot de vorige taak klaar was.
    Click(String, How),
    /// Losse stappen (toetsen, tekst, klikken) uit één zin, die moesten wachten.
    Steps(String, Vec<Piece>),
}

impl Job {
    fn text(&self) -> &str {
        match self {
            Job::Task(t) | Job::Click(t, _) | Job::Steps(t, _) => t,
        }
    }
}

#[derive(Default)]
pub struct Jobs {
    pub waiting: std::collections::VecDeque<Job>,
    /// Er loopt een thread die de wachtrij afwerkt.
    pub running: bool,
}

#[derive(Clone, Debug)]
struct ChatJob {
    text: String,
    continuous: bool,
    epoch: u64,
}

#[derive(Default)]
pub struct ChatJobs {
    waiting: std::collections::VecDeque<ChatJob>,
    running: bool,
}

impl ChatJobs {
    pub fn is_active(&self) -> bool {
        self.running || !self.waiting.is_empty()
    }
}

/// Beantwoord stop- en statusvragen voordat een jobvorm een agentscherm start.
fn handle_immediate_task(shared: &Arc<Shared>, cfg: &Config, text: &str) -> bool {
    if is_stop_with_config(text, cfg) {
        stop_all(shared);
        return true;
    }
    if !is_status_question(text) {
        return false;
    }
    let talk = Talk::new(shared, cfg, text);
    let l = talk.lang;
    let busy = shared.job.lock().unwrap().clone();
    let msg = status_text(l, busy.as_ref(), shared.waiting());
    shared.log(msg.clone());
    if cfg.talk != TalkLevel::Off {
        talk.say(&msg, Kind::Important, None);
    }
    true
}

/// Geef een taak op met de epoch van het oorspronkelijke acceptatiemoment.
/// "ben je klaar?" en "stop" worden meteen beantwoord, ook na een eerdere stop.
pub fn submit_at(shared: &Arc<Shared>, job: Job, epoch: u64) {
    let cfg = shared.cfg.read().unwrap().clone();
    let talk = Talk::new(shared, &cfg, job.text());
    let l = talk.lang;
    let busy = shared.job.lock().unwrap().clone();
    if let Job::Task(t) = &job {
        if handle_immediate_task(shared, &cfg, t) {
            return;
        }
    }
    {
        let mut jobs = shared.jobs.lock().unwrap();
        // Dezelfde lock als stop_all: een stop kan niet tussen deze controle en het
        // enqueueen komen, en een oude job kan zijn eigen epoch niet verversen.
        if agent::epoch_is_stopped(epoch) {
            drop(jobs);
            shared.log(format!("Skipped an older task because you stopped the agent: {}", job.text()));
            return;
        }
        jobs.waiting.push_back(job.clone());
        if !jobs.running {
            jobs.running = true;
            let sh = shared.clone();
            std::thread::spawn(move || worker(sh));
            if busy.is_none() {
                return;
            }
        }
    }
    shared.log(format!("Queued (still busy): {}", job.text()));
    if cfg.talk != TalkLevel::Off {
        let what = short(job.text(), 90);
        let msg = l.pick("Ik ben nog bezig. Hierna doe ik:", "I'm still busy. Next I'll do:");
        talk.say(&format!("{msg} {what}"), Kind::Important, None);
    }
}

fn status_text(l: Lang, busy: Option<&JobInfo>, waiting: usize) -> String {
    let Some(j) = busy else {
        return l.pick("Ik ben klaar. Zeg maar wat ik moet doen.", "I'm ready. Tell me what to do.").into();
    };
    let mut s = format!("{} {}.", l.pick("Ik ben nog bezig met:", "I'm still working on:"), short(&j.title, 90).trim_end_matches('.'));
    if !j.now.is_empty() {
        s.push_str(&format!(" {}", j.now));
    }
    if waiting > 0 {
        s.push_str(&format!(" {} {waiting}.", l.pick("Aantal taken in de wachtrij:", "Tasks waiting:")));
    }
    s
}

/// Stop de huidige taak en vergeet de wachtrij.
pub fn stop_all(shared: &Shared) {
    // De stem hoeft niet op worker- of wachtrijlocks te wachten.
    if let Some(tx) = shared.speech.get() {
        let _ = tx.send(SpeechCmd::Stop);
    }
    {
        let mut jobs = shared.jobs.lock().unwrap();
        jobs.waiting.clear();
        let mut chat_jobs = shared.chat_jobs.lock().unwrap();
        chat_jobs.waiting.clear();
        // Workers accepteren werk onder deze zelfde lock; zo kan geen nieuwe taak
        // tussen de stop en het legen van de wachtrij glippen.
        agent::request_stop();
    }
    shared.log("Stopping the AI…".into());
}

/// Voeg een gewoon chatbericht toe. De epoch voorkomt dat een oud bericht na een stop toch start.
pub fn submit_chat(shared: &Arc<Shared>, text: String, continuous: bool, epoch: u64) {
    let text = text.trim().to_string();
    if text.is_empty() {
        return;
    }
    let cfg = shared.cfg.read().unwrap().clone();
    if is_stop_with_config(&text, &cfg) {
        stop_all(shared);
        return;
    }
    {
        let mut jobs = shared.chat_jobs.lock().unwrap();
        if agent::epoch_is_stopped(epoch) {
            drop(jobs);
            shared.log("Skipped an older chat message because you stopped the AI".into());
            return;
        }
        jobs.waiting.push_back(ChatJob { text: text.clone(), continuous, epoch });
        if !jobs.running {
            jobs.running = true;
            let sh = shared.clone();
            std::thread::spawn(move || chat_worker(sh));
        }
    }
    *shared.chat_status.lock().unwrap() = "Waiting for the chat worker…".into();
    shared.repaint();
}

struct ChatActive(Arc<Shared>);

impl Drop for ChatActive {
    fn drop(&mut self) {
        self.0.chat_running.store(false, Ordering::SeqCst);
        self.0.chat_status.lock().unwrap().clear();
        self.0.repaint();
    }
}

fn chat_worker(shared: Arc<Shared>) {
    loop {
        let job = {
            let mut jobs = shared.chat_jobs.lock().unwrap();
            match jobs.waiting.pop_front() {
                Some(j) => j,
                None => {
                    jobs.running = false;
                    return;
                }
            }
        };
        if agent::epoch_is_stopped(job.epoch) {
            shared.log("Skipped a dequeued chat message because you stopped the AI".into());
            continue;
        }
        agent::run_with_epoch(job.epoch, || run_chat(&shared, job.text, job.continuous));
    }
}

fn run_chat(shared: &Arc<Shared>, first: String, continuous: bool) {
    let _active = ChatActive(shared.clone());
    shared.chat_running.store(true, Ordering::SeqCst);
    let cfg = shared.cfg.read().unwrap().clone();
    let talk = Talk::new_chat(shared, &cfg, &first);
    let mut next = Some((first, continuous));
    while let Some((text, continue_talking)) = next {
        if agent::stopped() {
            break;
        }
        if text.trim().is_empty() {
            break;
        }
        if is_stop_with_config(&text, &cfg) {
            stop_all(shared);
            break;
        }
        match chat::add_user(&shared.chat, &cfg, &text) {
            Ok(true) => {}
            Ok(false) => {
                let warning = "Chat message not sent: chat history could not be preserved; use Clear chat before saving new messages";
                *shared.chat_status.lock().unwrap() = warning.into();
                shared.log(warning.into());
                break;
            }
            Err(e) => {
                // Het bericht staat al in het geheugen; een mislukte schijfopslag mag de beurt niet verwerpen.
                shared.log(format!("Saving chat history failed: {e}"));
            }
        }
        if agent::stopped() {
            break;
        }
        *shared.chat_status.lock().unwrap() = "Thinking…".into();
        shared.repaint();
        // Nooit de history-lock vasthouden tijdens webzoeken of een API-verzoek.
        let snapshot = shared.chat.lock().unwrap().clone();
        let result = chat::respond(&cfg, &snapshot);
        if agent::stopped() {
            break;
        }
        match result {
            Ok(entry) => {
                let answer = entry.message.content.clone();
                if let Err(e) = chat::add_assistant(&shared.chat, &cfg, entry) {
                    shared.log(format!("Saving chat history failed: {e}"));
                }
                shared.log("Chat answer received".into());
                *shared.chat_status.lock().unwrap() = "Answer ready".into();
                shared.repaint();
                if !continue_talking {
                    if cfg.chat_speak && !agent::stopped() {
                        talk.speak_chat_answer(&answer);
                    }
                    break;
                }
                *shared.chat_status.lock().unwrap() = "Listening for your follow-up…".into();
                match talk.chat_follow_up(&answer) {
                    Reply::Text(t) if !t.trim().is_empty() => next = Some((t, true)),
                    Reply::Stopped => {
                        stop_all(shared);
                        break;
                    }
                    _ => break,
                }
            }
            Err(e) => {
                *shared.chat_status.lock().unwrap() = format!("Chat failed: {e}");
                shared.log("Chat request failed".into());
                break;
            }
        }
    }
}

fn worker(shared: Arc<Shared>) {
    loop {
        let job = {
            let mut jobs = shared.jobs.lock().unwrap();
            match jobs.waiting.pop_front() {
                Some(j) => {
                    // Stop en dequeuen gebruiken dezelfde lock. Alleen deze worker-thread
                    // krijgt de huidige epoch; een stop voor een oudere thread blijft geldig.
                    agent::accept_direct_action();
                    j
                }
                None => {
                    jobs.running = false;
                    return;
                }
            }
        };
        agent::run_queued(|| run_job(&shared, job));
    }
}

/// Voer een job synchroon uit op de bestaande worker-thread. Dit is bedoeld voor
/// agentstappen binnen een grotere reeks, niet voor een tweede onafhankelijke worker.
pub(crate) fn run_job(shared: &Arc<Shared>, job: Job) {
    if agent::stopped() {
        shared.log("Skipped a dequeued job because you stopped the agent".into());
        return;
    }
    let cfg = shared.cfg.read().unwrap().clone();
    if let Job::Task(t) = &job {
        if handle_immediate_task(shared, &cfg, t) {
            return;
        }
    }
    let task = match job {
        Job::Click(instr, how) => {
            click(shared, &cfg, &instr, how);
            return;
        }
        Job::Steps(said, mut pieces) => {
            let task = match pieces.last() {
                Some(Piece::Agent(t)) => Some(t.clone()),
                _ => None,
            };
            if task.is_some() {
                pieces.pop();
            }
            shared.set_job(Some(&said));
            engine::run_pieces(shared, &cfg, pieces);
            shared.set_job(None);
            match task {
                Some(t) => t,
                None => return,
            }
        }
        Job::Task(t) => t,
    };
    let talk = Talk::new(shared, &cfg, &task);
    let l = talk.lang;
    shared.set_job(Some(&task));
    let cursor_before = win::cursor_pos();
    let r = agent::run_agent(&cfg, &task, &talk);
    if agent::last_action_without_focus() {
        // Hover/scroll gaf geen focus. Ga terug naar de plek van vóór de taak, zodat dicteren
        // niet per ongeluk op het geïnspecteerde element klikt of in een verkeerd venster typt.
        win::set_cursor_pos(cursor_before.0, cursor_before.1);
        input::clear_placed();
    } else {
        input::mark_placed();
    }
    shared.set_job(None);
    let last = shared.waiting() == 0;
    let (mut msg, ok) = match r {
        Ok(s) => (s, true),
        Err(e) if e == agent::STOPPED => (l.pick("Oké, ik ben gestopt.", "Okay, I stopped.").to_string(), false),
        Err(e) => (format!("{} {}", l.pick("Het is niet gelukt.", "I couldn't do it."), short(&e, 220)), false),
    };
    shared.log(format!("Agent {}: {msg}", if ok { "finished" } else { "stopped" }));
    if last {
        if !msg.trim_end().ends_with(['.', '!', '?', '…']) {
            msg.push('.');
        }
        msg.push_str(l.pick(" Ik ben klaar voor de volgende taak.", " I'm ready for the next task."));
    }
    if cfg.beeps {
        if ok { win::chime() } else { win::beep(300, 200) }
    }
    talk.tell(&msg);
}

/// Eén AI-klik, met praten en statusvenster.
pub fn click(shared: &Arc<Shared>, cfg: &Config, instruction: &str, how: How) {
    if agent::stopped() {
        shared.log(format!("Skipped an older AI click because you stopped the agent: {}", short(instruction, 90)));
        return;
    }
    let talk = Talk::new(shared, cfg, instruction);
    let l = talk.lang;
    shared.set_job(Some(instruction));
    let r = agent::ai_click(cfg, instruction, how.button().0, how.button().1, &talk);
    match r {
        Ok(()) => talk.think(l.pick("Gelukt.", "Done.")),
        Err(e) if e == agent::STOPPED => talk.tell(l.pick("Oké, ik doe niets.", "Okay, I won't do anything.")),
        Err(e) => {
            shared.log(format!("AI click failed: {e}"));
            talk.tell(&format!("{} {}", l.pick("Die klik is niet gelukt.", "That click didn't work."), short(&e, 200)));
        }
    }
    shared.set_job(None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_is_strict() {
        for t in ["Ja.", "ja hoor", "Yes, go ahead.", "Oké, doe maar.", "Prima!", "sure"] {
            assert_eq!(yes_no(t), Some(true), "{t}");
        }
        for t in ["Nee.", "nee, niet doen", "No!", "doe maar niet", "don't do it", "ja nee wacht"] {
            assert_eq!(yes_no(t), Some(false), "{t}");
        }
        for t in ["Ja maar verander eerst de naam van het bestand", "de blauwe knop", "nee ik bedoel de knop rechts bovenin", ""] {
            assert_eq!(yes_no(t), None, "{t}");
        }
        assert_eq!(interpret("Stop maar.", true), Reply::Stopped);
        assert_eq!(interpret("Ja", false), Reply::Text("Ja".into()));
    }

    #[test]
    fn language_and_status() {
        assert_eq!(Lang::guess("klik op Friends and Chat"), Some(Lang::Nl));
        assert_eq!(Lang::guess("click on the settings button"), Some(Lang::En));
        assert_eq!(Lang::guess("Spotify"), None);
        assert!(is_status_question("Ben je nog bezig?"));
        assert!(is_status_question("hey, are you done yet?"));
        assert!(!is_status_question("maak een document over wat ben je aan het doen en stuur het naar Jan"));
        assert!(is_stop("Laat maar."));
        assert!(is_stop("Stop task."));
        assert!(is_stop("stop speech control"));
        assert!(is_stop("stop speechcontrol"));
        assert!(is_stop("stop voice control"));
        assert!(is_stop("stop voicecontrol"));
        assert!(is_stop("stop chat"));
        assert!(!is_stop("stop chatging"));
        assert!(is_stop("stop de taak"));
        assert!(!is_stop("stop de muziek in Spotify"));
        assert!(!is_stop("stop the music in Spotify"));
    }

    #[test]
    fn headphone_barge_in_overrides_answer_microphone_muting() {
        let shared = Arc::new(Shared::default());
        let cfg = Config { mute_while_talking: true, dictation_barge_in: true, ..Config::default() };
        assert!(Talk::new_chat(&shared, &cfg, "chat").voice_barge_in());
        let muted = Config { dictation_barge_in: false, ..cfg };
        assert!(!Talk::new_chat(&shared, &muted, "chat").voice_barge_in());
    }

    #[test]
    fn chat_silence_threshold_uses_thirty_ms_frames() {
        assert_eq!(silence_frames(1.2), 40);
        assert_eq!(silence_frames(2.0), 67);
        assert_eq!(silence_frames(0.5), 17);
        assert_eq!(silence_frames(0.0), 4, "invalid zero values stay bounded");
    }

    #[test]
    fn configured_stop_words_apply_to_answers_and_chat() {
        let mut cfg = Config::default();
        cfg.stop_word = "stop dictating".into();
        assert!(is_stop_with_config("Stop dictating.", &cfg));
        assert!(!is_stop_with_config("stop dictating now", &cfg), "only the exact configured phrase stops");
        assert_eq!(interpret_with_config("stop dictating", false, &cfg), Reply::Stopped);
        assert_eq!(interpret_with_config("stop chat", false, &cfg), Reply::Stopped);
        assert_eq!(interpret_with_config("hello", false, &cfg), Reply::Text("hello".into()));
        assert!(is_recording_stop("stop speechcontrol", &cfg));
        assert!(is_recording_stop("stop voice control", &cfg));
        assert!(is_recording_stop("stop voicecontrol", &cfg));
        assert!(is_recording_stop("stop dictating", &cfg));
        assert!(!is_recording_stop("stop task", &cfg));
        assert!(!is_recording_stop("stop chat", &cfg));
    }

    #[test]
    fn dictated_answers_complete_agent_and_chat_questions() {
        let _lock = crate::agent::STOP_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let shared = Arc::new(Shared::default());
        shared.recording.store(true, Ordering::SeqCst);
        let cfg = Config { talk: TalkLevel::Off, chat_speak: false, ..Config::default() };
        *shared.cfg.write().unwrap() = cfg.clone();
        let wait_for_question = |owner| {
            for _ in 0..100 {
                if shared.question.lock().unwrap().as_ref().is_some_and(|q| q.owner == owner) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("question was not claimed");
        };

        let agent_talk = Talk::new(&shared, &cfg, "task");
        let agent = std::thread::spawn(move || agent_talk.ask("Continue?", true));
        wait_for_question(QuestionOwner::Agent);
        assert!(shared.answer_question(QuestionOwner::Agent, "yes".into()));
        assert_eq!(agent.join().unwrap(), Reply::Yes);
        assert!(shared.question.lock().unwrap().is_none());

        let chat_talk = Talk::new_chat(&shared, &cfg, "chat");
        let chat = std::thread::spawn(move || chat_talk.chat_follow_up("answer"));
        wait_for_question(QuestionOwner::Chat);
        assert!(shared.answer_question(QuestionOwner::Chat, "follow up".into()));
        assert_eq!(chat.join().unwrap(), Reply::Text("follow up".into()));
        assert!(shared.question.lock().unwrap().is_none());
        assert!(!shared.your_turn.load(Ordering::SeqCst));
    }

    #[test]
    fn status_questions_are_answered_without_starting_a_job() {
        let shared = Arc::new(Shared::default());
        let cfg = Config { talk: TalkLevel::Off, ..Config::default() };
        assert!(handle_immediate_task(&shared, &cfg, "are you done?"));
        assert!(!shared.jobs.lock().unwrap().running);
        assert!(shared.log.lock().unwrap().iter().any(|line| line.contains("I'm ready")));
    }

    /// Spreek korte antwoorden uit met de Mistral-stem en laat ze weer herkennen (geen microfoon, geen geluid).
    #[test]
    #[ignore]
    fn short_answers_are_understood() {
        let cfg = answer_cfg(&Config::load(), Lang::Nl, true);
        let cases = [
            ("Ja.", Reply::Yes),
            ("Ja hoor.", Reply::Yes),
            ("Doe maar.", Reply::Yes),
            ("Nee.", Reply::No),
            ("Nee, niet doen.", Reply::No),
            ("Stop maar.", Reply::Stopped),
            ("De blauwe knop rechtsboven.", Reply::Text(String::new())),
        ];
        std::thread::scope(|s| {
            let hs: Vec<_> = cases
                .iter()
                .map(|(say, want)| {
                    let cfg = &cfg;
                    s.spawn(move || {
                        let wav = api::mistral_speech(cfg, say).map(win::fix_wav_header).unwrap();
                        let t = Instant::now();
                        let heard = api::transcribe(cfg, wav).unwrap();
                        let got = interpret(&heard, true);
                        let ok = std::mem::discriminant(&got) == std::mem::discriminant(want);
                        format!("{} {say:?} -> {heard:?} -> {got:?} ({} ms)", if ok { "✓" } else { "✗" }, t.elapsed().as_millis())
                    })
                })
                .collect();
            for h in hs {
                println!("  {}", h.join().unwrap());
            }
        });
    }

    /// Gedachten, een vraag en een antwoord via een knop, met de echte stem-thread (zonder geluid).
    /// Laat ook het statusvenster zien en bewaart daar plaatjes van in $SPRAAK_TEST_DIR
    /// (met SPRAAK_OVERLAY_VISIBLE=1, anders staat het terecht niet op de screenshot).
    #[test]
    #[ignore]
    fn conversation() {
        win::set_dpi_aware();
        let shared = Arc::new(Shared::default());
        let cfg = Config::load();
        *shared.cfg.write().unwrap() = cfg.clone();
        let _ = shared.speech.set(crate::speech::start(shared.clone()));
        let (panel_tx, _panel_rx) = crossbeam_channel::unbounded();
        crate::panel::start(shared.clone(), panel_tx);
        let t0 = Instant::now();
        // Meekijken: wanneer klinkt er een stem, en is de microfoon dan gedempt?
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watcher = {
            let (sh, cfg, done) = (shared.clone(), cfg.clone(), done.clone());
            std::thread::spawn(move || {
                let (mut was, mut leaks) = (false, 0);
                while !done.load(Ordering::SeqCst) {
                    let on = sh.speaking();
                    if on != was {
                        println!("  {:>5} ms  voice {}", t0.elapsed().as_millis(), if on { "starts" } else { "ends" });
                        was = on;
                    }
                    if on && !sh.mic_muted(&cfg) && sh.speaking() {
                        leaks += 1;
                    }
                    if on && sh.your_turn.load(Ordering::SeqCst) {
                        println!("  !! listening while talking");
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                leaks
            })
        };
        let snap = |name: &str| {
            std::thread::sleep(Duration::from_millis(250));
            let (x, y) = win::cursor_pos();
            let m = xcap::Monitor::from_point(x, y).unwrap();
            let img = m.capture_image().unwrap();
            let (w, h) = (img.width(), img.height());
            let cut = xcap::image::imageops::crop_imm(&img, w / 2 - w / 6, h - h / 3, w / 3, h / 3).to_image();
            cut.save(format!("{}/panel_{name}.png", std::env::var("SPRAAK_TEST_DIR").unwrap())).unwrap();
        };
        snap("1_ready");
        shared.set_job(Some("open Steam en stuur Yorick een bericht"));
        let talk = Talk::new(&shared, &cfg, "open Steam en stuur Yorick een bericht");
        talk.tell("Oké, ik ga aan de slag: open Steam.");
        talk.step(1, 15);
        talk.think("Deze gedachte is al oud en hoor je dus niet.");
        talk.step(3, 15);
        talk.think("Ik zie Steam openstaan en klik nu op Friends and Chat.");
        std::thread::sleep(Duration::from_millis(1200));
        snap("2_busy");
        let r = std::thread::scope(|s| {
            let h = s.spawn(|| talk.ask("Ik zie twee Yoricks. Bedoel je Santa Yorick?", true));
            while !shared.your_turn.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(20));
            }
            println!("  {:>5} ms  listening for the answer", t0.elapsed().as_millis());
            snap("3_asking");
            shared.answer_question(QuestionOwner::Agent, "yes".into());
            h.join().unwrap()
        });
        println!("  {:>5} ms  reply {r:?}", t0.elapsed().as_millis());
        assert_eq!(r, Reply::Yes);
        talk.think("Het bericht is verstuurd.");
        shared.set_job(None);
        snap("4_done");
        std::thread::sleep(Duration::from_secs(3));
        done.store(true, Ordering::SeqCst);
        println!("  mic open while the voice was on: {} samples", watcher.join().unwrap());
    }

    #[test]
    fn plan_status_preserves_numbered_lines() {
        let shared = Arc::new(Shared::default());
        shared.set_job(Some("task"));
        let talk = Talk::new(&shared, &Config::default(), "task");
        let plan = "1. Open the document\n2. Press f11\n3. Write the poem";
        talk.plan(plan);
        assert_eq!(shared.job.lock().unwrap().as_ref().unwrap().plan, plan);
        assert!(shared.status().body.contains(plan));
        shared.set_job(None);
    }

    #[test]
    fn status_sentences() {
        let j = JobInfo { title: "open Steam.".into(), now: "Ik klik op Friends.".into(), plan: String::new(), step: None, since: Instant::now() };
        assert_eq!(status_text(Lang::Nl, Some(&j), 2), "Ik ben nog bezig met: open Steam. Ik klik op Friends. Aantal taken in de wachtrij: 2.");
        assert!(status_text(Lang::En, None, 0).starts_with("I'm ready"));
        assert_eq!(short("een twee drie vier", 10), "een twee…");
    }
}
