//! Herkent simpele opdrachten zonder AI (dus meteen, en altijd als commando):
//! toetsen ("press enter", "druk op control c", "backspace drie keer"), scrollen en klikken.
//! Alle functies krijgen genormaliseerde woorden (kleine letters, zonder accenten) van één zinsdeel.

use crate::config::MouseButton;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum How {
    #[default]
    Left,
    Right,
    Double,
}

impl How {
    /// (knop, dubbelklik)
    pub fn button(self) -> (MouseButton, bool) {
        match self {
            How::Left => (MouseButton::Left, false),
            How::Right => (MouseButton::Right, false),
            How::Double => (MouseButton::Left, true),
        }
    }
}

const PRESS: &[&str] = &[
    "press", "pressing", "hit", "push", "tap", "druk", "drukken", "indrukken", "drucke", "druck", "appuie", "appuyez", "pulsa", "presiona",
    "premi", "aperte",
];
/// "... key": het gaat zeker om een toets.
const KEY_WORD: &[&str] = &[
    "key", "keys", "toets", "toetsen", "taste", "touche", "tecla", "function", "functie", "functietoets", "functionkey",
];
/// Woorden die in "druk nu maar even op de enter-knop" niets toevoegen.
const NOISE: &[&str] = &[
    "the", "de", "het", "op", "on", "button", "knop", "even", "maar", "nu", "now", "please", "alsjeblieft", "just", "gewoon", "eens", "again",
    "nog", "plus", "in", "auf", "die", "sur", "la", "el", "dan", "daarna", "vervolgens", "dann",
];

#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Needs {
    /// "Enter." alleen is al duidelijk.
    Nothing,
    /// "space": alleen met "press" of "key" erbij.
    Verb,
    /// "home", "left": alleen met "key" of samen met ctrl/shift/alt ("press home" kan een knop op het scherm zijn).
    KeyWord,
}

fn number(w: &str) -> Option<usize> {
    const WORDS: &[(&str, usize)] = &[
        ("one", 1), ("een", 1), ("two", 2), ("twee", 2), ("three", 3), ("drie", 3), ("four", 4), ("vier", 4), ("five", 5), ("vijf", 5),
        ("six", 6), ("zes", 6), ("seven", 7), ("zeven", 7), ("eight", 8), ("acht", 8), ("nine", 9), ("negen", 9), ("ten", 10), ("tien", 10),
        ("eleven", 11), ("elf", 11), ("twelve", 12), ("twaalf", 12), ("thirteen", 13), ("dertien", 13),
        ("fourteen", 14), ("veertien", 14), ("fifteen", 15), ("vijftien", 15), ("sixteen", 16), ("zestien", 16),
        ("seventeen", 17), ("zeventien", 17), ("eighteen", 18), ("achttien", 18), ("nineteen", 19), ("negentien", 19),
        ("twenty", 20), ("twintig", 20), ("twentyone", 21), ("eenentwintig", 21), ("twentytwo", 22), ("tweeentwintig", 22),
        ("twentythree", 23), ("drieentwintig", 23), ("twentyfour", 24), ("vierentwintig", 24),
    ];
    let normalized = w.replace('-', "");
    normalized.parse().ok().or_else(|| WORDS.iter().find(|(n, _)| *n == normalized.as_str()).map(|x| x.1))
}

/// Haalt "three times" / "drie keer" / "twice" uit de woorden en geeft het aantal terug.
fn take_repeat(words: &mut Vec<&str>) -> usize {
    if let Some(i) = words.iter().position(|w| ["twice", "tweemaal"].contains(w)) {
        words.remove(i);
        return 2;
    }
    if let Some(i) = words.iter().position(|w| ["times", "time", "keer", "maal"].contains(w)) {
        if let Some(n) = i.checked_sub(1).and_then(|k| number(words[k])) {
            words.drain(i - 1..=i);
            return n;
        }
    }
    1
}

fn modifier(w: &str) -> Option<&'static str> {
    Some(match w {
        "ctrl" | "control" | "kontrol" | "controle" => "ctrl",
        "shift" => "shift",
        "alt" => "alt",
        "win" | "windows" => "win",
        _ => return None,
    })
}

