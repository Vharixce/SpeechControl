//! "Alles is een commando" (`CommandDetection::Commands`): er wordt alleen getypt wat na een
//! schrijfwoord komt ("write", "schrijf", of zo'n woord in een andere taal).
//!
//! 1. Simpele opdrachten (toetsen, scrollen, klikken, eigen macro's) worden zonder AI herkend, zie direct.rs.
//! 2. Al het andere gaat als hele zin naar de AI, die er een lijst stappen van maakt.
//! 3. Is iets geen opdracht ("oh my god"), dan gebeurt er niets; het wordt zeker niet getypt.

use crate::commands::{Carry, Kind, Piece, Trigger, alternatives, clean_before, clean_instruction, clean_literal, tokenize, triggers, words_at};
use crate::config::{CommandDetection, Config, STOP_TYPING};
use crate::direct::{self, How};
use crate::{input, talk};
use serde_json::Value;

/// Schrijfwoorden die altijd werken, naast die uit de instellingen.
const WRITE: &str = "write, type, schrijf, typ, schreib, schreibe, tippe, ecris, ecrivez, escribe, escriba, scrivi, escreve, escreva, digite, \
                     napisz, skriv, skriva, yaz, напиши, 書いて, 写";
/// Varianten van "type" die nooit als verzoek om nieuwe inhoud worden uitgelegd.
const LITERAL_TYPE: &[&str] = &["type", "typ", "tippe", "digite"];

/// Woorden aan het begin van een zinsdeel die niets veranderen aan de opdracht. Langste eerst.
const FILLER: &[&[&str]] = &[
    &["i", "want", "you", "to"], &["i", "want", "to"], &["ik", "wil", "dat", "je"], &["i", "would", "like", "you", "to"],
    &["can", "you"], &["could", "you"], &["will", "you"], &["kun", "je"], &["kan", "je"], &["wil", "je"], &["you", "can"],
    &["okay"], &["oke"], &["ok"], &["oh"], &["uh"], &["um"], &["uhm"], &["eh"], &["hmm"], &["ah"], &["yes"], &["yeah"], &["ja"], &["no"], &["nee"],
    &["so"], &["dus"], &["now"], &["nu"], &["please"], &["alsjeblieft"], &["just"], &["first"], &["eerst"], &["alright"], &["good"], &["goed"],
];
/// Hierna begint duidelijk een nieuwe opdracht.
const THEN: &[&str] = &["then", "afterwards", "puis", "luego", "poi", "dan", "daarna", "vervolgens", "dann"];
/// Deze staan ook midden in een opdracht: "en druk dan op enter". Dan begint er niets nieuws.
const INSIDE: &[&str] = &["dan", "daarna", "vervolgens", "dann"];
const AND: &[&str] = &["and", "en", "und", "et", "y", "e"];

type Tok = (usize, usize, String);

/// Hoe duidelijk er vóór een woord een nieuw zinsdeel begint.
#[derive(Clone, Copy, PartialEq, PartialOrd, Debug)]
enum Edge {
    None,
    /// "and" / "en"
    And,
    /// , ; :
    Comma,
    /// Begin, einde van een zin, of "then" / "dan".
    Strong,
}

/// Stelt de AI een vraag; `None` als dat mislukt.
pub type Ask<'a> = dyn FnMut(&str) -> Option<String> + 'a;

struct Ctx<'a> {
    text: &'a str,
    tok: Vec<Tok>,
    trig: Vec<Trigger>,
    write: Vec<Vec<String>>,
    /// Expliciet ingestelde schrijfwoorden blijven altijd letterlijk.
    literal_write: Vec<Vec<String>>,
    stop_typing: Vec<Vec<String>>,
}

impl<'a> Ctx<'a> {
    fn new(text: &'a str, cfg: &'a Config) -> Self {
        let literal_write = alternatives(&cfg.write_words);
        let mut write = literal_write.clone();
        write.extend(alternatives(WRITE));
        Self {
            text,
            tok: tokenize(text),
            trig: triggers(cfg),
            write,
            literal_write,
            stop_typing: alternatives(STOP_TYPING),
        }
    }

    fn words(&self, a: usize, b: usize) -> Vec<&str> {
        self.tok[a..b].iter().map(|t| t.2.as_str()).collect()
    }

    fn is(&self, i: usize, list: &[&str]) -> bool {
        self.tok.get(i).is_some_and(|t| list.contains(&t.2.as_str()))
    }

    fn joins(&self, i: usize) -> bool {
        self.is(i, AND) || (self.is(i, THEN) && (!self.is(i, INSIDE) || self.punct(i) != Edge::None || self.is(i - 1, AND)))
    }

    /// Leestekens vlak voor woord `i`.
    fn punct(&self, i: usize) -> Edge {
        if i == 0 {
            return Edge::Strong;
        }
        let gap = &self.text[self.tok[i - 1].1..self.tok[i].0];
        if gap.contains(['.', '!', '?', '\n', '…', '。']) {
            Edge::Strong
        } else if gap.contains([',', ';', ':']) || gap.contains(" - ") || gap.contains(" – ") {
            Edge::Comma
        } else {
            Edge::None
        }
    }

    /// Als `punct`, maar kijkt ook door "and then" heen.
    fn edge(&self, i: usize) -> Edge {
        let mut e = self.punct(i);
        let mut k = i;
        while k > 0 && self.joins(k - 1) {
            let word = if self.is(k - 1, THEN) { Edge::Strong } else { Edge::And };
            k -= 1;
            for x in [word, self.punct(k)] {
                if x > e {
                    e = x;
                }
            }
        }
        e
    }

    /// Slaat "okay", "I want you to", "please" en dergelijke over vanaf woord `i`.
    fn skip_filler(&self, mut i: usize) -> usize {
        loop {
            let hit = FILLER.iter().filter(|f| i + f.len() <= self.tok.len()).find(|f| f.iter().zip(&self.tok[i..]).all(|(w, t)| *w == t.2));
            match hit {
                Some(f) => i += f.len(),
                None if self.joins(i) => i += 1,
                None => return i,
            }
        }
    }

    fn write_at(&self, i: usize) -> Option<usize> {
        self.write.iter().filter(|w| words_at(&self.tok, i, w)).map(|w| w.len()).max()
    }

    /// Ingebouwde schrijfwoorden zoals "write" en "schrijf" mogen ook een verzoek om
    /// nieuwe tekst betekenen. "type" en expliciet ingestelde woorden blijven letterlijk.
    fn ambiguous_write_at(&self, i: usize) -> Option<usize> {
        let n = self.write_at(i)?;
        let configured = self.literal_write.iter().any(|w| words_at(&self.tok, i, w));
        (!configured && !self.is(i, LITERAL_TYPE)).then_some(n)
    }

    /// Staat "stop typing" op woord `i` aan een clausgrens en eindigt de zin daar de claus?
    fn stop_typing_at(&self, i: usize) -> Option<usize> {
        self.stop_typing.iter().find(|w| self.clausedge(i) && self.phrase_ends_clause(i, w)).map(|w| w.len())
    }

    /// Is woord `i` een los vulwoord ("please", "okay", "nu" …)?
    fn is_filler_word(&self, i: usize) -> bool {
        FILLER.iter().any(|f| f.len() == 1 && self.is(i, f))
    }

    /// Schuift over volgenda vulwoorden heen ("stop typing please" → na "please").
    fn skip_trailing_filler(&self, mut e: usize) -> usize {
        while e < self.tok.len() && self.is_filler_word(e) {
            e += 1;
        }
        e
    }

    /// Staat de zin op woord `i` en eindigt die daar de claus (einde van de tekst, leesteken of
    /// voegwoord erna; volgenda vulwoorden tellen niet mee)?
    fn phrase_ends_clause(&self, i: usize, w: &[String]) -> bool {
        words_at(&self.tok, i, w) && {
            let e = self.skip_trailing_filler(i + w.len());
            e == self.tok.len() || self.punct(e) != Edge::None || self.joins(e)
        }
    }

    /// Begint er een nieuwe claus voor woord `i`: een leesteken ervoor, of alleen vulwoorden en
    /// voegwoorden sinds het begin of sinds een leesteken ("Hello. Okay command …").
    fn clausedge(&self, i: usize) -> bool {
        if self.punct(i) != Edge::None {
            return true;
        }
        let mut k = i;
        while k > 0 {
            if self.punct(k) != Edge::None {
                return true;
            }
            if self.joins(k - 1) || self.is_filler_word(k - 1) {
                k -= 1;
            } else if let Some(f) = FILLER
                .iter()
                .find(|f| f.len() > 1 && k >= f.len() && f.iter().zip(&self.tok[k - f.len()..k]).all(|(w, t)| *w == t.2))
            {
                k -= f.len();
            } else {
                return false;
            }
        }
        true
    }

    /// Einde van het zinsdeel dat bij woord `i` begint.
    fn clause_end(&self, i: usize) -> usize {
        let mut e = i + 1;
        while e < self.tok.len() && self.punct(e) == Edge::None && !self.joins(e) {
            e += 1;
        }
        e
    }

