pub const DISPLAY_NAME: &str = "Voice Control";
/// Technical eframe storage id; changing this creates a different AppData directory.
pub const STORAGE_APP_ID: &str = "SpeechControl";
pub const DEFAULT_WAKE_PHRASE: &str = "start voice control";
/// Built-in extra wake variant next to the default phrase: "hey voice control".
pub const HEY_WAKE_PHRASE: &str = "hey voice control";
/// Standaard wake-zin van vóór de hernoeming naar Voice Control (config migreert hier vanaf weg).
pub const PREVIOUS_WAKE_PHRASE: &str = "start speech control";
/// Nog oudere standaard wake-zin (configversie 6 migreerde deze al).
pub const LEGACY_WAKE_PHRASE: &str = "start speechcontrol";
/// Standaard stopwoord bij de huidige productnaam.
pub const DEFAULT_STOP_WORD: &str = "stop voice control";
/// Standaard stopwoord van vóór de hernoeming (config migreert hier vanaf weg).
pub const PREVIOUS_STOP_WORD: &str = "stop speech control";

/// Is dit een ingebouwde standaard wake-zin (huidig of van vóór de hernoeming)? Alleen dan werkt
/// de extra variant "hey voice control" mee; een zelf ingestelde zin behoudt zijn exacte betekenis.
pub fn is_standard_wake_phrase(phrase: &str) -> bool {
    let p = phrase.trim();
    p.eq_ignore_ascii_case(DEFAULT_WAKE_PHRASE)
        || p.eq_ignore_ascii_case(PREVIOUS_WAKE_PHRASE)
        || p.eq_ignore_ascii_case(LEGACY_WAKE_PHRASE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branding_uses_the_spaced_product_and_wake_names() {
        assert_eq!(DISPLAY_NAME, "Voice Control");
        assert_eq!(STORAGE_APP_ID, "SpeechControl");
        assert_eq!(DEFAULT_WAKE_PHRASE, "start voice control");
        assert_eq!(HEY_WAKE_PHRASE, "hey voice control");
        assert_eq!(PREVIOUS_WAKE_PHRASE, "start speech control");
        assert_eq!(LEGACY_WAKE_PHRASE, "start speechcontrol");
        assert_eq!(DEFAULT_STOP_WORD, "stop voice control");
        assert_eq!(PREVIOUS_STOP_WORD, "stop speech control");
        assert!(is_standard_wake_phrase(DEFAULT_WAKE_PHRASE));
        assert!(is_standard_wake_phrase(PREVIOUS_WAKE_PHRASE));
        assert!(is_standard_wake_phrase(LEGACY_WAKE_PHRASE));
        assert!(is_standard_wake_phrase("  Start Voice Control "));
        assert!(!is_standard_wake_phrase("start listening"));
        assert!(!is_standard_wake_phrase("start voice control, start listening"));
    }
}