/// Een toets aan het begin van `w`: (naam, aantal woorden, wat er nodig is om zeker te zijn).
fn key_name(w: &[&str]) -> Option<(String, usize, Needs)> {
    let dir = |d: &str| {
        Some(match d {
            "up" | "omhoog" => "up",
            "down" | "omlaag" => "down",
            "left" | "links" => "left",
            "right" | "rechts" => "right",
            _ => return None,
        })
    };
    let arrow = |a: &str| ["arrow", "pijl", "pijltje", "pijltoets"].contains(&a);
    if let [a, b, c, ..] = w {
        if *a == "f" && (*b == "twenty" || *b == "twintig") {
            if let Some(n) = number(c).filter(|n| (1..=4).contains(n)) {
                return Some((format!("f{}", 20 + n), 3, Needs::Nothing));
            }
        }
    }
    if let [a, b, ..] = w {
        let two = match (*a, *b) {
            ("back", "space") => Some("backspace"),
            ("page", "up") => Some("pageup"),
            ("page", "down") => Some("pagedown"),
            ("print", "screen") => Some("printscreen"),
            ("space", "bar") => Some("space"),
            ("caps", "lock") => Some("capslock"),
            (a, b) if arrow(a) => dir(b),
            (a, b) if arrow(b) => dir(a),
            _ => None,
        };
        if let Some(k) = two {
            return Some((k.into(), 2, Needs::Nothing));
        }
        if *a == "f" {
            if let Some(n) = number(b).filter(|n| (1..=24).contains(n)) {
                return Some((format!("f{n}"), 2, Needs::Nothing));
            }
        }
    }
    let a = *w.first()?;
    let (k, needs) = match a {
        "enter" | "entertoets" | "entertaste" | "eingabetaste" => ("enter", Needs::Nothing),
        "return" | "entree" | "intro" => ("enter", Needs::Verb),
        "backspace" | "backspacetoets" => ("backspace", Needs::Nothing),
        "tab" | "tabtoets" => ("tab", Needs::Nothing),
        "escape" | "esc" => ("escape", Needs::Nothing),
        "delete" | "del" => ("delete", Needs::Nothing),
        "pageup" => ("pageup", Needs::Nothing),
        "pagedown" => ("pagedown", Needs::Nothing),
        "printscreen" => ("printscreen", Needs::Nothing),
        "spatiebalk" | "spacebar" => ("space", Needs::Nothing),
        "space" | "spatie" => ("space", Needs::Verb),
        "win" | "windows" | "windowstoets" => ("win", Needs::Verb),
        "home" | "end" | "insert" => (a, Needs::KeyWord),
        _ => match dir(a) {
            Some(d) => (d, if d == "up" || d == "down" { Needs::Verb } else { Needs::KeyWord }),
            None => {
                let f = a.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()).is_some_and(|n| (1..=24).contains(&n));
                return f.then(|| (a.to_string(), 1, Needs::Nothing));
            }
        },
    };
    Some((k.into(), 1, needs))
}

/// Toetsen in een zinsdeel: (combinaties zoals `ctrl+a, backspace`, of er een werkwoord als "press" bij stond).
/// `None` als er ook maar één woord in staat dat niet bij een toets hoort.
pub fn keys(words: &[&str]) -> Option<(String, bool)> {
    let verb = words.iter().any(|w| PRESS.contains(w));
    let key_word = words.iter().any(|w| KEY_WORD.contains(w));
    let known = |w: &&str| !PRESS.contains(w) && !KEY_WORD.contains(w) && !NOISE.contains(w);
    let mut rest: Vec<&str> = words.iter().copied().filter(known).collect();
    let times = take_repeat(&mut rest);
    if rest.is_empty() || !(1..=50).contains(&times) {
        return None;
    }
    let mut combos: Vec<String> = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let mut combo: Vec<String> = Vec::new();
        while i + 1 < rest.len() {
            let Some(m) = modifier(rest[i]) else { break };
            combo.push(m.into());
            i += 1;
        }
        let single = rest[i].len() == 1 && rest[i].chars().all(|c| c.is_ascii_alphanumeric());
        // "f 5" is een functietoets, "control f" niet
        if single && !combo.is_empty() && !(rest[i] == "f" && key_name(&rest[i..]).is_some()) {
            combo.push(rest[i].into());
            i += 1;
        } else {
            let (k, n, needs) = key_name(&rest[i..])?;
            let ok = match needs {
                Needs::Nothing => true,
                Needs::Verb => verb || key_word || !combo.is_empty(),
                Needs::KeyWord => key_word || !combo.is_empty(),
            };
            if !ok {
                return None;
            }
            combo.push(k);
            i += n;
        }
        combos.push(combo.join("+"));
    }
    let once = combos.join(", ");
    Some((vec![once; times].join(", "), verb))
}