    /// Zinsdeel vanaf woord `i` als directe opdracht: (stappen, volgende woord).
    /// `lit`: we zitten in getypte tekst, dan moet het duidelijker zijn dat er weer een opdracht begint.
    fn clause(&self, i: usize, lit: bool) -> Option<(Piece, usize)> {
        let edge = self.edge(i);
        let ends = |e: usize| {
            let e = self.skip_trailing_filler(e);
            e == self.tok.len() || self.punct(e) != Edge::None || self.joins(e)
        };
        // Eigen woorden en macro's: alleen als ze het hele zinsdeel zijn
        if !lit || edge >= Edge::Comma {
            for (w, k) in &self.trig {
                if let Kind::Piece(p) = k {
                    if words_at(&self.tok, i, w) && ends(i + w.len()) {
                        return Some((p.clone(), i + w.len()));
                    }
                }
            }
        }
        let end = self.clause_end(i);
        let words = self.words(i, end);
        if let Some((combo, verb)) = direct::keys(&words) {
            if verb || edge >= Edge::Comma {
                return Some((Piece::Keys(combo), end));
            }
        }
        if lit && edge < Edge::Strong {
            return None;
        }
        if let Some(n) = direct::scroll(&words) {
            return Some((Piece::Scroll(n), end));
        }
        let custom = self.trig.iter().find(|(w, k)| matches!(k, Kind::AiPrefix) && words_at(&self.tok, i, w));
        let (how, n) = direct::click(&words).or_else(|| custom.map(|(w, _)| (How::Left, w.len())))?;
        // "click here" = klik op de plek waar de muis staat. "click here to continue" is geen
        // duidelijke opdracht: dan beoordeelt de AI de zin, in plaats van te zoeken naar een knop "here".
        let t0 = i + n;
        if let Some(t) = self.tok.get(t0) {
            if ["here", "there", "hier", "daar"].contains(&t.2.as_str()) {
                if t0 + 1 >= end {
                    return Some((Piece::ClickHere(how), end));
                }
                return None;
            }
        }
        if i + n >= end {
            let on = self.is(end - 1, &["on", "op"]);
            return (!on).then_some((Piece::ClickHere(how), end));
        }
        let target = clean_instruction(&self.text[self.tok[i + n].0..self.tok[end - 1].1]);
        Some((Piece::AiClick(target, how), end))
    }

    /// Alles vanaf woord `i` als directe opdrachten, eventueel met een schrijfwoord erin.
    /// `None` zodra er iets tussen staat dat niet meteen duidelijk is.
    fn sequence(&self, mut i: usize, lit: bool) -> Option<(Vec<Piece>, Carry)> {
        let mut out = Vec::new();
        loop {
            i = self.skip_filler(i);
            if i >= self.tok.len() {
                return Some((out, Carry::None));
            }
            if let Some(mut n) = self.write_at(i) {
                // "en schrijf dan hallo": "dan" hoort niet bij de tekst
                if self.is(i + n, INSIDE) && i + n + 1 < self.tok.len() {
                    n += 1;
                }
                let (p, c) = self.literal(i + n);
                out.extend(p);
                return Some((out, c));
            }
            let (p, next) = self.clause(i, lit)?;
            out.push(p);
            i = next;
        }
    }

    /// Letterlijke tekst vanaf woord `i`. Een opdracht aan het eind ("..., and then press enter") hoort er niet bij.
    /// De schrijfmodus blijft daarna aan staan; "stop typing" splitst parse() hiervoor af.
    fn literal(&self, i: usize) -> (Vec<Piece>, Carry) {
        let n = self.tok.len();
        if i >= n {
            return (vec![], Carry::Write);
        }
        let mut stop = n;
        let mut after = (vec![], Carry::None);
        for j in i + 1..n {
            if self.edge(j) == Edge::None || self.joins(j) || self.skip_filler(j) != j || self.write_at(j).is_some() {
                continue;
            }
            if let Some(r) = self.sequence(j, true) {
                stop = j;
                while self.joins(stop - 1) && stop - 1 > i {
                    stop -= 1;
                }
                after = r;
                break;
            }
        }
        let start = i + direct::counted_words(&self.words(i, stop));
        // Leestekens voor het eerste woord horen erbij als ze iets betekenen, zoals een aanhalingsteken of haakje
        let from = if start == i { self.tok[i - 1].1 } else { self.tok[start].0 };
        let raw = &self.text[from..if stop < n { self.tok[stop].0 } else { self.text.len() }];
        // Leestekens aan het einde van een tekstdeel zijn dicteertekst en blijven staan.
        // Vóór een aansluitend commando zijn het scheidingstekens en die blijven weg.
        let text = if stop < n {
            without_period(clean_literal(raw))
        } else {
            raw.trim_start_matches(|c: char| ",;:-".contains(c) || c.is_whitespace()).trim_end().to_string()
        };
        let mut out = vec![Piece::Text(text)];
        out.extend(after.0);
        // Blijf in de schrijfmodus; een eigen vervolg (bijv. een nieuw schrijfwoord) gaat voor.
        let carry = if after.1 != Carry::None { after.1 } else { Carry::Write };
        (out, carry)
    }
}

/// In de gespreksmodus gaat de volledige zin naar Chat. Alleen een los stopzinsdeel
/// wordt eruit gehaald; tekst erna wordt net als bij andere modi genegeerd.
pub fn conversation(text: &str, cfg: &Config) -> Vec<Piece> {
    let c = Ctx::new(text, cfg);
    for i in 0..c.tok.len() {
        if !c.clausedge(i) && (i == 0 || !c.joins(i - 1)) {
            continue;
        }
        let end = c.clause_end(i);
        let part = &text[c.tok[i].0..c.tok[end - 1].1];
        let configured = c.trig.iter().any(|(w, k)| {
            matches!(k, Kind::Piece(Piece::Stop)) && c.phrase_ends_clause(i, w)
        });
        if !configured && !talk::is_stop(part) {
            continue;
        }
        let mut out = Vec::new();
        let mut prefix = i;
        while prefix > 0 && c.joins(prefix - 1) {
            prefix -= 1;
        }
        let before = text[..c.tok[prefix].0].trim();
        if !before.is_empty() {
            out.push(Piece::Chat(before.to_string()));
        }
        out.push(if configured { Piece::Stop } else { Piece::Agent(part.to_string()) });
        return out;
    }
    let text = text.trim();
    if text.is_empty() { Vec::new() } else { vec![Piece::Chat(text.to_string())] }
}

/// Mag dit losse spraakstuk tijdens een "After recording"-opname meteen worden uitgevoerd?
/// Alleen wat zonder AI zeker een opdracht is: toetsen, verstuur-/stopwoord, scrollen, klikken,
/// eigen macro's, en alles na het commandowoord of "hey computer". Gewone tekst en alles waar
/// het intentmodel over moet oordelen blijft in de buffer voor de nauwkeurige eindtranscriptie.
pub fn live_command(text: &str, cfg: &Config) -> bool {
    let actionable = |p: &Piece| !matches!(p, Piece::Text(_) | Piece::Unknown(_) | Piece::Ignored(_) | Piece::Chat(_));
    match cfg.command_detection {
        CommandDetection::Conversation => false,
        CommandDetection::Explicit => {
            let (pieces, carry) = crate::commands::parse_from(text, cfg, Carry::None);
            carry == Carry::None && pieces.first().is_some_and(actionable)
        }
        CommandDetection::Commands => {
            let c = Ctx::new(text, cfg);
            let i = c.skip_filler(0);
            if i >= c.tok.len() {
                return false;
            }
            let prefixed = alternatives(&cfg.command_words)
                .iter()
                .chain(c.trig.iter().filter(|(_, k)| matches!(k, Kind::AgentPrefix)).map(|(w, _)| w))
                .any(|w| words_at(&c.tok, i, w) && i + w.len() < c.tok.len());
            prefixed
                || matches!(c.sequence(i, false), Some((p, Carry::None)) if !p.is_empty() && p.iter().all(actionable))
        }
    }
}

