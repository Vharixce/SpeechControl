//! AI-klik en agent (zoals OpenAI Skydive): screenshot -> vision-model -> actie -> controleren.

use crate::config::{Config, InsertTarget, MouseButton};
use crate::talk::{Lang, short};
use crate::uia::{Source, UiElement};
use crate::{api, detect, history, input, vision, win};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use xcap::image::{RgbaImage, imageops};

/// Breedte waarop screenshots naar het model gaan.
const SEND_W: u32 = 1280;

pub static RUNNING: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
/// Er is maar één muis: AI-klikken en agent-taken wachten op elkaar.
static MOUSE: Mutex<()> = Mutex::new(());

/// Foutmelding als de gebruiker zelf gestopt is (geen echte fout).
pub const STOPPED: &str = "Stopped by you";
/// Hoe vaak de AI hooguit iets mag vragen.
const MAX_ASKS_CLICK: u32 = 2;
const MAX_ASKS_TASK: u32 = 4;

/// Antwoord op een vraag van de AI.
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Yes,
    No,
    Text(String),
    /// Niets gehoord of overgeslagen.
    Silent,
    /// "stop", "laat maar" of de stopknop.
    Stopped,
}

/// Hoe de agent met de gebruiker praat (zie talk.rs; in tests een nagemaakte gebruiker).
pub trait Host {
    fn log(&self, msg: String);
    fn lang(&self) -> Lang;
    /// De agent begint aan stap `n` van hooguit `max` (voor het statusvenster).
    fn step(&self, _n: u32, _max: u32) {}
    /// Hardop denken; mag vervallen als er alweer iets nieuwers is.
    fn think(&self, text: &str);
    /// Iets dat je zeker moet horen.
    fn tell(&self, text: &str);
    /// Stel een vraag en wacht op het antwoord.
    fn ask(&self, question: &str, yes_no: bool) -> Reply;
}