/// "scroll up", "scroll een stukje naar beneden": aantal stappen van het muiswiel, positief = omlaag.
pub fn scroll(words: &[&str]) -> Option<i32> {
    const VERB: &[&str] = &["scroll", "scrol", "skroll", "scrollen", "scrolling"];
    const NOISE: &[&str] = &[
        "the", "de", "het", "to", "all", "a", "een", "naar", "please", "alsjeblieft", "page", "pagina", "again", "nog", "now", "nu", "even",
        "maar", "of", "van", "more", "meer", "further", "verder", "just", "dan", "daarna", "vervolgens", "weer",
    ];
    if !words.iter().any(|w| VERB.contains(w)) {
        return None;
    }
    let mut words: Vec<&str> = words.to_vec();
    let times = take_repeat(&mut words).clamp(1, 20) as i32;
    let (mut dir, mut amount) = (0, 5);
    for w in words {
        match w {
            "up" | "omhoog" | "boven" | "upwards" | "upward" => dir = -1,
            "down" | "omlaag" | "beneden" | "onder" | "onderen" | "downwards" | "downward" => dir = 1,
            "top" | "bovenaan" => (dir, amount) = (-1, 100),
            "bottom" | "onderaan" => (dir, amount) = (1, 100),
            "way" | "helemaal" => amount = 100,
            "little" | "bit" | "beetje" | "stukje" | "slightly" => amount = 2,
            "lot" | "veel" | "far" | "ver" => amount = 15,
            w if VERB.contains(&w) || NOISE.contains(&w) => {}
            _ => return None,
        }
    }
    (dir != 0).then_some((dir * amount * times).clamp(-100, 100))
}

/// "click on", "right click", "klik met de rechtermuisknop op": (soort klik, aantal woorden).
/// Zijn dat alle woorden, dan is het een klik op de plek waar de muis nu staat.
pub fn click(words: &[&str]) -> Option<(How, usize)> {
    let at = |i: usize| words.get(i).copied().unwrap_or("");
    let mut i = 0;
    let mut how = How::Left;
    match at(0) {
        "double" | "dubbel" => (how, i) = (How::Double, 1),
        "right" | "rechts" => (how, i) = (How::Right, 1),
        "left" | "links" => i = 1,
        _ => {}
    }
    match at(i) {
        "click" | "klik" | "klick" | "clic" | "clicking" => {}
        "dubbelklik" | "doubleclick" => how = How::Double,
        "rechtermuisklik" | "rechtsklik" | "rechterklik" | "rightclick" => how = How::Right,
        _ => return None,
    }
    i += 1;
    // "klik dan even op ..."
    while ["dan", "daarna", "vervolgens", "nu", "even", "maar", "eens"].contains(&at(i)) {
        i += 1;
    }
    if ["met", "with"].contains(&at(i)) {
        let mut j = i + 1;
        let mut button = None;
        loop {
            match at(j) {
                "the" | "de" | "je" | "your" | "mouse" | "muis" | "muisknop" | "button" | "knop" => {}
                "right" | "rechter" | "rechts" | "rechtermuis" | "rechtermuisknop" => button = Some(How::Right),
                "left" | "linker" | "links" | "linkermuis" | "linkermuisknop" => button = Some(How::Left),
                _ => break,
            }
            j += 1;
        }
        if let Some(b) = button {
            (how, i) = (b, j);
        }
    }
    if ["on", "op"].contains(&at(i)) {
        i += 1;
    }
    Some((how, i))
}