/// Ontleed een stuk herkende tekst. `writing`: tekst die net (hooguit een paar tellen geleden) gedicteerd is.
pub fn parse(text: &str, cfg: &Config, carry: Carry, writing: Option<&str>, ask: &mut Ask) -> (Vec<Piece>, Carry) {
    if cfg.command_detection == CommandDetection::Conversation {
        return (conversation(text, cfg), Carry::None);
    }
    // Opsplitsen bij het commandowoord, "stop typing" en (in de schrijfmodus) het stopwoord.
    let whole = Ctx::new(text, cfg);
    let cmd = alternatives(&cfg.command_words);
    let stop_word = alternatives(&cfg.stop_word);
    let mut segs: Vec<(Carry, usize, usize)> = Vec::new();
    let (mut kind, mut start, mut i) = (carry, 0, 0);
    // Staat er al een schrijfwoord in deze tekst (of is de schrijfmodus aan)? Dan is een
    // commandowoord waarschijnlijk een woord in de gedicteerde tekst; de AI beoordeelt het
    // dan zelf in plaats van het geforceerd als opdracht te behandelen.
    let mut seen_write = kind == Carry::Write;
    while i < whole.tok.len() {
        if whole.clausedge(i) && whole.write_at(i).is_some() {
            seen_write = true;
        }
        let n = cmd.iter().filter(|w| whole.clausedge(i) && words_at(&whole.tok, i, w)).map(|w| w.len()).max();
        let st = whole.stop_typing_at(i);
        let sw = if kind == Carry::Write {
            stop_word.iter().filter(|w| whole.clausedge(i) && whole.phrase_ends_clause(i, w)).map(|w| w.len()).max()
        } else {
            None
        };
        if let Some(n) = n {
            segs.push((kind, start, whole.tok[i].0));
            (kind, start) = (if seen_write { Carry::None } else { Carry::Command }, whole.tok[i + n - 1].1);
            i += n;
        } else if let Some(n) = st {
            // "stop typing": de zin zelf wordt niet getypt; wat erna komt is weer gewone spraak.
            segs.push((kind, start, whole.tok[i].0));
            let mut after = i + n;
            while after < whole.tok.len() && whole.is_filler_word(after) {
                after += 1;
            }
            let from = if after < whole.tok.len() { whole.tok[after].0 } else { text.len() };
            (kind, start) = (Carry::None, from);
            i = after;
        } else if let Some(n) = sw {
            // Het stopwoord werkt ook in de schrijfmodus; de zin blijft staan en wordt als opdracht gelezen.
            segs.push((kind, start, whole.tok[i].0));
            (kind, start) = (Carry::Command, whole.tok[i].0);
            i += n;
        } else {
            i += 1;
        }
    }
    segs.push((kind, start, text.len()));

    let mut out = Vec::new();
    let mut next = Carry::None;
    for (k, s, e) in segs {
        let part = text[s..e].trim_start_matches(|c: char| " ,;:-–.!?".contains(c)).trim_end();
        if tokenize(part).is_empty() {
            next = k;
            continue;
        }
        if k == Carry::Write {
            // Een duidelijk lokaal commando (toets, send, scroll, macro) wordt uitgevoerd en de
            // schrijfmodus blijft aan; AI-klicken, taken en gewone tekst blijven letterlijke tekst.
            let c = Ctx::new(part, cfg);
            let i = c.skip_filler(0);
            if let Some((p, _)) = c.sequence(i, true) {
                let safe = !p.is_empty()
                    && p.iter().all(|x| matches!(x, Piece::Keys(_) | Piece::Send | Piece::Stop | Piece::Scroll(_) | Piece::Command(_)));
                if safe {
                    out.extend(p);
                    next = Carry::Write;
                    continue;
                }
            }
        }
        let (p, c) = if k == Carry::Write { write_all(part, cfg) } else { segment(part, cfg, k == Carry::Command, writing, ask) };
        out.extend(p);
        next = c;
    }
    (out, next)
}

/// De spraakherkenning zet overal een punt achter. Bij een paar losse woorden (een zoekterm, een naam) heb je die
/// niet gezegd en zit hij in de weg: "typ Kladblok" in het startmenu.
fn without_period(t: String) -> String {
    let short = t.split_whitespace().count() <= 3 && t.matches(['.', '!', '?']).count() == 1;
    match t.strip_suffix('.') {
        Some(s) if short => s.to_string(),
        _ => t,
    }
}

/// Het schrijfwoord kwam al vóór de pauze: dit stuk is de tekst.
fn write_all(part: &str, cfg: &Config) -> (Vec<Piece>, Carry) {
    let text = format!("write {part}");
    Ctx::new(&text, cfg).literal(1)
}

/// Alleen een expliciete agenttaak van het intentmodel maakt van een dubbelzinnig
/// schrijfwoord een verzoek om nieuwe inhoud. Al het andere blijft letterlijk.
fn generative_write(
    c: &Ctx,
    start: usize,
    text: &str,
    pieces: &[Piece],
    cfg: &Config,
    forced: bool,
    writing: Option<&str>,
    ask: &mut Ask,
) -> bool {
    if writing.is_some() || pieces.len() != 1 || !matches!(&pieces[0], Piece::Text(_)) {
        return false;
    }
    if c.ambiguous_write_at(c.skip_filler(start)).is_none() {
        return false;
    }
    ask(&ambiguous_write_prompt(text, cfg, forced, writing))
        .as_deref()
        .and_then(|a| read_plan(a, text, cfg, writing.is_some()))
        .is_some_and(|steps| steps.iter().any(|x| matches!(x, Piece::Agent(t) if !talk::is_stop(t))))
}

/// `forced`: er stond een commandowoord voor, dus het is zeker een opdracht.
fn segment(part: &str, cfg: &Config, forced: bool, writing: Option<&str>, ask: &mut Ask) -> (Vec<Piece>, Carry) {
    let c = Ctx::new(part, cfg);
    let configured_stop = c.trig.iter().any(|(w, k)| {
        matches!(k, Kind::Piece(Piece::Stop)) && w.len() == c.tok.len() && words_at(&c.tok, 0, w)
    });
    if configured_stop {
        return (vec![Piece::Stop], Carry::None);
    }
    if talk::is_stop(part) || talk::is_status_question(part) {
        return (vec![Piece::Agent(part.into())], Carry::None);
    }
    // "hey computer, ...": altijd voor de agent, tenzij het iets simpels is
    let i = c.skip_filler(0);
    if let Some((w, _)) = c.trig.iter().find(|(w, k)| matches!(k, Kind::AgentPrefix) && words_at(&c.tok, i, w)) {
        let from = i + w.len();
        if from >= c.tok.len() {
            return (vec![], Carry::Command);
        }
        let rest = clean_instruction(&part[c.tok[from].0..]);
        return match c.sequence(from, false) {
            Some((p, carry)) if !talk::is_stop(&rest) && !p.is_empty() => {
                if generative_write(&c, from, &rest, &p, cfg, forced, writing, ask) {
                    (vec![Piece::Agent(rest)], Carry::None)
                } else {
                    (p, carry)
                }
            }
            _ => (vec![Piece::Agent(rest)], Carry::None),
        };
    }
    if let Some((p, carry)) = c.sequence(0, false) {
        if generative_write(&c, 0, part, &p, cfg, forced, writing, ask) {
            return (vec![Piece::Agent(clean_instruction(part))], Carry::None);
        }
        if p.is_empty() && carry == Carry::None {
            return (vec![Piece::Ignored(part.into())], carry);
        }
        return (p, carry);
    }
    // "..., and then press enter" en "stop dictating" aan het eind hangen nooit van de AI af
    let (head, tail) = split_tail(part, cfg);
    let what = clean_instruction(part);
    let agent = |t: String| if cfg.unknown_command_to_agent { Piece::Agent(t) } else { Piece::Unknown(t) };
    let plan = ask(&prompt(head, cfg, forced, writing))
        .and_then(|a| read_plan(&a, head, cfg, writing.is_some()))
        .map(|steps| {
            if forced {
                steps.into_iter().filter(|piece| !matches!(piece, Piece::Chat(_))).collect()
            } else {
                steps
            }
        });
    let pieces = match plan {
        None => [vec![Piece::Unknown(what)], tail].concat(),
        Some(p) if p.is_empty() && tail.is_empty() => vec![if forced { agent(what) } else { Piece::Ignored(part.into()) }],
        Some(mut p) => {
            if p.len() == 1 && matches!(p[0], Piece::Chat(_)) {
                p[0] = Piece::Chat(what.clone());
            }
            p.extend(tail);
            let has_chat = p.iter().any(|piece| matches!(piece, Piece::Chat(_)));
            match p.iter().position(|x| matches!(x, Piece::Agent(t) if !talk::is_stop(t))) {
                // Gemengde pc- en chatstappen blijven apart en in de opgegeven volgorde.
                Some(_) if has_chat => {}
                // Een taak die niet als laatste komt, of de enige is: de agent krijgt de hele zin
                Some(_) if p.ends_with(&[Piece::Stop]) => p = vec![agent(clean_instruction(head)), Piece::Stop],
                Some(k) if k + 1 < p.len() || p.len() == 1 => p = vec![agent(what)],
                Some(k) if !cfg.unknown_command_to_agent => p[k] = Piece::Unknown(what),
                _ => {}
            }
            p
        }
    };
    (pieces, Carry::None)
}

/// Staart-opdrachten aan het eind van een zin ("..., and then press enter"); ook het
/// verstuur- en stopwoord telt als los zinsdeel. Geeft de tekst ervoor en de opdrachten erna.
fn split_tail<'t>(text: &'t str, cfg: &Config) -> (&'t str, Vec<Piece>) {
    let c = Ctx::new(text, cfg);
    let n = c.tok.len();
    for j in 0..n {
        // Voor de staart moet een grens staan: "and"/"en", een leesteken of een zinsgrens
        if c.edge(j) < Edge::And || c.joins(j) || (j > 0 && c.skip_filler(j) != j) {
            continue;
        }
        let mut out = Vec::new();
        let mut i = j;
        loop {
            i = c.skip_filler(i);
            if i >= n {
                break;
            }
            let end = c.clause_end(i);
            let word = c.trig.iter().find(|(w, k)| {
                w.len() == end - i && words_at(&c.tok, i, w) && matches!(k, Kind::Piece(Piece::Send | Piece::Stop))
            });
            match (direct::keys(&c.words(i, end)), word) {
                (_, Some((_, Kind::Piece(p)))) if i == 0 || c.edge(i) >= Edge::Comma => out.push(p.clone()),
                (Some((combo, true)), _) => out.push(Piece::Keys(combo)),
                _ => {
                    out.clear();
                    break;
                }
            }
            i = end;
        }
        if !out.is_empty() {
            let mut stop = j;
            while stop > 0 && c.joins(stop - 1) {
                stop -= 1;
            }
            return (text[..c.tok[stop].0].trim_end().trim_end_matches([',', ';', ':', '-']).trim_end(), out);
        }
    }
    (text, vec![])
}