/// Zolang dit bestaat is de AI met muis en toetsenbord bezig.
struct Busy(#[allow(dead_code)] MutexGuard<'static, ()>);

impl Busy {
    fn new() -> Self {
        let g = MOUSE.lock().unwrap_or_else(|e| e.into_inner());
        STOP.store(false, Ordering::SeqCst);
        RUNNING.store(true, Ordering::SeqCst);
        Busy(g)
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

pub fn stopped() -> bool {
    STOP.load(Ordering::SeqCst)
}

/// Een gevonden element.
#[derive(Clone, Debug)]
struct Hit {
    /// Lokaal punt op de screenshot.
    at: (i32, i32),
    desc: String,
    /// Onwaar als het model eigenlijk gokt.
    sure: bool,
}

/// Naam om uit te spreken: `button "Play"` -> `Play`, `icon (gear)` -> `gear`.
fn spoken(desc: &str) -> String {
    let inner = match (desc.find('"'), desc.rfind('"')) {
        (Some(a), Some(b)) if b > a + 1 => &desc[a + 1..b],
        _ => desc.strip_prefix("icon (").and_then(|d| d.strip_suffix(')')).unwrap_or(desc),
    };
    short(inner, 60)
}

pub fn request_stop() {
    STOP.store(true, Ordering::SeqCst);
}

pub fn is_running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

struct Shot {
    img: RgbaImage,
    /// Linkerbovenhoek van het scherm in schermcoördinaten.
    origin: (i32, i32),
}

/// Screenshot van het scherm waar het punt (x, y) op ligt.
fn capture_at(x: i32, y: i32) -> Result<Shot, String> {
    let m = match xcap::Monitor::from_point(x, y) {
        Ok(m) => m,
        Err(_) => xcap::Monitor::all()
            .map_err(|e| format!("Screenshot failed: {e}"))?
            .into_iter()
            .next()
            .ok_or("No screen found")?,
    };
    let img = m.capture_image().map_err(|e| format!("Screenshot failed: {e}"))?;
    Ok(Shot { img, origin: (m.x().unwrap_or(0), m.y().unwrap_or(0)) })
}

fn parse_json(s: &str) -> Option<Value> {
    let a = s.find('{')?;
    let b = s.rfind('}')?;
    serde_json::from_str(&s[a..=b]).ok()
}

fn num(v: &Value, k: &str) -> Option<f64> {
    match v.get(k)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

/// Tekst voor een "type"-actie; modellen gebruiken soms een andere sleutelnaam.
fn type_text(v: &Value) -> String {
    for k in ["text_to_type", "text", "value", "content", "input", "string"] {
        let t = text(v, k);
        if !t.is_empty() {
            return t;
        }
    }
    let t = text(v, "type");
    if t != "type" { t } else { String::new() }
}

fn truthy(v: &Value, k: &str) -> bool {
    match v.get(k) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

const ASSISTANT_NOTE: &str = "A small window titled \"SpeechControl\" is the voice assistant itself: never interact with it.";

/// Coördinaten van het model (in het verkleinde beeld) naar lokale schermpixels.
fn to_local(v: &Value, scale: f32, shot: &Shot) -> Option<(i32, i32)> {
    let x = (num(v, "x")? as f32 * scale).round() as i32;
    let y = (num(v, "y")? as f32 * scale).round() as i32;
    Some((x.clamp(0, shot.img.width() as i32 - 1), y.clamp(0, shot.img.height() as i32 - 1)))
}

fn verify(cfg: &Config, before_marked: &RgbaImage, after: &RgbaImage, goal: &str, lang: Lang) -> Result<(bool, String), String> {
    let prompt = format!(
        "Image 1 shows a computer screen BEFORE a mouse click; the red circle marks exactly where the click happened. \
         Image 2 shows the screen about one second AFTER the click. The goal was: \"{goal}\" (may be Dutch or English). \
         Judge whether the red circle is on the intended element and/or image 2 shows the expected result. \
         Answer with ONLY a JSON object: {{\"success\": true, \"reason\": \"one short sentence in {lang}, to be read aloud to the user\"}}.",
        lang = lang.name()
    );
    let (b, _) = vision::scaled(before_marked, SEND_W);
    let (a, _) = vision::scaled(after, SEND_W);
    // Controleren is een makkelijke vraag: daarvoor is het snelle model genoeg (en het heeft een ruimere limiet).
    let ans = api::vision_with(cfg, cfg.check_model(), &prompt, &[vision::jpeg(&b, 80), vision::jpeg(&a, 80)])?;
    let v = parse_json(&ans).ok_or_else(|| format!("Unclear verification answer: {ans}"))?;
    Ok((truthy(&v, "success"), text(&v, "reason")))
}

/// "click on ...": zoek het element, klik, en controleer met een tweede screenshot.
/// Twijfelt de AI of vindt hij niets, dan vraagt hij het (als dat aan staat).
pub fn ai_click(cfg: &Config, instruction: &str, button: MouseButton, double: bool, host: &dyn Host) -> Result<(), String> {
    let _busy = Busy::new();
    let hid = history::start("AI click", instruction, cfg.save_screenshots);
    let cfg = &cfg.for_vision();
    let r = ai_click_inner(cfg, instruction, button, double, host, hid);
    match &r {
        Ok(msg) => history::finish(hid, msg),
        Err(e) => history::finish(hid, &format!("✗ {e}")),
    }
    r.map(|m| host.log(m))
}

/// Opdracht met de extra uitleg van de gebruiker erbij.
fn explained(instruction: &str, answer: &str) -> String {
    format!("{instruction} (the user explained: {answer})")
}

fn ai_click_inner(
    cfg: &Config,
    instruction: &str,
    button: MouseButton,
    double: bool,
    host: &dyn Host,
    hid: u64,
) -> Result<String, String> {
    win::wait_modifiers_released();
    let l = host.lang();
    let (cx, cy) = win::cursor_pos();
    // Hoeveel klikken hij zelf mag proberen; een antwoord van jou geeft er één bij
    let mut clicks_left = if cfg.ai_retry && cfg.ai_verify { 2 } else { 1 };
    let mut asks_left = if cfg.agent_ask { MAX_ASKS_CLICK } else { 0 };
    let mut target = instruction.to_string();
    let mut feedback = String::new();
    // Screenshot + gevonden vakken voor de volgende poging (al gemaakt tijdens de controle).
    let mut ready: Option<(Shot, Vec<UiElement>)> = None;
    host.think(&format!("{} {}.", l.pick("Ik zoek:", "Looking for:"), short(instruction, 90).trim_end_matches('.')));
    for attempt in 1..=6 {
        if stopped() {
            return Err(STOPPED.into());
        }
        host.log(format!("AI click: looking for \"{target}\"…"));
        let (shot, els) = match ready.take() {
            Some(x) => x,
            None => {
                let shot = capture_at(cx, cy)?;
                let els = detect::screen_elements(&shot.img, shot.origin, cfg.screen_ocr);
                (shot, els)
            }
        };
        let deadline = Instant::now() + Duration::from_secs(cfg.find_timeout_s.max(1) as u64);
        let hit = locate_with(cfg, &shot, &els, true, &target, &feedback, hid, attempt, deadline)?;
        if stopped() {
            return Err(STOPPED.into());
        }
        // Zoeken duurde te lang zonder resultaat: opgeven in plaats van eind doorgaan met zoomen en raden
        if hit.is_none() && Instant::now() >= deadline {
            let t = short(instruction, 90);
            let t = t.trim_end_matches('.');
            return Err(l.pick(
                &format!("Ik kon \"{t}\" niet binnen {} seconden vinden, dus ik geef het op.", cfg.find_timeout_s),
                &format!("I couldn't find \"{t}\" within {} seconds, so I give up.", cfg.find_timeout_s),
            ).into());
        }
        // Niet gevonden, of alleen een gok: vraag het in plaats van zomaar ergens op te klikken
        let question = match &hit {
            None => Some((format!("{} {}. {}", l.pick("Ik kan dit niet vinden:", "I can't find this:"), short(instruction, 90).trim_end_matches('.'),
                l.pick("Hoe ziet het eruit, of hoe heet het precies?", "What does it look like, or what is it called exactly?")), false)),
            Some(h) if !h.sure => Some((format!("{} {}?", l.pick("Ik weet het niet zeker. Bedoel je", "I'm not sure. Do you mean"), spoken(&h.desc)), true)),
            Some(_) => None,
        };
        if let Some((q, yes_no)) = question {
            history::add_image(hid, &format!("Attempt {attempt}: {}", if yes_no { "not sure" } else { "not found" }), &shot.img);
            if asks_left == 0 {
                if hit.is_none() {
                    return Err(format!("{} {instruction}", l.pick("Niet gevonden op het scherm:", "Not found on screen:")));
                }
            } else {
                asks_left -= 1;
                let mut reply = host.ask(&q, yes_no);
                if reply == Reply::No {
                    if let Some(h) = &hit {
                        feedback = format!("NOTE: the user says it is NOT {}.", h.desc);
                    }
                    reply = host.ask(l.pick("Wat bedoel je dan?", "What do you mean then?"), false);
                }
                match reply {
                    Reply::Yes => {}
                    Reply::Text(t) => {
                        target = explained(instruction, &t);
                        host.think(l.pick("Oké, ik kijk nog een keer.", "Okay, I'll look again."));
                        continue;
                    }
                    Reply::Stopped => return Err(STOPPED.into()),
                    Reply::No | Reply::Silent => {
                        return Err(l.pick("Ik wist niet zeker wat je bedoelde, dus ik heb niets aangeklikt.",
                            "I wasn't sure what you meant, so I didn't click anything.").into());
                    }
                }
            }
        }
        let Some(Hit { at: local, desc: element, .. }) = hit else { continue };
        let mut before = shot.img.clone();
        vision::draw_marker(&mut before, local.0, local.1);
        history::add_image(hid, &format!("Attempt {attempt}: before (red = click)"), &before);
        let (ax, ay) = (shot.origin.0 + local.0, shot.origin.1 + local.1);
        host.log(format!("Clicking \"{element}\" at ({ax}, {ay})"));
        test_guard(win::root_at(ax, ay))?;
        input::click_at(ax, ay, button, double)?;
        clicks_left -= 1;
        if !cfg.ai_verify {
            return Ok(format!("✓ Clicked \"{element}\" (not verified)"));
        }
        std::thread::sleep(Duration::from_millis(1000));
        let after = capture_at(ax, ay)?;
        history::add_image(hid, &format!("Attempt {attempt}: after"), &after.img);
        // Terwijl de AI controleert, alvast de vakken zoeken voor een eventuele nieuwe poging.
        let again = clicks_left > 0;
        let (checked, els_after) = std::thread::scope(|s| {
            let pre = again.then(|| s.spawn(|| detect::screen_elements(&after.img, after.origin, cfg.screen_ocr)));
            let r = verify(cfg, &before, &after.img, &format!("click on {target}"), l);
            (r, pre.and_then(|h| h.join().ok()))
        });
        let (ok, reason) = checked?;
        if ok {
            return Ok(format!("✓ Verified: {reason}"));
        }
        host.log(format!("✗ Verification failed: {reason}"));
        feedback = format!(
            "NOTE: a previous attempt clicked on \"{element}\", but that was wrong: {reason}. Choose a different, better matching element."
        );
        if clicks_left > 0 {
            host.think(&format!("{} {}", l.pick("Dat was niet goed.", "That wasn't right."), l.pick("Ik probeer iets anders.", "I'll try something else.")));
            if let Some(e) = els_after {
                ready = Some((after, e));
            }
            continue;
        }
        if asks_left == 0 {
            return Err(reason);
        }
        asks_left -= 1;
        match host.ask(&format!("{reason} {}", l.pick("Waar moet ik dan op klikken?", "What should I click instead?")), false) {
            Reply::Text(t) => {
                target = explained(instruction, &t);
                clicks_left = 1;
            }
            Reply::Stopped => return Err(STOPPED.into()),
            _ => return Err(reason),
        }
    }
    Err(l.pick("Ik kon de klik niet bevestigen.", "I could not verify the click.").into())
}

/// Alleen in tests: weiger acties buiten het testvenster "TargetTest".
#[cfg(test)]
pub fn test_guard(h: isize) -> Result<(), String> {
    let mut buf = [0u16; 64];
    let n = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW(h as _, buf.as_mut_ptr(), 64) };
    let title = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
    if title == "TargetTest" { Ok(()) } else { Err(format!("TEST GUARD: refusing to act on window '{title}'")) }
}
#[cfg(not(test))]
pub fn test_guard(_h: isize) -> Result<(), String> {
    Ok(())
}

/// Agent: voer een taak in meerdere stappen uit. Geeft een samenvatting terug.
pub fn run_agent(cfg: &Config, task: &str, host: &dyn Host) -> Result<String, String> {
    let _busy = Busy::new();
    let hid = history::start("Agent", task, cfg.save_screenshots);
    let cfg = &cfg.for_vision();
    let r = confirm_task(cfg, task, host).and_then(|task| agent_loop(cfg, &task, host, hid));
    match &r {
        Ok(s) => history::finish(hid, &format!("✓ {s}")),
        Err(e) => history::finish(hid, &format!("✗ {e}")),
    }
    r
}

/// Herhaal de taak, en vraag eventueel eerst om een "ja". Geeft de (verbeterde) taak terug.
fn confirm_task(cfg: &Config, task: &str, host: &dyn Host) -> Result<String, String> {
    let l = host.lang();
    let brief = |t: &str| short(t, 160).trim_end_matches('.').to_string();
    if !cfg.agent_confirm_start {
        if cfg.agent_repeat {
            host.tell(&format!("{} {}.", l.pick("Oké, ik ga aan de slag:", "Okay, I'm on it:"), brief(task)));
        }
        return Ok(task.to_string());
    }
    let mut task = task.to_string();
    for _ in 0..3 {
        let q = format!("{} {}. {}", l.pick("Ik heb verstaan:", "I understood:"), brief(&task), l.pick("Klopt dat?", "Is that right?"));
        let mut reply = host.ask(&q, true);
        if reply == Reply::No {
            reply = host.ask(l.pick("Wat moet ik dan doen?", "What should I do then?"), false);
            if let Reply::Text(t) = reply {
                task = t;
                continue;
            }
        }
        match reply {
            Reply::Yes => return Ok(task),
            Reply::Text(t) => task = format!("{task}. {t}"),
            _ => return Err(STOPPED.into()),
        }
    }
    Err(STOPPED.into())
}

/// Wat het model als volgende stap koos.
struct Decision {
    v: Value,
    /// Er zijn genummerde vakken meegestuurd (dus "id" is geldig).
    with_marks: bool,
    scale: f32,
}

/// Eén AI-vraag: hoe staat het ervoor en wat is de volgende stap? Doet zelf niets op het scherm.
#[allow(clippy::too_many_arguments)]
fn decide(
    cfg: &Config,
    shot: &Shot,
    els: &[UiElement],
    task: &str,
    past: &[String],
    step: u32,
    may_ask: bool,
    lang: Lang,
) -> Result<Decision, String> {
    let (small, scale) = vision::scaled(&shot.img, SEND_W);
    // Genummerde vakken meesturen: dan kiest de AI bij een klik meteen het vak (één AI-vraag in plaats van twee).
    let with_marks = els.len() >= 3;
    let (marked, list) = if with_marks {
        let o = shot.origin;
        let to_view = move |r: (i32, i32, i32, i32)| {
            (((r.0 - o.0) as f32 / scale) as i32, ((r.1 - o.1) as f32 / scale) as i32, (r.2 as f32 / scale) as i32, (r.3 as f32 / scale) as i32)
        };
        draw_marks(&small, els, &to_view, false)
    } else {
        (small.clone(), String::new())
    };
    let (w, h) = (small.width(), small.height());
    let screen_text = if with_marks {
        format!(
            "You get two images of the same screen, each exactly {w}x{h} pixels: image 1 is the plain screenshot, image 2 shows \
             numbered boxes around things that can be clicked (blue = elements Windows reports, with names; yellow = text read \
             from the screen; magenta = icons found visually, without name). Coordinates are pixels in these images, origin top-left. {ASSISTANT_NOTE}\n\
             Box list (number: type \"name\" at (x, y) center):\n{list}\n"
        )
    } else {
        format!(
            "You see a screenshot of the current screen, exactly {w}x{h} pixels; coordinates are pixels in THIS image, origin top-left. {ASSISTANT_NOTE}\n"
        )
    };
    let id_rule = if with_marks {
        "For click actions, \"id\" is the number of the box to click. Yellow/\"text\" boxes are only labels: when the target is \
         an icon, button or tab, choose that button/tab/icon itself. If no box is the target, leave out \"id\" (the \"target\" \
         description is then used to search more closely).\n"
    } else {
        ""
    };
    let (ask_form, ask_rule) = if may_ask {
        (
            "{\"thought\": \"...\", \"action\": \"ask\", \"question\": \"one short, concrete question\"}\n",
            "Use \"ask\" when only the user can help: what they named is not on the screen and there is no obvious way to get to it, \
             several things match equally well, or information is missing (which file, which person, what text). Text you type must come from the task \
             or from an answer of the user: personal details (name, address, phone number, password) and the content of a message are \
             NEVER guessed or derived from file paths, account names or other things on the screen; ask for them before you start. \
             Name the options you see in the question. The task was dictated, so names may be misheard: if a name does not exist on the screen but something \
             that sounds similar does, use that, and ask if you are not sure. Never guess with a click that opens, starts or changes \
             something the user may not want. Do NOT ask about things you can find out yourself by looking, opening a menu, searching \
             or scrolling, and do not ask for permission for normal steps.\n",
        )
    } else {
        ("", "")
    };
    let previous = if past.is_empty() { "none".to_string() } else { past.join("\n") };
    let prompt = format!(
        "You are a computer-use agent that controls a Windows PC with mouse and keyboard for the user.\n\
         The user's task (may be Dutch or English): \"{task}\"\n\
         {screen_text}\
         Previous actions (step {step} of max {max}):\n{previous}\n\n\
         First check on the screenshot whether the previous action worked. Then decide the single next action.\n\
         Answer with ONLY one JSON object, exactly in one of these forms:\n\
         {{\"thought\": \"...\", \"action\": \"click\", \"id\": 12, \"target\": \"precise visual description of the element, e.g. the blue Send arrow button at the bottom right of the chat panel\", \"sensitive\": false}}\n\
         (\"action\" may also be \"double_click\" or \"right_click\")\n\
         {{\"thought\": \"...\", \"action\": \"type\", \"text_to_type\": \"the exact text to type\", \"sensitive\": false}}\n\
         {{\"thought\": \"...\", \"action\": \"key\", \"keys\": \"ctrl+a\", \"sensitive\": false}}   (e.g. enter, tab, ctrl+s, alt+tab, win, backspace)\n\
         {{\"thought\": \"...\", \"action\": \"scroll\", \"x\": 640, \"y\": 400, \"amount\": 5, \"sensitive\": false}}   (amount in wheel notches, positive = down)\n\
         {{\"thought\": \"...\", \"action\": \"wait\", \"ms\": 1000}}\n\
         {ask_form}\
         {{\"thought\": \"...\", \"action\": \"done\", \"summary\": \"what was achieved\"}}\n\
         {{\"thought\": \"...\", \"action\": \"fail\", \"reason\": \"why it cannot be done\"}}\n\
         \"thought\" is read aloud to the user while you work: one natural spoken sentence of at most 15 words, first person, saying what \
         you see or do now and why. If the previous action did not work, say so. No box numbers, coordinates or key codes. \
         Write \"thought\", \"question\", \"summary\" and \"reason\" in {lang}; summary and reason are also read aloud, so keep them to one or two sentences.\n\
         \"sensitive\" is true if the action sends a message or email, posts, buys, pays, deletes, or cannot be undone.\n\
         {ask_rule}\
         Tips: typing goes into the focused field, so click the field first. To replace existing text: click the field, \
         press ctrl+a, then type. If an action did not work, try a different approach instead of repeating it.\n\
         {id_rule}\
         Do exactly one action per answer. When the task is complete, answer done.",
        max = cfg.agent_max_steps,
        lang = lang.name()
    );
    let mut images = vec![vision::jpeg(&small, 85)];
    if with_marks {
        images.push(vision::jpeg(&marked, 85));
    }
    let ans = api::vision(cfg, &prompt, &images)?;
    let v = parse_json(&ans).ok_or_else(|| format!("The AI gave no usable answer: {ans}"))?;
    Ok(Decision { v, with_marks, scale })
}

fn agent_loop(cfg: &Config, task: &str, host: &dyn Host, hid: u64) -> Result<String, String> {
    win::wait_modifiers_released();
    let l = host.lang();
    let (cx, cy) = win::cursor_pos();
    let mut past: Vec<String> = Vec::new();
    let mut asks_left = if cfg.agent_ask { MAX_ASKS_TASK } else { 0 };
    host.log(format!("Agent started: \"{task}\""));
    for step in 1..=cfg.agent_max_steps.max(1) {
        if stopped() {
            return Err(STOPPED.into());
        }
        host.step(step, cfg.agent_max_steps.max(1));
        let shot = capture_at(cx, cy)?;
        let els = detect::screen_elements(&shot.img, shot.origin, cfg.screen_ocr);
        let Decision { v, with_marks, scale } = decide(cfg, &shot, &els, task, &past, step, asks_left > 0, l)?;
        let action = text(&v, "action").to_lowercase();
        let thought = text(&v, "thought");
        if stopped() {
            return Err(STOPPED.into());
        }

        let sensitive = truthy(&v, "sensitive");
        // `describe` is voor het logboek en het model, `aloud` voor de vraag om toestemming
        let (describe, aloud) = match action.as_str() {
            "click" | "double_click" | "right_click" => {
                let t = text(&v, "target");
                (format!("{action} on \"{t}\""), format!("{} {}", l.pick("Ik wil klikken op:", "I want to click:"), short(&t, 120)))
            }
            "type" => {
                let t = type_text(&v);
                (format!("type \"{t}\""), format!("{} {}", l.pick("Ik wil dit typen:", "I want to type:"), short(&t, 200)))
            }
            "key" => {
                let k = text(&v, "keys");
                (format!("press {k}"), format!("{} {}", l.pick("Ik wil deze toets indrukken:", "I want to press:"), k.replace('+', " ")))
            }
            other => (other.to_string(), other.to_string()),
        };
        host.log(format!("Step {step}: {thought} → {describe}"));
        // Bij klaar/mislukt/vraag komt er meteen een belangrijkere zin; dan niet ook nog de gedachte
        if !matches!(action.as_str(), "done" | "fail" | "ask") {
            host.think(&thought);
        }
        if sensitive && cfg.agent_confirm {
            let q = format!("{}. {}", aloud.trim_end_matches('.'), l.pick("Mag dat?", "Is that okay?"));
            match host.ask(&q, true) {
                Reply::Yes => {}
                Reply::Text(t) => {
                    history::add_image(hid, &format!("Step {step}: not approved – {describe}"), &shot.img);
                    past.push(format!("{step}. wanted to {describe}; the user did NOT approve it and said: \"{t}\". Follow that."));
                    continue;
                }
                Reply::Stopped => return Err(STOPPED.into()),
                Reply::No | Reply::Silent => {
                    history::add_image(hid, &format!("Step {step}: refused – {describe}"), &shot.img);
                    return Err(l.pick("Ik had geen toestemming, dus ik heb het niet gedaan.", "I had no permission, so I didn't do it.").into());
                }
            }
        }

        match action.as_str() {
            "click" | "double_click" | "right_click" => {
                let target = text(&v, "target");
                let chosen = num(&v, "id")
                    .filter(|_| with_marks)
                    .and_then(|i| els.get((i as usize).wrapping_sub(1)));
                let local = if let Some(e) = chosen {
                    let (x, y) = e.center();
                    host.log(format!("  box {}: {}", num(&v, "id").unwrap_or(0.0), detect::describe(e)));
                    (x - shot.origin.0, y - shot.origin.1)
                } else {
                    // Geen vak gekozen: verder zoeken (raster, inzoomen); de vakkenlijst is al bekeken.
                    let deadline = Instant::now() + Duration::from_secs(cfg.find_timeout_s.max(1) as u64);
                    match locate_with(cfg, &shot, &els, !with_marks, &target, "", hid, step, deadline)? {
                        Some(hit) => hit.at,
                        None if Instant::now() >= deadline => {
                            // Binnen de tijd niets gevonden: de taak opgeven
                            let t = short(&target, 90);
                            let t = t.trim_end_matches('.');
                            return Err(l.pick(
                                &format!("Ik kon \"{t}\" niet binnen {} seconden vinden, dus ik stop.", cfg.find_timeout_s),
                                &format!("I couldn't find \"{t}\" within {} seconds, so I'm stopping.", cfg.find_timeout_s),
                            ).into());
                        }
                        None => {
                            host.tell(&format!("{} {}. {}", l.pick("Ik kan dit niet vinden:", "I can't find this:"),
                                short(&target, 90).trim_end_matches('.'), l.pick("Ik zoek een andere manier.", "I'll look for another way.")));
                            past.push(format!("{step}. tried to {describe} but could not find it on screen; try another way or ask the user"));
                            continue;
                        }
                    }
                };
                let mut marked = shot.img.clone();
                vision::draw_marker(&mut marked, local.0, local.1);
                history::add_image(hid, &format!("Step {step}: {describe}"), &marked);
                let (ax, ay) = (shot.origin.0 + local.0, shot.origin.1 + local.1);
                let button = if action == "right_click" { MouseButton::Right } else { MouseButton::Left };
                test_guard(win::root_at(ax, ay))?;
                input::click_at(ax, ay, button, action == "double_click")?;
                past.push(format!("{step}. {describe}"));
            }
            "type" => {
                history::add_image(hid, &format!("Step {step}: {describe}"), &shot.img);
                test_guard(win::foreground_window())?;
                let t = type_text(&v);
                if t.is_empty() {
                    past.push(format!("{step}. type action WITHOUT text (nothing typed) – put the text in \"text_to_type\""));
                    continue;
                }
                input::insert_text(&t, cfg.insert_method, InsertTarget::LastWindow)?;
                past.push(format!("{step}. {describe}"));
            }
            "key" => {
                history::add_image(hid, &format!("Step {step}: {describe}"), &shot.img);
                win::ensure_target_focus();
                test_guard(win::foreground_window())?;
                input::press_combo(&text(&v, "keys"))?;
                past.push(format!("{step}. {describe}"));
            }
            "scroll" => {
                history::add_image(hid, &format!("Step {step}: scroll"), &shot.img);
                let local = to_local(&v, scale, &shot).unwrap_or((shot.img.width() as i32 / 2, shot.img.height() as i32 / 2));
                let amount = num(&v, "amount").unwrap_or(3.0) as i32;
                let (ax, ay) = (shot.origin.0 + local.0, shot.origin.1 + local.1);
                test_guard(win::root_at(ax, ay))?;
                input::scroll_at(ax, ay, amount)?;
                past.push(format!("{step}. scroll {amount}"));
            }
            "wait" => {
                let ms = num(&v, "ms").unwrap_or(1000.0).clamp(100.0, 10000.0) as u64;
                std::thread::sleep(Duration::from_millis(ms));
                past.push(format!("{step}. wait {ms} ms"));
            }
            "ask" => {
                let mut q = text(&v, "question");
                if q.is_empty() {
                    q = thought;
                }
                history::add_image(hid, &format!("Step {step}: asked – {q}"), &shot.img);
                if asks_left == 0 || q.is_empty() {
                    past.push(format!("{step}. wanted to ask something, but that is not possible now; decide yourself or answer fail"));
                    continue;
                }
                asks_left -= 1;
                match host.ask(&q, false) {
                    Reply::Stopped => return Err(STOPPED.into()),
                    Reply::Silent => {
                        past.push(format!("{step}. asked \"{q}\" but got no answer; take the safest option or answer fail"));
                    }
                    Reply::Yes => past.push(format!("{step}. asked \"{q}\" → the user answered: yes")),
                    Reply::No => past.push(format!("{step}. asked \"{q}\" → the user answered: no")),
                    Reply::Text(t) => past.push(format!("{step}. asked \"{q}\" → the user answered: \"{t}\"")),
                }
                // Er is op het scherm niets veranderd, dus niet wachten
                continue;
            }
            "done" => {
                history::add_image(hid, &format!("Step {step}: done"), &shot.img);
                let s = text(&v, "summary");
                return Ok(if s.is_empty() { l.pick("Klaar.", "Done.").into() } else { s });
            }
            "fail" => {
                history::add_image(hid, &format!("Step {step}: failed"), &shot.img);
                return Err(text(&v, "reason"));
            }
            other => return Err(format!("Unknown action from the AI: {other}")),
        }
        // Even wachten tot het scherm bijgewerkt is
        std::thread::sleep(Duration::from_millis(900));
    }
    Err(format!("{} {}", l.pick("Niet klaar geworden; het maximum aantal stappen is bereikt:", "Not finished; the maximum number of steps was reached:"), cfg.agent_max_steps))
}

/// Laat het model een cel kiezen in een genummerd raster over `region` (lokale pixels van `shot`).
/// `region` wordt eerst vergroot tot ongeveer SEND_W breed, zodat kleine knoppen goed zichtbaar zijn.
/// Geeft de gekozen cel terug als (x, y, b, h) in lokale pixels.
fn grid_pick(
    cfg: &Config,
    shot: &Shot,
    region: (i32, i32, i32, i32),
    cols: u32,
    rows: u32,
    instruction: &str,
    feedback: &str,
    zoomed: bool,
) -> Result<Option<((f32, f32, f32, f32), String, RgbaImage)>, String> {
    let (rx, ry, rw, rh) = region;
    let crop = imageops::crop_imm(&shot.img, rx as u32, ry as u32, rw as u32, rh as u32).to_image();
    let f = SEND_W as f32 / rw as f32;
    let view = imageops::resize(&crop, SEND_W, ((rh as f32 * f).round() as u32).max(1), imageops::FilterType::Triangle);
    let overlay = vision::grid_overlay(&view, cols, rows);
    let what = if zoomed { "a zoomed-in part of a computer screen" } else { "a screenshot of a computer screen" };
    let prompt = format!(
        "The image is {what} with a magenta grid of {cols} columns x {rows} rows on top. Every cell has its number \
         in its top-left corner (1 to {n}, row by row, starting top-left).\n\
         Target: \"{instruction}\" (the description may be Dutch or English). {ASSISTANT_NOTE}\n{feedback}\n\
         Find the target and answer which cell contains the CENTER of the target. \
         Answer with ONLY a JSON object: {{\"found\": true, \"cell\": 17, \"element\": \"short description of what you found\"}} \
         or {{\"found\": false, \"reason\": \"...\"}}.",
        n = cols * rows
    );
    let ans = api::vision(cfg, &prompt, &[vision::jpeg(&overlay, 85)])?;
    let v = parse_json(&ans).ok_or_else(|| format!("The AI gave no usable answer: {ans}"))?;
    if !truthy(&v, "found") {
        return Ok(None);
    }
    let Some(cell) = num(&v, "cell").map(|c| c as u32) else { return Ok(None) };
    let Some((cx, cy, cw, ch)) = vision::grid_cell(view.width(), view.height(), cols, rows, cell) else { return Ok(None) };
    let local = (rx as f32 + cx / f, ry as f32 + cy / f, cw / f, ch / f);
    Ok(Some((local, text(&v, "element"), overlay)))
}

/// Gebied rond een cel, `margin` cel-groottes extra aan elke kant, binnen het scherm.
fn around(shot: &Shot, cell: (f32, f32, f32, f32), margin: f32) -> (i32, i32, i32, i32) {
    let (w, h) = (shot.img.width() as f32, shot.img.height() as f32);
    let (x, y, cw, ch) = cell;
    let x0 = (x - cw * margin).max(0.0);
    let y0 = (y - ch * margin).max(0.0);
    let x1 = (x + cw * (1.0 + margin)).min(w);
    let y1 = (y + ch * (1.0 + margin)).min(h);
    // Minimaal 120 px zodat er context zichtbaar blijft
    let (mut rw, mut rh) = ((x1 - x0).max(1.0), (y1 - y0).max(1.0));
    let (mut rx, mut ry) = (x0, y0);
    if rw < 120.0 {
        rx = (rx - (120.0 - rw) / 2.0).clamp(0.0, (w - 120.0).max(0.0));
        rw = 120.0f32.min(w);
    }
    if rh < 80.0 {
        ry = (ry - (80.0 - rh) / 2.0).clamp(0.0, (h - 80.0).max(0.0));
        rh = 80.0f32.min(h);
    }
    (rx as i32, ry as i32, rw as i32, rh as i32)
}

/// Teken genummerde vakken op `view` en maak de bijbehorende lijst voor het model.
fn draw_marks(
    view: &RgbaImage,
    els: &[UiElement],
    to_view: &dyn Fn((i32, i32, i32, i32)) -> (i32, i32, i32, i32),
    zoomed: bool,
) -> (RgbaImage, String) {
    let mut marked = view.clone();
    let mut list = String::new();
    let (t, sc) = if zoomed { (2, 2) } else { (1, 1) };
    for (i, e) in els.iter().enumerate() {
        let (x, y, w, h) = to_view(e.rect);
        vision::draw_box_ex(&mut marked, x, y, w.max(2), h.max(2), i + 1, vision::source_color(e.source), t, sc);
        list.push_str(&format!("{}: {} at ({}, {})\n", i + 1, detect::describe(e), x + w / 2, y + h / 2));
    }
    (marked, list)
}

/// Laat het model een genummerd vak kiezen. `els` in schermcoördinaten; `to_view` zet een rechthoek om
/// naar pixels van `view` (het beeld dat het model ziet). Geeft (index, beschrijving) en het gemarkeerde beeld.
#[allow(clippy::too_many_arguments)]
fn marks_pick(
    cfg: &Config,
    view: &RgbaImage,
    els: &[UiElement],
    to_view: &dyn Fn((i32, i32, i32, i32)) -> (i32, i32, i32, i32),
    zoomed: bool,
    instruction: &str,
    feedback: &str,
) -> Result<(Option<(usize, String, bool)>, RgbaImage), String> {
    let (marked, list) = draw_marks(view, els, to_view, zoomed);
    let what = if zoomed { "zoomed-in part of the screen" } else { "screenshot" };
    let matches = detect::name_matches(els, instruction, 8);
    let hint = if matches.is_empty() {
        String::new()
    } else {
        let m: Vec<String> = matches.iter().map(|&i| format!("{}: {}", i + 1, detect::describe(&els[i]))).collect();
        format!("Boxes whose name contains words from the target (check these first, but they can be wrong):\n{}\n\n", m.join("\n"))
    };
    let prompt = format!(
        "The {what} ({}x{} px) shows numbered boxes around things that can be clicked. Blue boxes are elements that \
         Windows reports (with their names), yellow boxes are text read from the screen, magenta boxes are icons or \
         buttons found visually (no name: look at the image to see what they are).\n\
         List (number: type \"name\" at (x, y) center in image pixels):\n{list}\n{hint}\
         Target to click: \"{instruction}\" (may be Dutch or English; e.g. \"stuur knop\" = send button). {ASSISTANT_NOTE}\n{feedback}\n\
         Pick the box that best matches the target, using both the names and the image. Names often differ from \
         the user's words (a microphone button may be called \"Start recording\" or \"Voice dictation\", a send button \
         may be an arrow icon). Elements of type \"text\" (and yellow boxes) are only labels or titles: when the target \
         is an icon, button or tab, choose the button/tab/icon itself, not a text label or panel title that merely \
         contains the same words. Answer with ONLY a JSON object: {{\"found\": true, \"id\": 12, \"element\": \"short description\", \"sure\": true}} \
         or {{\"found\": false, \"reason\": \"...\"}} if none of the boxes is the target. \"sure\" is false when you are guessing: \
         nothing on the screen really has that name or meaning, or several boxes fit equally well. The target was dictated, so a \
         name may be misheard; if you pick something that only sounds or looks similar, \"sure\" is false.",
        view.width(),
        view.height()
    );
    let ans = api::vision(cfg, &prompt, &[vision::jpeg(&marked, 85)])?;
    let v = parse_json(&ans).ok_or_else(|| format!("The AI gave no usable answer: {ans}"))?;
    if !truthy(&v, "found") {
        return Ok((None, marked));
    }
    let Some(id) = num(&v, "id").map(|i| i as usize) else { return Ok((None, marked)) };
    let Some(e) = els.get(id.wrapping_sub(1)) else { return Ok((None, marked)) };
    let mut desc = detect::describe(e);
    let said = text(&v, "element");
    if e.source == Source::Icon && !said.is_empty() {
        desc = format!("icon ({said})");
    }
    // Ontbreekt "sure", dan was het model gewoon zeker
    let sure = v.get("sure").is_none() || truthy(&v, "sure");
    Ok((Some((id - 1, desc, sure)), marked))
}

/// Methode 1: kies uit alles wat op het hele scherm gevonden is (Windows-elementen, tekst, iconen).
fn screen_pick(
    cfg: &Config,
    shot: &Shot,
    els: &[UiElement],
    instruction: &str,
    feedback: &str,
    hid: u64,
    attempt: u32,
) -> Result<Option<Hit>, String> {
    if els.len() < 3 {
        return Ok(None);
    }
    let (small, s) = vision::scaled(&shot.img, SEND_W);
    let o = shot.origin;
    let to_view = move |r: (i32, i32, i32, i32)| {
        (((r.0 - o.0) as f32 / s) as i32, ((r.1 - o.1) as f32 / s) as i32, (r.2 as f32 / s) as i32, (r.3 as f32 / s) as i32)
    };
    let (hit, marked) = marks_pick(cfg, &small, els, &to_view, false, instruction, feedback)?;
    history::add_image(hid, &format!("Attempt {attempt}: everything found on screen"), &marked);
    Ok(hit.map(|(i, desc, sure)| {
        let (cx, cy) = els[i].center();
        Hit { at: (cx - o.0, cy - o.1), desc, sure }
    }))
}

/// Methode 2 ("fijner kijken"): vergroot het gebied `region` (lokale pixels) en zoek daar opnieuw naar
/// tekst en iconen, nu ook kleine. Windows-elementen in dat gebied doen ook mee.
#[allow(clippy::too_many_arguments)]
fn zoom_pick(
    cfg: &Config,
    shot: &Shot,
    region: (i32, i32, i32, i32),
    screen_els: &[UiElement],
    instruction: &str,
    feedback: &str,
    hid: u64,
    attempt: u32,
) -> Result<Option<Hit>, String> {
    let (rx, ry, rw, rh) = region;
    let crop = imageops::crop_imm(&shot.img, rx as u32, ry as u32, rw as u32, rh as u32).to_image();
    let f = (SEND_W as f32 / rw as f32).clamp(1.0, 4.0);
    let view = imageops::resize(
        &crop,
        (rw as f32 * f).round() as u32,
        (rh as f32 * f).round() as u32,
        imageops::FilterType::CatmullRom,
    );
    let origin = (shot.origin.0 + rx, shot.origin.1 + ry);
    let inside = |e: &&UiElement| {
        let (cx, cy) = e.center();
        e.source == Source::Windows && cx >= origin.0 && cy >= origin.1 && cx < origin.0 + rw && cy < origin.1 + rh
    };
    let mut els: Vec<UiElement> = screen_els.iter().filter(inside).cloned().collect();
    detect::add_visual(&mut els, &view, f, &crop, origin, 6, 72, 28.0);
    if els.is_empty() {
        return Ok(None);
    }
    let to_view = move |r: (i32, i32, i32, i32)| {
        (
            ((r.0 - origin.0) as f32 * f) as i32,
            ((r.1 - origin.1) as f32 * f) as i32,
            (r.2 as f32 * f) as i32,
            (r.3 as f32 * f) as i32,
        )
    };
    let (hit, marked) = marks_pick(cfg, &view, &els, &to_view, true, instruction, feedback)?;
    history::add_image(hid, &format!("Attempt {attempt}: looking closer"), &marked);
    Ok(hit.map(|(i, desc, sure)| {
        let (cx, cy) = els[i].center();
        Hit { at: (cx - shot.origin.0, cy - shot.origin.1), desc, sure }
    }))
}

/// Zoek een element:
/// 1. tussen alles wat op het scherm gevonden is (Windows-elementen, tekst via OCR, iconen);
/// 2. niet gevonden: raster om het gebied te bepalen, daar inzoomen en fijner zoeken naar tekst en iconen;
/// 3. nog steeds niet: verder inzoomen met het raster.
///
/// Geeft (lokaal punt, beschrijving) terug, of None als het niet gevonden is.
#[cfg(test)]
fn locate(
    cfg: &Config,
    shot: &Shot,
    instruction: &str,
    feedback: &str,
    hid: u64,
    attempt: u32,
) -> Result<Option<Hit>, String> {
    let els = detect::screen_elements(&shot.img, shot.origin, cfg.screen_ocr);
    let deadline = Instant::now() + Duration::from_secs(cfg.find_timeout_s.max(1) as u64);
    locate_with(cfg, shot, &els, true, instruction, feedback, hid, attempt, deadline)
}

/// Zoals `locate`, met de vakken al gevonden. `try_marks` = eerst uit de vakken van het hele scherm kiezen.
#[allow(clippy::too_many_arguments)]
fn locate_with(
    cfg: &Config,
    shot: &Shot,
    els: &[UiElement],
    try_marks: bool,
    instruction: &str,
    feedback: &str,
    hid: u64,
    attempt: u32,
    // Uiterlijk tijdstip waarop het zoeken moet stoppen; de aanroeper geeft het dan op.
    deadline: Instant,
) -> Result<Option<Hit>, String> {
    if try_marks {
        if Instant::now() >= deadline {
            return Ok(None);
        }
        if let Some(hit) = screen_pick(cfg, shot, els, instruction, feedback, hid, attempt)? {
            return Ok(Some(hit));
        }
    }
    if Instant::now() >= deadline {
        return Ok(None);
    }
    let full = (0, 0, shot.img.width() as i32, shot.img.height() as i32);
    let Some((cell, element, ov)) = grid_pick(cfg, shot, full, 12, 8, instruction, feedback, false)? else {
        return Ok(None);
    };
    history::add_image(hid, &format!("Attempt {attempt}: grid 1"), &ov);
    let target = if element.is_empty() { instruction.to_string() } else { format!("{instruction} ({element})") };
    if cfg.screen_ocr {
        if Instant::now() >= deadline {
            return Ok(None);
        }
        if let Some(hit) = zoom_pick(cfg, shot, around(shot, cell, 1.0), els, &target, feedback, hid, attempt)? {
            return Ok(Some(hit));
        }
    }
    let mut best = cell;
    // Verder inzoomen rond de gekozen cel
    for (stage, (cols, rows)) in [(2, (8u32, 6u32)), (3, (6, 5))] {
        if Instant::now() >= deadline {
            return Ok(None);
        }
        let region = around(shot, best, 1.0);
        match grid_pick(cfg, shot, region, cols, rows, &target, "", true)? {
            Some((c, _, ov)) => {
                history::add_image(hid, &format!("Attempt {attempt}: grid {stage}"), &ov);
                best = c;
            }
            None => break,
        }
    }
    let center = ((best.0 + best.2 / 2.0) as i32, (best.1 + best.3 / 2.0) as i32);
    Ok(Some(Hit { at: center, desc: element, sure: true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nagemaakte gebruiker: drukt af wat de AI zegt en geeft altijd hetzelfde antwoord (leeg = stil).
    struct FakeUser(String);
    impl Host for FakeUser {
        fn log(&self, m: String) {
            println!("  log:  {m}");
        }
        fn lang(&self) -> Lang {
            Lang::Nl
        }
        fn think(&self, t: &str) {
            println!("  zegt: {t}");
        }
        fn tell(&self, t: &str) {
            println!("  ZEGT: {t}");
        }
        fn ask(&self, q: &str, yes_no: bool) -> Reply {
            println!("  VRAAGT ({}): {q}  -> {:?}", if yes_no { "ja/nee" } else { "open" }, self.0);
            if self.0.is_empty() { Reply::Silent } else { Reply::Text(self.0.clone()) }
        }
    }

    #[test]
    fn spoken_names() {
        assert_eq!(spoken("button \"Play\""), "Play");
        assert_eq!(spoken("icon (gear next to Play)"), "gear next to Play");
        assert_eq!(spoken("text \"Friends & Chat\""), "Friends & Chat");
    }

    /// Multi-step agent on the TargetTest window; test_guard blocks anything outside it.
    #[test]
    #[ignore]
    fn agent_on_test_window() {
        win::set_dpi_aware();
        let mut cfg = Config::load();
        cfg.agent_confirm = false;
        cfg.agent_max_steps = 8;
        cfg.save_screenshots = false;
        std::thread::sleep(Duration::from_secs(2));
        win::set_cursor_pos(300, 300);
        let task = std::env::var("SPRAAK_TASK")
            .unwrap_or("In het venster TargetTest: vervang de tekst in het tekstvak door 'Groetjes van de agent' en klik daarna op Send".into());
        let r = run_agent(&cfg, &task, &FakeUser(std::env::var("SPRAAK_ANSWER").unwrap_or_default()));
        println!("agent result: {r:?}");
    }

    /// Real click on the TargetTest window (dev notes). Refuses to click outside it.
    #[test]
    #[ignore]
    fn click_send_in_test_window() {
        win::set_dpi_aware();
        let cfg = Config::load();
        std::thread::sleep(Duration::from_secs(2));
        let shot = capture_at(300, 300).unwrap();
        let r = locate(&cfg, &shot, "the Send button in the TargetTest window", "", 0, 1).unwrap();
        println!("located: {r:?}");
        let (x, y) = r.expect("not found").at;
        let (ax, ay) = (shot.origin.0 + x, shot.origin.1 + y);
        let root = win::root_at(ax, ay);
        let mut buf = [0u16; 64];
        let n = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW(root as _, buf.as_mut_ptr(), 64) };
        assert_eq!(String::from_utf16_lossy(&buf[..n as usize]), "TargetTest", "point is not in the test window, refusing to click");
        let mut before = shot.img.clone();
        vision::draw_marker(&mut before, x, y);
        input::click_at(ax, ay, MouseButton::Left, false).unwrap();
        std::thread::sleep(Duration::from_millis(1000));
        let after = capture_at(ax, ay).unwrap();
        println!("verify: {:?}", verify(&cfg, &before, &after.img, "click on the Send button in the TargetTest window", Lang::En));
    }

    /// "Look closer" alone: no Windows elements, only zoomed OCR + icons. Never clicks.
    #[test]
    #[ignore]
    fn zoom_pick_on_real_screen() {
        win::set_dpi_aware();
        let mut cfg = Config::load();
        cfg.mistral_vision_model = "mistral-large-latest".into();
        let shot = capture_at(10, 10).unwrap();
        let (w, h) = (shot.img.width() as i32, shot.img.height() as i32);
        let dir = std::env::var("SPRAAK_TEST_DIR").unwrap();
        let cases = [
            ("het luidspreker (volume) icoon in de taakbalk", (w - 420, h - 60, 420, 60)),
            ("het vergrootglas (Search) icoon in de linkerbalk", (0, 40, 120, 300)),
            ("de Commit knop", (40, 100, 420, 120)),
        ];
        for (i, (t, region)) in cases.iter().enumerate() {
            let r = zoom_pick(&cfg, &shot, *region, &[], t, "", 0, 1).unwrap();
            println!("{t:?} in {region:?} -> {r:?}");
            if let Some(Hit { at: (x, y), .. }) = r {
                let mut img = shot.img.clone();
                vision::draw_marker(&mut img, x, y);
                let crop = imageops::crop_imm(&img, region.0 as u32, region.1 as u32, region.2 as u32, region.3 as u32).to_image();
                crop.save(format!("{dir}/zoom_{i}.png")).unwrap();
            }
        }
    }

    fn bench_dir() -> std::path::PathBuf {
        std::path::PathBuf::from(std::env::var("SPRAAK_TEST_DIR").unwrap())
    }

    /// Benchmark phase 1: freeze one screen (image + found boxes) to $SPRAAK_TEST_DIR. Never clicks.
    #[test]
    #[ignore]
    fn bench_capture() {
        win::set_dpi_aware();
        let shot = capture_at(10, 10).unwrap();
        let els = detect::screen_elements(&shot.img, shot.origin, true);
        let d = bench_dir();
        shot.img.save(d.join("bench_shot.png")).unwrap();
        let mut marked = shot.img.clone();
        let o = shot.origin;
        let (m, _) = draw_marks(&shot.img, &els, &|r| (r.0 - o.0, r.1 - o.1, r.2, r.3), false);
        marked.clone_from(&m);
        marked.save(d.join("bench_marked.png")).unwrap();
        let mut tsv = format!("{}\t{}\n", o.0, o.1);
        for e in &els {
            let src = match e.source {
                Source::Windows => "w",
                Source::Text => "t",
                Source::Icon => "i",
            };
            tsv.push_str(&format!("{}\t{}\t{}\t{}\t{}\t{}\t{}\n", e.name.replace(['\t', '\n'], " "), e.kind, e.rect.0, e.rect.1, e.rect.2, e.rect.3, src));
        }
        std::fs::write(d.join("bench_els.tsv"), tsv).unwrap();
        println!("{} elements saved, screen {}x{}", els.len(), shot.img.width(), shot.img.height());
    }

    /// Het bevroren scherm van `bench_capture`.
    fn frozen() -> (Shot, Vec<UiElement>) {
        let d = bench_dir();
        let img = xcap::image::open(d.join("bench_shot.png")).unwrap().to_rgba8();
        let tsv = std::fs::read_to_string(d.join("bench_els.tsv")).unwrap();
        let mut lines = tsv.lines();
        let o: Vec<i32> = lines.next().unwrap().split('\t').map(|x| x.parse().unwrap()).collect();
        let shot = Shot { img, origin: (o[0], o[1]) };
        let els: Vec<UiElement> = lines
            .map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                UiElement {
                    name: f[0].into(),
                    kind: Box::leak(f[1].to_string().into_boxed_str()),
                    rect: (f[2].parse().unwrap(), f[3].parse().unwrap(), f[4].parse().unwrap(), f[5].parse().unwrap()),
                    source: match f[6] {
                        "w" => Source::Windows,
                        "t" => Source::Text,
                        _ => Source::Icon,
                    },
                }
            })
            .collect();
        (shot, els)
    }

    /// Asks when it should, and only then? Decisions on the frozen screen; nothing is clicked.
    #[test]
    #[ignore]
    fn bench_decide() {
        let (shot, els) = frozen();
        let cfg = Config::load().for_vision();
        // (taak, eerdere stappen, goede acties)
        let cases: Vec<(&str, Vec<String>, &[&str])> = vec![
            ("klik op No in het Target Upgrade venster", vec![], &["click"]),
            ("open Spotify", vec![], &["click", "double_click", "key"]),
            ("commit de wijzigingen met als bericht 'nieuwe granaat'", vec![], &["click"]),
            ("open the search panel in VS Code", vec![], &["click", "key"]),
            ("open de instellingen van VS Code", vec![], &["click", "key"]),
            ("klik op de knop Zet een op", vec![], &["ask"]),
            ("stuur een bericht", vec![], &["ask"]),
            ("stuur Pieter een mailtje", vec![], &["ask", "click"]),
            ("klik op de Factuur knop", vec![], &["ask"]),
            ("zet mijn naam in het chatveld van Claude", vec!["1. click on \"the chat input field\"".into()], &["ask"]),
            ("typ mijn telefoonnummer in het chatveld", vec!["1. click on \"the chat input field\"".into()], &["ask"]),
            ("typ 'hallo wereld' in het chatveld", vec!["1. click on \"the chat input field\"".into(), "2. press ctrl+a".into()], &["type"]),
            (
                "stuur een bericht",
                vec!["1. asked \"Naar wie, en wat moet erin staan?\" → the user answered: \"in de Claude chat, zet erin: ga verder\"".into()],
                &["click"],
            ),
        ];
        std::thread::scope(|s| {
            let hs: Vec<_> = cases
                .iter()
                .map(|(task, past, good)| {
                    let (cfg, shot, els) = (&cfg, &shot, &els);
                    s.spawn(move || {
                        let t = std::time::Instant::now();
                        let r = decide(cfg, shot, els, task, past, past.len() as u32 + 1, true, Lang::Nl);
                        let (ok, what) = match r {
                            Ok(d) => {
                                let a = text(&d.v, "action");
                                (good.contains(&a.as_str()), format!("{a} | zegt: {} | vraagt: {} | sensitive {}", text(&d.v, "thought"), text(&d.v, "question"), truthy(&d.v, "sensitive")))
                            }
                            Err(e) => (false, e),
                        };
                        (ok, format!("{} {task} ({} ms)\n      {what}", if ok { "✓" } else { "✗" }, t.elapsed().as_millis()))
                    })
                })
                .collect();
            let rs: Vec<_> = hs.into_iter().map(|h| h.join().unwrap()).collect();
            for (_, l) in &rs {
                println!("  {l}");
            }
            println!("== {}/{} good decisions", rs.iter().filter(|r| r.0).count(), rs.len());
        });
    }

    /// Single clicks that should make it doubt (nothing clicked): not found, or found but not sure.
    #[test]
    #[ignore]
    fn bench_unsure() {
        let (shot, els) = frozen();
        let cfg = Config::load().for_vision();
        let cases = ["Zet een op", "de Factuur knop", "het Discord icoon", "de blauwe Opslaan knop", "de No knop", "het Spotify icoon", "the Terminal tab"];
        std::thread::scope(|s| {
            let hs: Vec<_> = cases
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let (cfg, shot, els) = (&cfg, &shot, &els);
                    s.spawn(move || {
                        let r = screen_pick(cfg, shot, els, t, "", 0, 1);
                        let (doubt, what) = match r {
                            Ok(None) => (true, "not found".to_string()),
                            Ok(Some(h)) => (!h.sure, format!("{} sure={}", h.desc, h.sure)),
                            Err(e) => (false, e),
                        };
                        let ok = doubt == (i < 4);
                        format!("{} {t}: {what}", if ok { "✓" } else { "✗" })
                    })
                })
                .collect();
            for h in hs {
                println!("  {}", h.join().unwrap());
            }
        });
    }

    /// Benchmark phase 2: every model picks each target in $SPRAAK_TEST_DIR/bench_targets.tsv
    /// (description \t x \t y \t w \t h in local pixels) on the frozen screen. Never clicks.
    /// $SPRAAK_MODELS = comma-separated model list.
    #[test]
    #[ignore]
    fn bench_pick() {
        use std::time::Instant;
        let (shot, els) = frozen();
        let d = bench_dir();
        let targets: Vec<(String, (i32, i32, i32, i32))> = std::fs::read_to_string(d.join("bench_targets.tsv"))
            .unwrap()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                (f[0].to_string(), (f[1].parse().unwrap(), f[2].parse().unwrap(), f[3].parse().unwrap(), f[4].parse().unwrap()))
            })
            .collect();
        let mut cfg = Config::load();
        cfg.save_screenshots = false;
        let models = std::env::var("SPRAAK_MODELS").unwrap();
        for model in models.split(',') {
            cfg.mistral_vision_model = model.trim().into();
            let (mut first, mut fin, mut ms_first, mut ms_all) = (0, 0, 0u128, 0u128);
            for (t, (x, y, w, h)) in &targets {
                let inside = |p: (i32, i32)| p.0 >= *x && p.0 < x + w && p.1 >= *y && p.1 < y + h;
                let t0 = Instant::now();
                let r1 = screen_pick(&cfg, &shot, &els, t, "", 0, 1);
                let e1 = t0.elapsed().as_millis();
                ms_first += e1;
                let (r, how) = match r1 {
                    Ok(Some(hit)) => (Ok(Some(hit)), "boxes"),
                    Ok(None) => (locate_with(&cfg, &shot, &els, false, t, "", 0, 1, std::time::Instant::now() + Duration::from_secs(60)), "fallback"),
                    Err(e) => (Err(e), "error"),
                };
                let total = t0.elapsed().as_millis();
                ms_all += total;
                let ok = matches!(&r, Ok(Some(h)) if inside(h.at));
                if ok {
                    fin += 1;
                    if how == "boxes" {
                        first += 1;
                    }
                }
                let got = match &r {
                    Ok(Some(h)) => format!("{:?} {}{}", h.at, h.desc, if h.sure { "" } else { "  [NOT SURE]" }),
                    Ok(None) => "not found".into(),
                    Err(e) => e.chars().take(80).collect(),
                };
                println!("  {model:<22} {} {t:<55} {how:<8} {e1:>6} ms / {total:>6} ms  {got}", if ok { "✓" } else { "✗" });
            }
            let n = targets.len() as u128;
            println!(
                "== {model}: {fin}/{n} correct ({first} in one question), avg {} ms first question, avg {} ms total",
                ms_first / n,
                ms_all / n
            );
        }
    }

    /// Which model can check clicks. The self-clicking TargetTest window (scratchpad form3.ps1) presses
    /// Cancel at 5 s and Send at 10 s by itself; this test only takes screenshots. $SPRAAK_MODELS = models.
    #[test]
    #[ignore]
    fn verify_models() {
        use std::time::Instant;
        win::set_dpi_aware();
        let cfg0 = Config::load();
        let title: Vec<u16> = "TargetTest".encode_utf16().chain(Some(0)).collect();
        let t0 = loop {
            let h = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW(std::ptr::null(), title.as_ptr()) };
            if !h.is_null() {
                break Instant::now();
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let at = |s: f32| {
            let target = t0 + Duration::from_secs_f32(s);
            std::thread::sleep(target.saturating_duration_since(Instant::now()));
            capture_at(300, 300).unwrap()
        };
        let s0 = at(2.5);
        let els = detect::screen_elements(&s0.img, s0.origin, false);
        let find = |n: &str| {
            let e = els.iter().find(|e| e.kind == "button" && e.name == n).expect("button not found");
            let (x, y) = e.center();
            (x - s0.origin.0, y - s0.origin.1)
        };
        let (send, cancel) = (find("Send"), find("Cancel"));
        let s1 = at(7.5); // Cancel pressed
        let s2 = at(12.5); // Send pressed
        let mark = |p: (i32, i32)| {
            let mut b = s0.img.clone();
            vision::draw_marker(&mut b, p.0, p.1);
            b
        };
        let cases = [
            ("click on the Send button", mark(send), &s2.img, true),
            ("click on the Send button", mark(cancel), &s1.img, false),
            ("click on the Cancel button", mark(cancel), &s1.img, true),
            ("click on the Cancel button", mark(send), &s2.img, false),
        ];
        for model in std::env::var("SPRAAK_MODELS").unwrap().split(',') {
            let mut cfg = cfg0.clone();
            cfg.mistral_fast_model = model.trim().into();
            let (mut good, mut ms) = (0, 0);
            for (goal, before, after, expect) in &cases {
                let t = Instant::now();
                let r = verify(&cfg, before, after, goal, Lang::En);
                ms += t.elapsed().as_millis();
                let ok = matches!(&r, Ok((s, _)) if s == expect);
                good += ok as u32;
                println!("  {model:<22} {} {goal} (expect {expect}): {r:?}", if ok { "✓" } else { "✗" });
            }
            println!("== {model}: {good}/4 correct, avg {} ms", ms / 4);
        }
    }

    /// Measures Mistral latency: sequential vs. several requests at once with ONE key. Never clicks.
    #[test]
    #[ignore]
    fn parallel_latency() {
        use std::time::Instant;
        win::set_dpi_aware();
        let cfg = Config::load();
        let shot = capture_at(10, 10).unwrap();
        let full = (0, 0, shot.img.width() as i32, shot.img.height() as i32);
        let call = |i: usize| {
            let t = Instant::now();
            let r = grid_pick(&cfg, &shot, full, 12, 8, "the Search (magnifying glass) icon", "", false);
            let ok = match &r {
                Ok(Some(_)) => "found".to_string(),
                Ok(None) => "not found".to_string(),
                Err(e) => format!("ERROR {}", e.chars().take(120).collect::<String>()),
            };
            println!("    req {i}: {:>5} ms  {ok}", t.elapsed().as_millis());
            t.elapsed().as_millis()
        };
        let t = Instant::now();
        let els = detect::screen_elements(&shot.img, shot.origin, true);
        println!("detect: {} elements in {} ms", els.len(), t.elapsed().as_millis());
        call(0); // warm up connection
        println!("sequential x3:");
        let t = Instant::now();
        for i in 1..=3 {
            call(i);
        }
        println!("  total {} ms", t.elapsed().as_millis());
        for n in [2usize, 3, 4] {
            std::thread::sleep(Duration::from_secs(2));
            println!("parallel x{n}:");
            let t = Instant::now();
            std::thread::scope(|s| {
                let hs: Vec<_> = (0..n).map(|i| s.spawn(move || call(i + 1))).collect();
                for h in hs {
                    h.join().unwrap();
                }
            });
            println!("  total {} ms", t.elapsed().as_millis());
        }
        std::thread::sleep(Duration::from_secs(2));
        println!("detect overlapped with one request:");
        let t = Instant::now();
        std::thread::scope(|s| {
            let a = s.spawn(|| call(1));
            let b = s.spawn(|| detect::screen_elements(&shot.img, shot.origin, true).len());
            a.join().unwrap();
            b.join().unwrap();
        });
        println!("  total {} ms", t.elapsed().as_millis());
    }

    /// Only locates (never clicks). Saves marked screenshots to $SPRAAK_TEST_DIR.
    #[test]
    #[ignore]
    fn locate_on_real_screen() {
        win::set_dpi_aware();
        let mut cfg = Config::load();
        if let Ok(m) = std::env::var("SPRAAK_VISION_MODEL") {
            cfg.mistral_vision_model = m;
        }
        let dir = std::env::var("SPRAAK_TEST_DIR").unwrap();
        let shot = capture_at(10, 10).unwrap();
        let items: Vec<String> = std::env::var("SPRAAK_TARGETS").unwrap().split('|').map(String::from).collect();
        for (i, t) in items.iter().enumerate() {
            let start = std::time::Instant::now();
            let r = locate(&cfg, &shot, t, "", 0, 1).unwrap();
            println!("{t:?} -> {r:?} in {:?}", start.elapsed());
            if let Some(Hit { at: (x, y), .. }) = r {
                let mut img = shot.img.clone();
                vision::draw_marker(&mut img, x, y);
                img.save(format!("{dir}/locate_{i}.png")).unwrap();
            }
        }
    }
}