/// "just the two words feet pictures" -> "feet pictures", maar alleen als het aantal precies klopt.
/// Geeft het aantal woorden aan het begin terug dat bij de aankondiging hoort.
pub fn counted_words(words: &[&str]) -> usize {
    let at = |i: usize| words.get(i).copied().unwrap_or("");
    let mut i = 0;
    while ["just", "only", "alleen", "gewoon", "maar"].contains(&at(i)) {
        i += 1;
    }
    if !["the", "de", "het", "these", "deze"].contains(&at(i)) {
        return 0;
    }
    i += 1;
    let n = number(at(i));
    if n.is_some() {
        i += 1;
    }
    match at(i) {
        "word" | "woord" => {}
        "words" | "woorden" if n.is_some() => {}
        _ => return 0,
    }
    i += 1;
    let n = n.unwrap_or(1);
    // "the 0 words": nul woorden aankondigen is onzin. Anders wordt de hele zin als aankondiging
    // gezien, blijft er niets over om te typen en loopt de aanroeper uit de tokens (paniek).
    if n == 0 {
        return 0;
    }
    if ["of", "van"].contains(&at(i)) && words.len() - i == n + 1 {
        i += 1;
    }
    if words.len() - i == n { i } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<&str> {
        s.split(' ').collect()
    }

    #[test]
    fn key_phrases() {
        for (said, want) in [
            ("press enter", "enter"),
            ("press the enter key", "enter"),
            ("druk op enter", "enter"),
            ("druk nu maar even op de enter toets", "enter"),
            ("enter indrukken", "enter"),
            ("druk dan op enter", "enter"),
            ("drucke enter", "enter"),
            ("enter", "enter"),
            ("hit return", "enter"),
            ("backspace", "backspace"),
            ("press back space three times", "backspace, backspace, backspace"),
            ("backspace twee keer", "backspace, backspace"),
            ("press control a", "ctrl+a"),
            ("ctrl shift t", "ctrl+shift+t"),
            ("press control f", "ctrl+f"),
            ("press f5", "f5"),
            ("press f 5", "f5"),
            ("press f1", "f1"),
            ("press f12", "f12"),
            ("press f13", "f13"),
            ("press f 24", "f24"),
            ("press f five", "f5"),
            ("press f thirteen", "f13"),
            ("druk op f twaalf", "f12"),
            ("press f twenty", "f20"),
            ("press f twenty one", "f21"),
            ("press f twenty-four", "f24"),
            ("press ctrl f13", "ctrl+f13"),
            ("press alt f 5", "alt+f5"),
            ("press function key f5", "f5"),
            ("druk op functietoets f13", "f13"),
            ("alt tab", "alt+tab"),
            ("pijltje omlaag", "down"),
            ("press the down arrow twice", "down, down"),
            ("press the windows key", "win"),
            ("windows d", "win+d"),
            ("press the home key", "home"),
            ("press tab tab enter", "tab, tab, enter"),
        ] {
            assert_eq!(keys(&w(said)).map(|k| k.0).as_deref(), Some(want), "{said}");
            for combo in want.split(", ") {
                crate::input::validate_combo(combo).unwrap();
            }
        }
        for said in [
            "press the send button", "press enter to continue", "press home", "press left", "windows", "space", "press a", "druk op cancel",
            "press", "the key", "return", "enter the room", "press play", "press backspace 900 times",
            "press f0", "press f25", "press f hundred", "press f twenty five",
        ] {
            assert_eq!(keys(&w(said)), None, "{said}");
        }
    }

    #[test]
    fn function_key_phrases_use_production_tokenizer() {
        for (said, want) in [
            ("press f twenty-four", "f24"),
            ("press f twenty one", "f21"),
            ("druk op f twintig vier", "f24"),
            ("druk op f twintig een", "f21"),
        ] {
            let words: Vec<String> = crate::commands::tokenize(said).into_iter().map(|token| token.2).collect();
            let refs: Vec<&str> = words.iter().map(String::as_str).collect();
            assert_eq!(keys(&refs).map(|key| key.0).as_deref(), Some(want), "{said}");
        }
    }

    #[test]
    fn scrolling() {
        for (said, want) in [
            ("scroll up", -5),
            ("scroll omhoog", -5),
            ("scroll naar beneden", 5),
            ("scroll up all the way", -100),
            ("scroll helemaal naar onderen", 100),
            ("scroll to the top", -100),
            ("scroll a little bit down", 2),
            ("scroll down two times", 10),
        ] {
            assert_eq!(scroll(&w(said)), Some(want), "{said}");
        }
        for said in ["scroll", "stop scrolling", "scroll down to the comments", "look up"] {
            assert_eq!(scroll(&w(said)), None, "{said}");
        }
    }

    #[test]
    fn click_words() {
        for (said, how, n) in [
            ("click on firefox", How::Left, 2),
            ("click cancel", How::Left, 1),
            ("klik op start", How::Left, 2),
            ("right click sexydavey", How::Right, 2),
            ("klik met rechter muisknop op ted", How::Right, 5),
            ("klik met rechtermuis op vakje 80", How::Right, 4),
            ("click with the right mouse button on the icon", How::Right, 7),
            ("dubbelklik op de chat", How::Double, 2),
            ("dubbelklik", How::Double, 1),
            ("klik dan even op opslaan", How::Left, 4),
            ("rechtermuisklik op vakje 80", How::Right, 2),
        ] {
            assert_eq!(click(&w(said)), Some((how, n)), "{said}");
        }
        assert_eq!(click(&w("the click")), None);
        assert_eq!(click(&w("right now")), None);
    }

    #[test]
    fn announced_words() {
        assert_eq!(counted_words(&w("just the two words feet pictures")), 4);
        assert_eq!(counted_words(&w("just the two words of feed pics")), 5);
        assert_eq!(counted_words(&w("het woord hallo")), 2);
        // Klopt het aantal niet, dan is het gewoon tekst
        assert_eq!(counted_words(&w("the word is out")), 0);
        assert_eq!(counted_words(&w("the two words he said were nice")), 0);
        assert_eq!(counted_words(&w("the words feet pictures")), 0);
        // "0" is geen geldig aantal: anders blijft er niets over om te typen (paniek in plan.rs)
        assert_eq!(counted_words(&w("the 0 words")), 0);
        assert_eq!(counted_words(&w("the 0 word")), 0);
    }
}