// ---------------------------------------------------------------- de AI-vraag

const AMBIGUOUS_WRITE_CONTEXT: &str = "Context: the write word in this phrase is ambiguous: it can introduce literal dictation or a request to create new content.";

fn ambiguous_write_prompt(text: &str, cfg: &Config, forced: bool, writing: Option<&str>) -> String {
    format!("{AMBIGUOUS_WRITE_CONTEXT}\n{}", prompt(text, cfg, forced, writing))
}

pub fn prompt(text: &str, cfg: &Config, forced: bool, writing: Option<&str>) -> String {
    let own: Vec<String> = cfg
        .commands
        .iter()
        .enumerate()
        .filter(|(_, c)| c.enabled && !c.phrase.trim().is_empty())
        .map(|(i, c)| format!("{}: \"{}\"", i + 1, c.phrase))
        .collect();
    let own = if own.is_empty() {
        String::new()
    } else {
        format!("- {{\"do\":\"own\",\"n\":1}}: one of the user's own commands. They are {}.\n", own.join(", "))
    };
    let context = match writing {
        Some(w) => format!(
            "\nVery important: two seconds ago the speaker was still dictating this text: \"{w}\", and this is what came next. So these words are \
             either the rest of that text or a new command. Is it a command, give its steps. Is it only an outburst about the computer (\"oh my \
             god\", \"it works\"), answer {{\"steps\":[]}}. Anything else that could be in the same text, also a statement or a question, IS the \
             rest of the text: then answer with one step {{\"do\":\"write\",\"after\":\"(continued)\",\"text\":\"...\"}} that holds all the new \
             words. Rule 3 below does not count for that.\n"
        ),
        None => String::new(),
    };
    let sure = if forced { "\nThe speaker explicitly said \"command\" first, so this IS a command: give at least one computer action step.\n" } else { "" };
    // Regel 3: spraak die geen commando is. Met chat_questions gaat wat de spreker aan de
    // assistent richt en wat onmogelijk een pc-opdracht kan zijn naar de chat in plaats van
    // naar "geen commando"; spraak aan andere mensen blijft genegeerd.
    let noise_rule = if cfg.chat_questions {
        "3. The microphone also picks up speech that is not a command. If the speaker is clearly talking to other people or to themselves, or it is an exclamation, laughter or a single unclear word, answer {\"steps\":[]}: that is not for the assistant. But if the speaker is addressing the assistant and what they said could not possibly be a PC command - small talk, a remark, an opinion, a story, telling what happened - treat it as conversation and use a chat step (rule 4), not empty steps. A sentence that asks for something this computer can do (open, close, search, go to, remove, select, scroll, play, send, turn on) is a command.\n\n"
    } else {
        "3. The microphone also picks up things that are not for the computer: exclamations, laughter, single unclear words, remarks about how it is going, telling what happened or what someone or something did (\"it opened a new tab\", \"hij heeft geklikt\"), explanations of what a command is, names or words that say no action, stories, and talking to other people. For those answer {\"steps\":[]}. A sentence that asks for something this computer can do (open, close, search, go to, remove, select, scroll, play, send, turn on) is a command.\n\n"
    };
    let chat_rule = if cfg.chat_questions {
        "4. Distinguish PC actions from conversation. If the speaker wants an answer, explanation, opinion or information (including \"look up ...\" or \"tell me how ... works\"), or is simply talking to the assistant (small talk, remarks, stories, sharing something that could not possibly be a PC command), use a chat step for that part instead of performing it on the PC, even when phrased as a command. Use recent context only to resolve references. Do NOT use chat for an explicit PC operation (open, click, press, change or send), for searching within a named app or website, or after an explicit command word. When a PC action is clear, choose it; when unsure between action and information, choose the PC action.\n\n"
    } else {
        ""
    };
    let chat_step = if cfg.chat_questions {
        "- {\"do\":\"chat\",\"text\":\"the full request or remark\"}: answer conversationally in Chat, without PC actions. Copy what they said, do not answer it yourself. Use only for rule 4.\n"
    } else {
        ""
    };
    let web_task = if cfg.chat_questions { "searching within a named app or site, or explicitly operating the browser" } else { "searching the web" };
    let task_order = if cfg.chat_questions {
        "If a request also has a chat part, use separate ordered task and chat steps."
    } else {
        "If any part needs this, give ONE task step for the whole request."
    };
    format!(
        "Someone controls their Windows computer by voice, in any language. Turn what they said into steps for the computer. \
         Speech recognition can mishear words.\n\nThey said: \"{text}\"\n{context}{sure}\n\
         Rules:\n\
         1. Assume it is a COMMAND. Naming a key, or saying press / hit / druk, is always the key itself and never text.\n\
         2. Text is typed ONLY after a write word: write, type, schrijf, typ, or that word in another language. Then copy the words after it \
         exactly as they were said, until the speaker goes back to a command (\"write see you soon and then press enter\" types \
         \"see you soon\"). Without a write word there is never a write step, whatever they said. EXCEPTION: an ambiguous write word \
         can instead introduce a request to CREATE new content. If the speaker asks for a poem, story, email, essay, code, summary, \
         ideas or similar new content, do NOT copy the request as text. Answer one task step for the full request so the agent creates \
         the content. Examples: \"write a short poem about a fox\" and \"schrijf een kort gedicht over een vos\" are tasks; \"write hello\" \
         and \"write see you tomorrow\" are literal write steps. \"type\" and explicitly configured write words are always literal. \
         When unsure, choose the literal write step. This exception overrides rule 3.\n\
         {noise_rule}{chat_rule}Possible steps:\n\
         - {{\"do\":\"keys\",\"keys\":\"ctrl+a, backspace\"}}: press keys, several separated by commas. Names: ctrl shift alt win enter tab escape \
         space backspace delete up down left right home end pageup pagedown f1-f24 volumeup volumedown mute playpause next prev, letters, digits. \
         Use this for everything a common shortcut does in the window that is open now: select all, remove or clear the text (ctrl+a, backspace), \
         remove the last word (ctrl+backspace), copy, paste, undo, new tab, close tab, go back (alt+left), refresh, zoom in (ctrl+plus), zoom out (ctrl+minus), volume. Not for \
         sending something to someone, deleting files, closing programs or shutting down: those are a task.\n\
         - {{\"do\":\"scroll\",\"dir\":\"up|down\",\"amount\":\"little|normal|all\"}}\n\
         - {{\"do\":\"click\",\"target\":\"what to click, in the speaker's words\",\"button\":\"left|right|double\"}}: click something on the screen\n\
         - {{\"do\":\"click_here\",\"button\":\"left|right|double\"}}: click where the mouse already is\n\
         - {{\"do\":\"write\",\"after\":\"the write word they said\",\"text\":\"the exact words to type\"}}\n\
         - {{\"do\":\"send\"}}: they say to send what is already typed, nothing more\n\
         {chat_step}{own}\
         - {{\"do\":\"cancel\"}}: the computer must stop what it is doing\n\
         - {{\"do\":\"task\",\"task\":\"the full request\"}}: anything else, for an assistant that can see the screen: opening or closing programs, \
         {web_task}, sending someone a message, changing settings, everything that needs several clicks, or creating new content \
         such as a poem, story, email, code or ideas. The agent must produce requested content itself, not copy the request as text. \
         {task_order}\n\n\
         Keep the order in which they were said. Answer with JSON only: {{\"steps\":[...]}}"
    )
}

/// Waar staat `part` woord voor woord in `said`? Geeft de byte-posities (begin, eind) van de laatste plek.
fn find_words(part: &str, said: &str) -> Option<(usize, usize)> {
    let (p, s) = (tokenize(part), tokenize(said));
    if p.is_empty() {
        return None;
    }
    let hit = s.windows(p.len()).rev().find(|w| w.iter().zip(&p).all(|(a, b)| a.2 == b.2));
    hit.map(|w| (w[0].0, w[w.len() - 1].1))
        // Talen zonder spaties (Chinees, Japans): als stukje van de zin
        .or_else(|| part.chars().any(|c| c >= '\u{2E80}').then(|| said.rfind(part).map(|i| (i, i + part.len()))).flatten())
}

/// De afspraak met de gebruiker: typen kan alleen na een schrijfwoord, en alleen wat er echt gezegd is.
fn may_type(after: &str, text: &str, said: &str, writing: bool) -> bool {
    let Some((start, _)) = find_words(text, said) else { return false };
    if writing && after.contains("continued") {
        return true;
    }
    // Een schrijfwoord is kort en komt voor de tekst
    tokenize(after).len() <= 2 && find_words(after, &said[..start]).is_some()
}

/// Antwoord van de AI naar stappen. `None` als het onbruikbaar is.
pub fn read_plan(answer: &str, said: &str, cfg: &Config, writing: bool) -> Option<Vec<Piece>> {
    let v: Value = serde_json::from_str(answer.get(answer.find('{')?..=answer.rfind('}')?)?).ok()?;
    let how = |s: &Value| match s.get("button").and_then(|b| b.as_str()) {
        Some("right") => How::Right,
        Some("double") => How::Double,
        _ => How::Left,
    };
    let mut out = Vec::new();
    for s in v.get("steps")?.as_array()? {
        let get = |k: &str| s.get(k).and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        out.push(match get("do").as_str() {
            "keys" => {
                let k = get("keys").to_lowercase().replace(' ', "").replace(',', ", ");
                if k.is_empty() || input::validate_combo(&k).is_err() {
                    // Wel een opdracht, maar geen toets die wij kennen: laat de agent het doen
                    return Some(vec![Piece::Agent(said.into())]);
                }
                Piece::Keys(k)
            }
            "scroll" => {
                let n = match get("amount").as_str() {
                    "little" => 2,
                    "all" => 100,
                    _ => 5,
                };
                Piece::Scroll(if get("dir") == "up" { -n } else { n })
            }
            "click" if !get("target").is_empty() => Piece::AiClick(clean_instruction(&get("target")), how(s)),
            "click" | "click_here" => Piece::ClickHere(how(s)),
            "write" => {
                let (after, text) = (get("after"), get("text"));
                if !may_type(&after, &text, said, writing) {
                    continue;
                }
                Piece::Text(if writing { clean_before(&text) } else { without_period(clean_before(&text)) })
            }
            "chat" if cfg.chat_questions && !get("text").is_empty() => Piece::Chat(get("text")),
            "chat" => return None,
            "send" => Piece::Send,
            "own" => {
                // Een ongeldig of uitgeschakeld macro-nummer slaat alleen deze stap over;
                // anders vervalt het hele plan door één foutieve index
                let Some(i) = s.get("n").and_then(|n| n.as_u64()).and_then(|n| (n as usize).checked_sub(1)) else { continue };
                if !cfg.commands.get(i).is_some_and(|c| c.enabled) {
                    continue;
                }
                Piece::Command(i)
            }
            "cancel" => Piece::Agent("stop".into()),
            "task" => Piece::Agent(clean_instruction(&get("task"))),
            _ => return None,
        });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        let mut c = Config::default();
        c.send_word = "send, verstuur".into();
        c.stop_word = "stop dictating".into();
        c.commands[1].phrase = "select everything".into();
        // Zonder de standaard "backspace"-macro, zodat deze tests de directe toetsherkenning testen.
        c.commands.truncate(2);
        c
    }

    /// Zonder AI: een dubbelzinnig schrijfwoord valt terug op letterlijke tekst;
    /// elke andere onverwachte AI-vraag is een fout.
    fn local(text: &str) -> Vec<Piece> {
        parse(text, &cfg(), Carry::None, None, &mut |q| {
            if q.starts_with(AMBIGUOUS_WRITE_CONTEXT) {
                None
            } else {
                panic!("asked the AI about {text:?}")
            }
        })
        .0
    }

    /// Wat er zonder AI niet opgelost kan worden.
    fn needs_ai(text: &str) -> bool {
        let mut asked = false;
        parse(text, &cfg(), Carry::None, None, &mut |_| {
            asked = true;
            None
        });
        asked
    }

    fn t(s: &str) -> Piece {
        Piece::Text(s.into())
    }

    #[test]
    fn live_command_only_accepts_clear_commands() {
        let c = cfg();
        for said in ["Press enter.", "Okay, press enter.", "Send.", "Scroll down.", "Select everything.", "Stop dictating.", "Hey computer, open Chrome.", "Command open the settings."] {
            assert!(live_command(said, &c), "{said}");
        }
        for said in ["Okay.", "Write dear John, how are you?", "I hope you are well.", "Open Chrome.", "Press enter and write hello.", "Hey computer.", "What time is it?"] {
            assert!(!live_command(said, &c), "{said}");
        }
    }

    #[test]
    fn live_command_respects_the_detection_mode() {
        let mut c = cfg();
        c.command_detection = CommandDetection::Explicit;
        assert!(live_command("Command press enter.", &c));
        assert!(!live_command("Press enter.", &c), "without the command word it is text");
        assert!(!live_command("Command", &c), "a lone command word waits for the next part");
        c.command_detection = CommandDetection::Conversation;
        assert!(!live_command("Press enter.", &c));
    }
    fn k(s: &str) -> Piece {
        Piece::Keys(s.into())
    }
    fn c(s: &str) -> Piece {
        Piece::AiClick(s.into(), How::Left)
    }

    #[test]
    fn keys_are_always_commands() {
        for s in ["Press Enter.", "press enter", "Enter.", "Okay, press the enter key.", "Druk op Enter.", "Command, press Enter", "Hey computer, press enter."] {
            assert_eq!(local(s), vec![k("enter")], "{s}");
        }
        assert_eq!(local("Okay, select everything, backspace."), vec![Piece::Command(1), k("backspace")]);
        assert_eq!(local("Command-scroll up."), vec![Piece::Scroll(-5)]);
        assert_eq!(local("No, scroll up all the way."), vec![Piece::Scroll(-100)]);
    }

    #[test]
    fn write_is_typed() {
        assert_eq!(local("Write feet pictures."), vec![t("feet pictures.")]);
        assert_eq!(local("Write I will be there soon."), vec![t("I will be there soon.")]);
        assert_eq!(local("Schrijf: ik verstuur het morgen."), vec![t("ik verstuur het morgen.")]);
        assert_eq!(local("Schreibe Hallo Welt"), vec![t("Hallo Welt")]);
        // Direct na het schrijfwoord is ook "press enter" tekst
        assert_eq!(local("Write press enter"), vec![t("press enter")]);
        assert_eq!(local("Write: you have to press enter to continue."), vec![t("you have to press enter to continue.")]);
        assert_eq!(local("Write just the two words of feed pics."), vec![t("feed pics.")]);
        assert_eq!(local("Write \"hello\""), vec![t("\"hello\"")]);
        // Leestekens aan het einde blijven deel van de letterlijke tekst.
        assert_eq!(local("Write wait,"), vec![t("wait,")]);
        assert_eq!(local("Write note:"), vec![t("note:")]);
    }

    #[test]
    fn generative_write_requests_go_to_the_agent() {
        let generative = |text: &str| {
            parse(text, &cfg(), Carry::None, None, &mut |q| {
                assert!(q.starts_with(AMBIGUOUS_WRITE_CONTEXT), "wrong prompt: {q}");
                Some(r#"{"steps":[{"do":"task","task":"create the requested content"}]}"#.into())
            })
            .0
        };
        assert_eq!(
            generative("Write a short poem about a fox."),
            vec![Piece::Agent("Write a short poem about a fox".into())]
        );
        assert_eq!(
            generative("Schrijf een kort gedicht over een vos."),
            vec![Piece::Agent("Schrijf een kort gedicht over een vos".into())]
        );
        assert_eq!(
            generative("Hey computer, write a short poem about a fox."),
            vec![Piece::Agent("write a short poem about a fox".into())]
        );
        // Zonder bruikbaar AI-antwoord blijft de oude letterlijke fallback behouden.
        assert_eq!(local("Write a short poem about a fox."), vec![t("a short poem about a fox.")]);
    }

    #[test]
    fn literal_write_words_bypass_the_generative_classifier() {
        let mut no = |_: &str| -> Option<String> { panic!("literal write words may not ask the AI") };
        for word in ["Type", "Typ", "Tippe", "Digite"] {
            let said = format!("{word} a short poem about a fox.");
            assert_eq!(
                parse(&said, &cfg(), Carry::None, None, &mut no).0,
                vec![t("a short poem about a fox.")],
                "{said}"
            );
        }
        let mut cfg = cfg();
        cfg.write_words = "write".into();
        assert_eq!(
            parse("Write a short poem about a fox.", &cfg, Carry::None, None, &mut no).0,
            vec![t("a short poem about a fox.")]
        );
    }

    #[test]
    fn write_then_command() {
        assert_eq!(
            local("Select everything, press backspace, and then write feet pics, and then press enter."),
            vec![Piece::Command(1), k("backspace"), t("feet pics"), k("enter")]
        );
        assert_eq!(
            local("Select everything and press backspace. Then write: feet pics."),
            vec![Piece::Command(1), k("backspace"), t("feet pics.")]
        );
        assert_eq!(
            local("Okay, type just the two words feet pictures and then press the enter key."),
            vec![t("feet pictures"), k("enter")]
        );
        assert_eq!(local("Write feed pigs and press enter."), vec![t("feed pigs"), k("enter")]);
        assert_eq!(local("Write hello, press tab, write world"), vec![t("hello"), k("tab"), t("world")]);
        assert_eq!(local("Klik op Start en typ Notepad."), vec![c("Start"), t("Notepad.")]);
        assert_eq!(local("Schrijf Hallo Wereld en druk dan op Enter."), vec![t("Hallo Wereld"), k("enter")]);
        assert_eq!(local("Druk op tab en schrijf dan hallo daar."), vec![k("tab"), t("hallo daar.")]);
        assert_eq!(local("Write I was taller then he was"), vec![t("I was taller then he was")]);
        assert_eq!(local("Schrijf het is groter dan enter"), vec![t("het is groter dan enter")]);
        assert_eq!(local("Write: See you tomorrow! Send."), vec![t("See you tomorrow!"), Piece::Send]);
        assert_eq!(local("Schrijf: ik kom later. Commando verstuur."), vec![t("ik kom later."), Piece::Send]);
        assert_eq!(local("Write hello. Stop dictating."), vec![t("hello"), Piece::Stop]);
        // Een klik in getypte tekst alleen na een nieuwe zin of "then"
        assert_eq!(local("Write go to the site, and click on the link"), vec![t("go to the site, and click on the link")]);
        assert_eq!(local("Write hello there and then click on send"), vec![t("hello there"), c("send")]);
    }

    #[test]
    fn clicks() {
        assert_eq!(local("Klik op Crazy Clips."), vec![c("Crazy Clips")]);
        assert_eq!(local("Click on the Firefox icon on the bottom."), vec![c("the Firefox icon on the bottom")]);
        assert_eq!(local("Klik met rechtermuis op MQIZZZ."), vec![Piece::AiClick("MQIZZZ".into(), How::Right)]);
        assert_eq!(local("Dubbelklik."), vec![Piece::ClickHere(How::Double)]);
        // "and" kan bij de naam horen: dat mag de AI uitzoeken
        assert!(needs_ai("Click on Friends and Chat."));
        assert!(needs_ai("Okay, click on afbeeldingen, which means pictures."));
    }

    #[test]
    fn click_here_is_at_the_mouse() {
        // "click here" betekent: klik waar de muis staat, niet zoeken naar een knop "here"
        assert_eq!(local("Click here."), vec![Piece::ClickHere(How::Left)]);
        assert_eq!(local("Right click here."), vec![Piece::ClickHere(How::Right)]);
        assert_eq!(local("Klik hier."), vec![Piece::ClickHere(How::Left)]);
        // Maar "click here to continue" is geen duidelijke opdracht: de AI beoordeelt de zin
        assert!(needs_ai("Click here to continue."));
    }

    #[test]
    fn zero_words_do_not_panic() {
        // Regressie: "the 0 words" liet counted_words de hele zin consumeren, waardoor literal()
        // buiten de tokens indexeerde (paniek). Nu gewoon tekst.
        let pieces = local("Write the 0 words.");
        assert!(matches!(pieces.as_slice(), [Piece::Text(_)]), "{pieces:?}");
        let pieces = parse("the 0 words", &cfg(), Carry::Write, None, &mut |_| None).0;
        assert!(matches!(pieces.as_slice(), [Piece::Text(_)]), "{pieces:?}");
    }

    #[test]
    fn never_types_without_write_word() {
        assert!(matches!(local("Okay.")[..], [Piece::Ignored(_)]));
        for s in ["Oh my God.", "Open Discord.", "Feed pigs.", "Remove all the text.", "Remove all the text. Write feet pictures."] {
            assert!(needs_ai(s), "{s}");
        }
        // Verzint de AI tekst, of een schrijfwoord dat er niet was, dan wordt er niets getypt
        let mut ai = |_: &str| Some(r#"{"steps":[{"do":"write","after":"write","text":"Feed pigs"}]}"#.to_string());
        assert_eq!(parse("Feed pigs.", &cfg(), Carry::None, None, &mut ai).0, vec![Piece::Ignored("Feed pigs.".into())]);
        // Mislukt de AI, dan ook niet
        assert_eq!(parse("Open Discord.", &cfg(), Carry::None, None, &mut |_| None).0, vec![Piece::Unknown("Open Discord".into())]);
    }

    #[test]
    fn plans_from_the_ai() {
        let run = |said: &str, answer: &str, writing: Option<&str>| parse(said, &cfg(), Carry::None, writing, &mut |_| Some(answer.into())).0;
        assert_eq!(
            run(
                "Remove all the text. Write feet pictures.",
                r#"{"steps":[{"do":"keys","keys":"Ctrl+A, Backspace"},{"do":"write","after":"Write","text":"feet pictures"}]}"#,
                None
            ),
            vec![k("ctrl+a, backspace"), t("feet pictures")]
        );
        // Een taak met nog iets erna: de agent doet het geheel
        assert_eq!(
            run("Open Spotify and pause it", r#"{"steps":[{"do":"task","task":"open Spotify"},{"do":"keys","keys":"playpause"}]}"#, None),
            vec![Piece::Agent("Open Spotify and pause it".into())]
        );
        // "press enter" en "stop dictating" aan het eind komen nooit van de AI
        let none = r#"{"steps":[]}"#;
        assert_eq!(run("Oh my god. Press enter.", none, None), vec![k("enter")]);
        assert_eq!(run("Wait, I don't want that. Stop dictating. Stop dictating.", none, None), vec![Piece::Stop, Piece::Stop]);
        let open = r#"{"steps":[{"do":"task","task":"open Discord"}]}"#;
        assert_eq!(run("Open Discord. Stop dictating.", open, None), vec![Piece::Agent("Open Discord".into()), Piece::Stop]);
        assert_eq!(run("Open Discord and press enter.", open, None), vec![Piece::Agent("Open Discord and press enter".into())]);
        // Een toets die niet bestaat: de agent mag het proberen
        assert_eq!(run("Do the thing", r#"{"steps":[{"do":"keys","keys":"banana"}]}"#, None), vec![Piece::Agent("Do the thing".into())]);
        assert_eq!(run("Do the thing", "sorry", None), vec![Piece::Unknown("Do the thing".into())]);
        // Een heel stuk zin is geen schrijfwoord (dit deed mistral-small echt)
        let odd = r#"{"steps":[{"do":"write","after":"toegevoegd, dat ook. Dat was","text":"pretty cool."}]}"#;
        let said = "En hij heeft een nieuw tab toegevoegd, dat ook. Dat was pretty cool.";
        assert_eq!(run(said, odd, None), vec![Piece::Ignored(said.into())]);
        assert_eq!(run("写你好", r#"{"steps":[{"do":"write","after":"写","text":"你好"}]}"#, None), vec![t("你好")]);
        // Doorpraten na "write"
        let more = r#"{"steps":[{"do":"write","after":"(continued)","text":"I will be late today."}]}"#;
        assert_eq!(run("I will be late today.", more, Some("Hi Bob.")), vec![t("I will be late today.")]);
        assert_eq!(run("I will be late today.", more, None), vec![Piece::Ignored("I will be late today.".into())]);
    }

    #[test]
    fn informational_questions_can_go_to_chat() {
        let mut asked = 0;
        let pieces = parse("Can you tell me how this works?", &cfg(), Carry::None, None, &mut |q| {
            asked += 1;
            assert!(q.contains("\"do\":\"chat\""), "chat step missing from prompt");
            Some(r#"{"steps":[{"do":"chat","text":"answer this question"}]}"#.into())
        })
        .0;
        assert_eq!(asked, 1);
        assert_eq!(pieces, vec![Piece::Chat("Can you tell me how this works".into())]);
    }

    #[test]
    fn explicit_commands_never_become_chat() {
        let pieces = parse("Command, can you tell me how this works?", &cfg(), Carry::None, None, &mut |_| {
            Some(r#"{"steps":[{"do":"chat","text":"answer instead of acting"}]}"#.into())
        })
        .0;
        assert!(matches!(pieces.as_slice(), [Piece::Agent(_)]), "{pieces:?}");
    }

    #[test]
    fn chat_classification_can_be_disabled() {
        let mut cfg = cfg();
        cfg.chat_questions = false;
        assert!(!prompt("Look up how this works", &cfg, false, None).contains("\"do\":\"chat\""));
        assert!(read_plan(
            r#"{"steps":[{"do":"chat","text":"answer"}]}"#,
            "Look up how this works",
            &cfg,
            false,
        )
        .is_none());
    }

    #[test]
    fn obvious_chat_is_routed_to_chat_not_unknown() {
        // Met chat_questions stuurt regel 3 een duidelijk gesprek (dat onmogelijk een
        // pc-opdracht kan zijn) naar de chat in plaats van naar "geen commando".
        let p = prompt("I had a really nice day today.", &cfg(), false, None);
        assert!(p.contains("could not possibly be a PC command"), "obvious chat must go to chat: {p}");
        assert!(p.contains("talking to other people"), "speech to others stays ignored: {p}");
        // Zonder chat_questions blijft de oude regel 3 en is er geen chatstap.
        let mut off = cfg();
        off.chat_questions = false;
        let p = prompt("I had a really nice day today.", &off, false, None);
        assert!(!p.contains("could not possibly be a PC command"));
        assert!(!p.contains("\"do\":\"chat\""));
        // Een chatstap van het model voor een gewone mededeling wordt een Chat-stuk
        // met de hele zin, niet een "I don't know how to do this".
        let pieces = parse("I had a really nice day today.", &cfg(), Carry::None, None, &mut |_| {
            Some(r#"{"steps":[{"do":"chat","text":"small talk"}]}"#.into())
        })
        .0;
        assert_eq!(pieces, vec![Piece::Chat("I had a really nice day today".into())]);
    }

    #[test]
    fn mixed_agent_and_chat_steps_keep_their_order() {
        let pieces = parse("Open Discord. Can you explain how it works?", &cfg(), Carry::None, None, &mut |_| {
            Some(r#"{"steps":[{"do":"task","task":"open Discord"},{"do":"chat","text":"explain how it works"}]}"#.into())
        })
        .0;
        assert!(matches!(pieces.first(), Some(Piece::Agent(_))), "{pieces:?}");
        assert!(matches!(pieces.get(1), Some(Piece::Chat(_))), "{pieces:?}");
        assert_eq!(pieces.len(), 2);
    }

    #[test]
    fn conversation_mode_never_executes_pc_actions() {
        let mut cfg = cfg();
        cfg.command_detection = CommandDetection::Conversation;
        let mut no_ai = |_: &str| panic!("conversation mode must not need the intent model");
        for said in ["Press enter.", "Type hello.", "Open Discord.", "How do I stop Discord?"] {
            let (pieces, carry) = parse(said, &cfg, Carry::None, None, &mut no_ai);
            assert_eq!(carry, Carry::None);
            assert_eq!(pieces, vec![Piece::Chat(said.into())], "{said}");
        }
    }

    #[test]
    fn conversation_mode_preserves_mixed_stop_phrases() {
        let mut cfg = cfg();
        cfg.command_detection = CommandDetection::Conversation;
        let mut no_ai = |_: &str| panic!("conversation mode must not need the intent model");
        let pieces = parse("Open Discord. Stop task. Press enter.", &cfg, Carry::None, None, &mut no_ai).0;
        assert_eq!(pieces.len(), 2, "text after the stop must be ignored: {pieces:?}");
        assert!(matches!(&pieces[0], Piece::Chat(text) if text == "Open Discord."));
        assert!(matches!(&pieces[1], Piece::Agent(text) if talk::is_stop(text)));

        let pieces = parse("Open Discord and stop task and press enter", &cfg, Carry::None, None, &mut no_ai).0;
        assert_eq!(pieces.len(), 2, "an unpunctuated joined stop must work: {pieces:?}");
        assert!(matches!(&pieces[0], Piece::Chat(text) if text == "Open Discord"));
        assert!(matches!(&pieces[1], Piece::Agent(text) if talk::is_stop(text)));

        let pieces = parse("Press enter. Stop dictating.", &cfg, Carry::None, None, &mut no_ai).0;
        assert!(matches!(pieces.first(), Some(Piece::Chat(_))), "{pieces:?}");
        assert!(matches!(pieces.get(1), Some(Piece::Stop)), "{pieces:?}");
        assert!(!pieces.iter().any(|piece| matches!(piece, Piece::Keys(_))));
    }

    #[test]
    fn stop_and_agent() {
        assert_eq!(local("Stop."), vec![Piece::Agent("Stop.".into())]);
        assert_eq!(local("Stop task."), vec![Piece::Agent("Stop task.".into())]);
        assert_eq!(local("Ben je klaar?"), vec![Piece::Agent("Ben je klaar?".into())]);
        assert_eq!(local("Hey computer, open Spotify and play jazz."), vec![Piece::Agent("open Spotify and play jazz".into())]);
        assert_eq!(local("Oké, stop dictating."), vec![Piece::Stop]);
        let mut cfg = cfg();
        cfg.stop_word = "stop speech control".into();
        let mut no = |_: &str| -> Option<String> { panic!("asked the AI") };
        assert_eq!(parse("Stop speech control.", &cfg, Carry::None, None, &mut no).0, vec![Piece::Stop]);
    }

    #[test]
    fn words_split_by_a_pause() {
        let mut no = |_: &str| -> Option<String> { panic!("asked the AI") };
        let (p, carry) = parse("Okay, write", &cfg(), Carry::None, None, &mut no);
        assert_eq!((p, carry), (vec![], Carry::Write));
        assert_eq!(parse("feet pictures, press enter", &cfg(), carry, None, &mut no).0, vec![t("feet pictures"), k("enter")]);
        let (p, carry) = parse("Commando.", &cfg(), Carry::None, None, &mut no);
        assert_eq!((p, carry), (vec![], Carry::Command));
    }

    #[test]
    fn typing_stays_on_until_stop_typing() {
        let mut no = |_: &str| -> Option<String> { panic!("asked the AI") };
        // "type" zet de schrijfmodus aan; die blijft aan staan over pauzes heen.
        let (p, carry) = parse("Type hello.", &cfg(), Carry::None, None, &mut no);
        assert_eq!((p, carry), (vec![t("hello.")], Carry::Write));
        let (p, carry) = parse("How are you.", &cfg(), carry, None, &mut no);
        assert_eq!((p, carry), (vec![t("How are you.")], Carry::Write));
        // Een duidelijk lokaal commando wordt uitgevoerd; de schrijfmodus blijft aan.
        let (p, carry) = parse("Press enter.", &cfg(), carry, None, &mut no);
        assert_eq!((p, carry), (vec![k("enter")], Carry::Write));
        // "stop typing" zet de modus uit, zonder iets te typen.
        let (p, carry) = parse("Stop typing.", &cfg(), carry, None, &mut no);
        assert_eq!((p, carry), (vec![], Carry::None));
        // Daarna is spraak weer een commando.
        assert_eq!(parse("Press enter.", &cfg(), carry, None, &mut no).0, vec![k("enter")]);
        // Het stopwoord werkt ook midden in de schrijfmodus.
        let (_, carry) = parse("Type hello.", &cfg(), Carry::None, None, &mut no);
        assert_eq!(carry, Carry::Write);
        assert_eq!(parse("Stop dictating.", &cfg(), carry, None, &mut no).0, vec![Piece::Stop]);
        // "stop typing" midden in één stuk tekst.
        let (p, carry) = parse("Type hello. Stop typing.", &cfg(), Carry::None, None, &mut no);
        assert_eq!((p, carry), (vec![t("hello.")], Carry::None));
        // Met een vulwoord erachter werkt "stop typing" ook.
        let (_, carry) = parse("Type hello.", &cfg(), Carry::None, None, &mut no);
        let (p, carry) = parse("Stop typing please.", &cfg(), carry, None, &mut no);
        assert_eq!((p, carry), (vec![], Carry::None));
        // Een commandowoord in gedicteerde tekst is geen geforceerde opdracht meer:
        // de AI beoordeelt de rest zelf (hier: gewone tekst, dus niets uitgevoerd).
        let mut ai = |_: &str| Some(r#"{"steps":[]}"#.to_string());
        let (p, carry) = parse("Type hello. Command performance was great.", &cfg(), Carry::None, None, &mut ai);
        assert_eq!(p, vec![t("hello."), Piece::Ignored("performance was great.".into())]);
        assert_eq!(carry, Carry::None);
    }

    /// Van stem tot opdracht: een Mistral-stem spreekt de zin in, die wordt herkend en ontleed. Doet niets op het scherm.
    #[test]
    #[ignore]
    fn spoken_commands() {
        let cfg = Config::load();
        let cases = [
            "Press Enter.", "Druk op enter.", "Enter.", "Backspace.", "Press control A.", "Scroll naar beneden.", "Scroll up.",
            "Write see you tomorrow, and then press enter.", "Schrijf hallo wereld, en druk dan op enter.", "Schrijf ik ben er morgen niet.",
            "Klik op Start en typ Kladblok.", "Select everything and press backspace.", "Open Discord.", "Klik met rechtermuisknop op het bestand.",
        ];
        std::thread::scope(|s| {
            let hs: Vec<_> = cases
                .iter()
                .map(|say| {
                    let cfg = &cfg;
                    s.spawn(move || {
                        let wav = crate::api::mistral_speech(cfg, say).map(crate::win::fix_wav_header).unwrap();
                        let heard = crate::api::transcribe(cfg, wav).unwrap();
                        let mut ai = "";
                        let (p, _) = parse(&heard, cfg, Carry::None, None, &mut |q| {
                            ai = " (AI)";
                            crate::api::vision_with(cfg, Some(&cfg.mistral_command_model), q, &[]).ok()
                        });
                        format!("{say:?} heard as {heard:?} -> {p:?}{ai}")
                    })
                })
                .collect();
            for h in hs {
                println!("  {}", h.join().unwrap());
            }
        });
    }

    /// Echte zinnen uit het logboek van 24 en 25 december, met wat er had moeten gebeuren. Doet niets op het scherm.
    /// `SPRAAK_MODEL=mistral-5-nano` kiest een ander model.
    #[test]
    #[ignore]
    fn bench_intent() {
        let mut cfg = Config::load();
        cfg.vision_provider = crate::config::VisionProvider::Mistral;
        let model = std::env::var("SPRAAK_MODEL").unwrap_or(cfg.mistral_command_model.clone());
        // Verwacht: 0 niets, a taak, c klik, k+toetsen, s scroll, t+tekst, | tussen stappen, / tussen alternatieven
        let log_cases: &[(&str, &str)] = &[
            ("Open Discord.", "a"),
            ("Open Steam.", "a"),
            ("Click on Friends and Chat.", "c"),
            ("Op Steam, klik op Friends and Chat.", "c/a"),
            ("Okay, click on afbeeldingen, which means pictures.", "c"),
            ("Selecteer alles.", "kctrl+a/m"),
            ("Remove all the text.", "kctrl+a, backspace/kctrl+a, delete/m|kbackspace"),
            ("No, this is a command. Remove all the text.", "kctrl+a, backspace/kctrl+a, delete/m|kbackspace"),
            ("Remove all the text. Write feet pictures.", "kctrl+a, backspace|tfeet pictures/m|kbackspace|tfeet pictures"),
            ("Feed pigs. Okay, remove the text here and type feed pigs and press enter.", "kctrl+a, backspace|tfeed pigs|kenter/m|kbackspace|tfeed pigs|kenter"),
            ("Remove everything, select everything, press backspace, and then write feet pics, and then press enter.",
                "kctrl+a, backspace|tfeet pics|kenter/m|kbackspace|tfeet pics|kenter/kctrl+a, backspace, ctrl+a, backspace|tfeet pics|kenter/kctrl+a, backspace|m|kbackspace|tfeet pics|kenter"),
            ("And remove it by pressing backspace. And then write feedpix. And then this is a command again. Press enter.", "kbackspace|tfeedpix|kenter"),
            ("Okay, you know how I differentiate between commands and what you have to write literally? So this is a command. I want you to select everything and remove it by pressing backspace and then write. So not a command. So then you write feet pictures and then it's a command again. I want you to press the enter key.",
                "kctrl+a, backspace|tfeet pictures|kenter/m|kbackspace|tfeet pictures|kenter/kctrl+a|kbackspace|tfeet pictures|kenter"),
            ("Google search feet pictures.", "a"),
            ("Ga terug naar Steam, klik op de persoon, zet een OP in de friendslist en open de chat.", "a"),
            ("Stuur dat smikkelpret een bericht.", "a"),
            ("Shut down the PC.", "a"),
            ("Zie je de tekst MQEZZZ? Ik wil dat je daar met rechtermuisknop op klikt.", "c/a"),
            ("Maak het geluid wat zachter.", "kvolumedown/kvolumedown, volumedown/kvolumedown, volumedown, volumedown"),
            ("Ga terug naar de vorige pagina.", "kalt+left"),
            ("Open a new tab and write feet pics and press enter.", "kctrl+t|tfeet pics|kenter"),
            ("Skroll opp, skroll opp.", "s/s|s"),
            ("Ouvre un nouvel onglet et écris bonjour tout le monde.", "kctrl+t|tbonjour tout le monde"),
            ("Lösche den ganzen Text.", "kctrl+a, backspace/kctrl+a, delete/m|kbackspace"),
            ("Oh my God.", "0"),
            ("Ha ha ha!", "0"),
            ("Okay, this is a command.", "0"),
            ("What is it even doing right now?", "0/a"),
            ("Okay, as you can see, it doesn't really work that well, but I'm still working on it.", "0"),
            ("Dus hij doet alles letterlijk. Hij schrijft alles op. Are you seeing it?", "0"),
            ("Ja, ik heb mijn eigen programmaatje gemaakt om...", "0"),
            ("Met speech je computer te kunnen besturen. Maar het is...", "0"),
            ("En hij heeft een nieuw tab toegevoegd, dat ook. Dat was pretty cool.", "0"),
            ("Oh, wacht even, bij mij staat het verkeerde scherm.", "0"),
            ("Hallo? Heeft hij zijn bril in?", "0"),
            ("Yeah. Oh, let's go. That took me like five minutes to.", "0"),
            ("Oh shit, he did it.", "0"),
            ("Okay. I mean, this doesn't really seem to work.", "0"),
            ("Pig Pictures.", "0"),
            ("Your mouse is very close to it right now.", "0"),
        ];
        // Nieuwe zinnen, bedacht nadat de vraag aan de AI vaststond (SPRAAK_SET=new).
        // "~" ervoor: je was net "Hi Bob, thanks for the photos." aan het dicteren.
        let new_cases: &[(&str, &str)] = &[
            ("Sluit dit tabblad.", "kctrl+w/kctrl+f4"),
            ("Zoek op YouTube naar lofi muziek.", "a"),
            ("Volgende nummer.", "knext"),
            ("Pauzeer de muziek.", "kplaypause"),
            ("Kopieer dit.", "kctrl+c"),
            ("Plak het hier.", "kctrl+v"),
            ("Undo that.", "kctrl+z"),
            ("Maak alles leeg.", "kctrl+a, backspace/kctrl+a, delete/m|kbackspace"),
            ("Zoom een beetje in.", "kctrl+plus/kctrl+="),
            ("Can you make the sound louder?", "kvolumeup/kvolumeup, volumeup/kvolumeup, volumeup, volumeup"),
            ("Refresh the page.", "kf5/kctrl+r"),
            ("Verwijder het laatste woord.", "kctrl+backspace"),
            ("Verwijder het bestand rapport.docx.", "a"),
            ("Verstuur het maar.", "?Send/kenter"),
            ("Open the settings and turn on dark mode.", "a"),
            ("Ga naar nu.nl.", "a"),
            ("Klik op de rode knop en dan op opslaan.", "c|c/a"),
            ("Dubbelklik op de map Foto's.", "c"),
            ("Start een nieuwe regel en schrijf met vriendelijke groet.", "kshift+enter|tmet vriendelijke groet/kenter|tmet vriendelijke groet/m|tmet vriendelijke groet"),
            ("Selecteer de hele tekst en vervang het door, schrijf, ik ben er morgen niet.", "kctrl+a|tik ben er morgen niet/kctrl+a, backspace|tik ben er morgen niet/m|tik ben er morgen niet/m|kbackspace|tik ben er morgen niet"),
            ("Abre una pestaña nueva y escribe recetas de pasta.", "kctrl+t|trecetas de pasta"),
            ("Otwórz nową kartę i napisz pogoda jutro.", "kctrl+t|tpogoda jutro"),
            ("Press the send button.", "c/?Send"),
            ("Druk op annuleren.", "c/a"),
            ("Mam, ik kom zo naar beneden!", "0"),
            ("Haha, dat is echt grappig man.", "0"),
            ("Wat eten we vanavond?", "0"),
            ("I think that worked, nice.", "0"),
            ("Yesterday I wrote a long email to my boss.", "0"),
            ("Ik schrijf je morgen wel even.", "0"),
            ("He pressed the wrong button again.", "0"),
            ("Hmm, even denken hoor.", "0"),
            ("~They look really great on the wall.", "tthey look really great on the wall"),
            ("~See you next week!", "tsee you next week!"),
            ("~Open Discord.", "a"),
            ("~Remove the last word.", "kctrl+backspace"),
            ("~Oh my God, it works.", "0"),
            // Na de eerste ronde bijgemaakt
            ("~The kids want to come over on Saturday.", "tthe kids want to come over on saturday"),
            ("~Is it okay if we come a bit later?", "tis it okay if we come a bit later?"),
            ("~Ook de groeten van Lisa.", "took de groeten van lisa"),
            ("~and also for the nice evening.", "tand also for the nice evening"),
            ("~Maak dit dikgedrukt.", "kctrl+b/kctrl+a, ctrl+b/a"),
            ("~Ga terug naar Discord.", "a/kalt+tab"),
            ("~What the fuck.", "0"),
            ("~Nee, dat bedoel ik niet.", "0/tnee, dat bedoel ik niet/a"),
        ];
        let cases = if std::env::var("SPRAAK_SET").is_ok_and(|s| s == "new") { new_cases } else { log_cases };
        let show = |p: &[Piece]| -> String {
            let one = |x: &Piece| match x {
                Piece::Text(t) => format!("t{}", t.trim_end_matches('.').to_lowercase()),
                Piece::Keys(k) => format!("k{k}"),
                Piece::Scroll(_) => "s".into(),
                Piece::AiClick(..) => "c".into(),
                Piece::Agent(_) => "a".into(),
                Piece::Chat(_) => "q".into(),
                Piece::Command(i) if cfg.commands[*i].phrase == "backspace" => "kbackspace".into(),
                Piece::Command(_) => "m".into(),
                Piece::Ignored(_) => "0".into(),
                x => format!("?{x:?}"),
            };
            p.iter().map(one).collect::<Vec<_>>().join("|")
        };
        let run = |said: &str| {
            let start = std::time::Instant::now();
            let mut raw = String::new();
            let (said, writing) = match said.strip_prefix('~') {
                Some(s) => (s, Some("Hi Bob, thanks for the photos.")),
                None => (said, None),
            };
            let (p, _) = parse(said, &cfg, Carry::None, writing, &mut |q| {
                let a = crate::api::vision_with(&cfg, Some(&model), q, &[]);
                raw = format!("{a:?}");
                a.ok()
            });
            (p, raw, start.elapsed().as_secs_f32())
        };
        let next = std::sync::atomic::AtomicUsize::new(0);
        let results = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    while let Some((said, want)) = cases.get(next.fetch_add(1, std::sync::atomic::Ordering::SeqCst)) {
                        let (p, raw, secs) = run(said);
                        // Elke stap apart of samengevoegd ("ctrl+a|backspace" of "ctrl+a, backspace") is hetzelfde
                        let same = |a: &str| a.replace("|k", ", ").replace('k', "") == show(&p).replace("|k", ", ").replace('k', "");
                        let ok = want.split('/').any(same);
                        results.lock().unwrap().push((ok, secs, raw.is_empty()));
                        println!("{} {secs:.1}s {said:?}\n      -> {} {}", if ok { "ok " } else { "BAD" }, show(&p), if ok { "" } else { &raw });
                    }
                });
            }
        });
        let r = results.into_inner().unwrap();
        let mut times: Vec<f32> = r.iter().filter(|x| !x.2).map(|x| x.1).collect();
        times.sort_by(f32::total_cmp);
        println!(
            "== {model}: {}/{} right, {} without AI; AI time median {:.1}s, slowest {:.1}s",
            r.iter().filter(|x| x.0).count(),
            r.len(),
            r.iter().filter(|x| x.2).count(),
            times[times.len() / 2],
            times[times.len() - 1]
        );
    }
}
