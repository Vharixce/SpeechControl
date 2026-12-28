//! Kleine Windows-hulpfuncties: focus, muis, toetsstatus, geluid.

use crate::branding::DISPLAY_NAME;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::Media::Audio::{
    CALLBACK_NULL, HWAVEOUT, PlaySoundW, SND_MEMORY, SND_NODEFAULT, SND_SYNC, WAVEHDR, WAVEFORMATEX, WAVE_MAPPER, WHDR_DONE,
    waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader, waveOutWrite,
};
use windows_sys::Win32::Media::MMSYSERR_NOERROR;
use windows_sys::Win32::System::Diagnostics::Debug::Beep;
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId, IsWindow,
    SetCursorPos, SetForegroundWindow, WindowFromPoint,
};

/// Titel van het hoofdvenster.
pub const TITLE: &str = DISPLAY_NAME;

/// Geef het hoofdvenster het icoon uit het .exe-bestand (zie build.rs), in precies de maten die Windows vraagt.
pub fn set_window_icon() {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW, SM_CXICON, SM_CXSMICON, SendMessageW,
        WM_SETICON,
    };
    let title: Vec<u16> = TITLE.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        // Een map in de Verkenner kan net zo heten: alleen ons eigen venster telt
        let mut h: HWND = std::ptr::null_mut();
        loop {
            h = FindWindowExW(std::ptr::null_mut(), h, std::ptr::null(), title.as_ptr());
            if h.is_null() {
                return;
            }
            if window_pid(h) == std::process::id() {
                break;
            }
        }
        for (kind, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
            let size = GetSystemMetrics(metric);
            let icon = LoadImageW(GetModuleHandleW(std::ptr::null()), 1 as *const u16, IMAGE_ICON, size, size, LR_DEFAULTCOLOR);
            if !icon.is_null() {
                SendMessageW(h, WM_SETICON, kind as usize, icon as isize);
            }
        }
    }
}

pub fn set_dpi_aware() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Het laatste venster van een ándere app dat de focus had.
static LAST_EXTERNAL: AtomicIsize = AtomicIsize::new(0);

fn window_pid(h: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, &mut pid) };
    pid
}

/// Houdt in de achtergrond bij welk venster (buiten dit programma) als laatste actief was,
/// zodat getypte tekst daar terechtkomt, ook als je op de knop in Voice Control klikte.
pub fn start_focus_tracker() {
    let me = std::process::id();
    std::thread::spawn(move || {
        loop {
            let h = unsafe { GetForegroundWindow() };
            if !h.is_null() && window_pid(h) != me {
                LAST_EXTERNAL.store(h as isize, Ordering::Relaxed);
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    });
}

/// Zorgt dat het doelvenster de focus heeft (als Voice Control zelf nu voorop staat).
pub fn ensure_target_focus() {
    let me = std::process::id();
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_null() || window_pid(fg) == me {
        let t = LAST_EXTERNAL.load(Ordering::Relaxed) as HWND;
        if !t.is_null() && unsafe { IsWindow(t) } != 0 {
            unsafe { SetForegroundWindow(t) };
            std::thread::sleep(Duration::from_millis(150));
        }
    }
}

/// Het hoofdvenster onder de muis (als het niet van Voice Control zelf is): (x, y, venster).
pub fn window_under_cursor() -> Option<(i32, i32, isize)> {
    let (x, y) = cursor_pos();
    let h = unsafe { WindowFromPoint(POINT { x, y }) };
    if h.is_null() {
        return None;
    }
    let root = unsafe { GetAncestor(h, GA_ROOT) };
    let root = if root.is_null() { h } else { root };
    if window_pid(root) == std::process::id() {
        return None;
    }
    Some((x, y, root as isize))
}

/// Hoofdvenster op punt (x, y).
pub fn root_at(x: i32, y: i32) -> isize {
    let h = unsafe { WindowFromPoint(POINT { x, y }) };
    if h.is_null() {
        return 0;
    }
    let root = unsafe { GetAncestor(h, GA_ROOT) };
    (if root.is_null() { h } else { root }) as isize
}

pub fn root_under_cursor() -> isize {
    let (x, y) = cursor_pos();
    root_at(x, y)
}

pub fn last_external() -> isize {
    LAST_EXTERNAL.load(Ordering::Relaxed)
}

pub fn is_own_window(h: isize) -> bool {
    window_pid(h as HWND) == std::process::id()
}

/// De Windows-taakbalk.
pub fn taskbar() -> isize {
    let class: Vec<u16> = "Shell_TrayWnd\0".encode_utf16().collect();
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW(class.as_ptr(), std::ptr::null()) as isize }
}

/// Zichtbare, niet-geminimaliseerde hoofdvensters die (deels) op `screen` liggen, van voor naar achter.
pub fn visible_windows(screen: (i32, i32, i32, i32)) -> Vec<isize> {
    use windows_sys::Win32::Foundation::{LPARAM, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GWL_EXSTYLE, GetWindowLongW, GetWindowRect, IsIconic, IsWindowVisible, WS_EX_TOOLWINDOW,
        WS_EX_TRANSPARENT,
    };
    struct Ctx {
        screen: (i32, i32, i32, i32),
        out: Vec<isize>,
    }
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> i32 {
        unsafe {
            let ctx = &mut *(l as *mut Ctx);
            if IsWindowVisible(h) == 0 || IsIconic(h) != 0 {
                return 1;
            }
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            if ex & (WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT) != 0 {
                return 1;
            }
            let mut r: RECT = std::mem::zeroed();
            if GetWindowRect(h, &mut r) == 0 || r.right - r.left < 80 || r.bottom - r.top < 40 {
                return 1;
            }
            let (sx, sy, sw, sh) = ctx.screen;
            if r.right <= sx || r.bottom <= sy || r.left >= sx + sw || r.top >= sy + sh {
                return 1;
            }
            ctx.out.push(h as isize);
            1
        }
    }
    let mut ctx = Ctx { screen, out: Vec::new() };
    unsafe {
        EnumWindows(Some(cb), &mut ctx as *mut Ctx as LPARAM);
    }
    ctx.out
}

pub fn foreground_window() -> isize {
    unsafe { GetForegroundWindow() as isize }
}

/// Wacht tot Ctrl/Alt/Shift/Win losgelaten zijn (anders botst getypte tekst met de sneltoets).
pub fn wait_modifiers_released() {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        let down = [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN]
            .iter()
            .any(|vk| unsafe { GetAsyncKeyState(*vk as i32) } as u16 & 0x8000 != 0);
        if !down {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn cursor_pos() -> (i32, i32) {
    let mut p = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

pub fn set_cursor_pos(x: i32, y: i32) {
    unsafe { SetCursorPos(x, y) };
}

pub fn beep(freq: u32, ms: u32) {
    std::thread::spawn(move || unsafe {
        Beep(freq, ms);
    });
}

/// Oplopend tweetonig geluidje: klaar voor de volgende taak.
pub fn chime() {
    std::thread::spawn(|| unsafe {
        Beep(784, 90);
        Beep(1175, 140);
    });
}

/// Seriëliseert het afspelen: er klinkt altijd hooguit één stem tegelijk.
static PLAY_LOCK: Mutex<()> = Mutex::new(());
/// Gezet zodra `stop_sound` is aangeroepen; de speler pollt dit en reset dan zelf
/// zijn eigen waveOut-handle. De handle wordt bewust nóóit vanuit een andere thread
/// aangeraakt: tegelijk resetten en sluiten gaf een use-after-free in winmm.
static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Het fmt-chunk en de PCM-data uit een RIFF/WAVE-bestand.
struct WavData<'a> {
    format: WAVEFORMATEX,
    pcm: &'a [u8],
}

/// Lees het formaat en de audio-data uit een WAV-bestand. Een data-chunk met grootte 0 of
/// een grootte groter dan het bestand betekent "onbekend" en levert de rest van het bestand
/// op (de header van Mistral is niet altijd correct; `fix_wav_header` herstelt dat meestal al).
fn parse_wav(wav: &[u8]) -> Option<WavData<'_>> {
    if wav.len() < 12 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12;
    let mut format = None;
    let mut pcm = None;
    while pos + 8 <= wav.len() {
        let id = [wav[pos], wav[pos + 1], wav[pos + 2], wav[pos + 3]];
        let size = u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]]) as usize;
        let body = pos + 8;
        let available = wav.len() - body;
        if &id == b"fmt " && (16..=available).contains(&size) {
            let f = &wav[body..body + size];
            format = Some(WAVEFORMATEX {
                wFormatTag: u16::from_le_bytes([f[0], f[1]]),
                nChannels: u16::from_le_bytes([f[2], f[3]]),
                nSamplesPerSec: u32::from_le_bytes([f[4], f[5], f[6], f[7]]),
                nAvgBytesPerSec: u32::from_le_bytes([f[8], f[9], f[10], f[11]]),
                nBlockAlign: u16::from_le_bytes([f[12], f[13]]),
                wBitsPerSample: u16::from_le_bytes([f[14], f[15]]),
                cbSize: 0,
            });
        } else if &id == b"data" {
            // Grootte 0 of groter dan het bestand betekent "onbekend": neem de rest
            // (precies wat fix_wav_header in de header herstelt).
            let take = if size == 0 || size > available { available } else { size };
            pcm = Some(&wav[body..body + take]);
            break;
        }
        if size > available {
            break;
        }
        pos = body + size + (size & 1);
    }
    Some(WavData { format: format?, pcm: pcm? })
}

/// Lees de flags van een WAVEHDR die de driver ondertussen bijwerkt. WAVEHDR is
/// packed(1), dus een referentie naar het veld mag niet; lees de bytes afzonderlijk
/// (volatile) en zet ze weer tot een u32.
fn wave_hdr_flags(header: &WAVEHDR) -> u32 {
    unsafe {
        let p = std::ptr::addr_of!(header.dwFlags) as *const u8;
        u32::from_le_bytes([
            std::ptr::read_volatile(p),
            std::ptr::read_volatile(p.add(1)),
            std::ptr::read_volatile(p.add(2)),
            std::ptr::read_volatile(p.add(3)),
        ])
    }
}

/// Speel een WAV-bestand (in geheugen) af; blokkeert tot het klaar is of door
/// `stop_sound()` is afgebroken.
///
/// Dit gebruikt de waveOut-API in plaats van PlaySoundW met SND_SYNC. Een synchrone
/// PlaySoundW draait op de aanroepende thread en Windows laat een PlaySoundW(null) vanuit
/// een ándere thread die niet onderbreken — daardoor deed de Stop-knop niets tijdens het
/// voorlezen van Mistral-audio. Hier pollt de speler een stopvlag en reset hij zijn eigen
/// waveOut-handle, zodat `stop_sound()` vanuit elke thread werkt.
pub fn play_wav_sync(wav: &[u8]) {
    let Some(parsed) = parse_wav(wav) else {
        // Onherkenbaar formaat: val terug op de oude manier (dan is stoppen niet mogelijk).
        unsafe {
            PlaySoundW(wav.as_ptr() as *const u16, std::ptr::null_mut(), SND_MEMORY | SND_SYNC | SND_NODEFAULT);
        }
        return;
    };
    if parsed.pcm.is_empty() {
        return;
    }
    // Eén stem tegelijk; een tweede speler wacht tot de eerste klaar is.
    let _guard = PLAY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    STOP_REQUESTED.store(false, Ordering::SeqCst);
    unsafe {
        let mut hwo: HWAVEOUT = std::ptr::null_mut();
        if waveOutOpen(&mut hwo, WAVE_MAPPER, &parsed.format, 0, 0, CALLBACK_NULL) != MMSYSERR_NOERROR {
            // Geen waveOut beschikbaar: val terug op de oude manier (niet onderbreekbaar).
            PlaySoundW(wav.as_ptr() as *const u16, std::ptr::null_mut(), SND_MEMORY | SND_SYNC | SND_NODEFAULT);
            return;
        }
        let mut header = WAVEHDR {
            lpData: parsed.pcm.as_ptr() as *mut u8,
            dwBufferLength: parsed.pcm.len() as u32,
            ..Default::default()
        };
        let cb = std::mem::size_of::<WAVEHDR>() as u32;
        if waveOutPrepareHeader(hwo, &mut header, cb) == MMSYSERR_NOERROR {
            if waveOutWrite(hwo, &mut header, cb) == MMSYSERR_NOERROR {
                // Wacht tot de driver het stuk heeft afgerond (WHDR_DONE) of reset.
                // Een CALLBACK_EVENT is hier onbruikbaar: winmm signaleert dat event ook bij
                // WOM_OPEN en WOM_CLOSE, niet alleen als een buffer klaar is.
                loop {
                    if wave_hdr_flags(&header) & WHDR_DONE != 0 {
                        break;
                    }
                    if STOP_REQUESTED.load(Ordering::SeqCst) {
                        waveOutReset(hwo);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            waveOutUnprepareHeader(hwo, &mut header, cb);
        }
        waveOutClose(hwo);
    }
}

/// Stop de lopende playback, vanuit elke thread. De speler merkt de vlag binnen
/// 15 ms op en breekt dan zelf af; de waveOut-handle blijft daardoor altijd in
/// handen van de thread die hem heeft geopend.
pub fn stop_sound() {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
    // Ook een eventuele playback via het PlaySoundW-fallbackpad stoppen.
    unsafe {
        PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0);
    }
}

/// Zet "Start met Windows" aan of uit: schrijft (of verwijdert) de Run-sleutel in de registry,
/// zodat Voice Control mee start en de wake-zin ("start speech control") altijd werkt.
pub fn set_autostart(on: bool) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
    };
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Run\0".encode_utf16().collect();
    let name: Vec<u16> = "SpeechControl\0".encode_utf16().collect();
    unsafe {
        let mut key: HKEY = std::ptr::null_mut();
        let r = RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_SET_VALUE, &mut key);
        if r != ERROR_SUCCESS {
            return Err(format!("Cannot open the Run key in the registry (error {r})"));
        }
        let r = if on {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let mut path: Vec<u16> = exe.to_string_lossy().encode_utf16().collect();
            path.push(0);
            RegSetValueExW(key, name.as_ptr(), 0, REG_SZ, path.as_ptr() as *const u8, (path.len() * 2) as u32)
        } else {
            RegDeleteValueW(key, name.as_ptr())
        };
        RegCloseKey(key);
        // Bij uitzetten is "bestond niet" geen fout
        if r != ERROR_SUCCESS && !(r == ERROR_FILE_NOT_FOUND && !on) {
            return Err(format!("Cannot change the Run key in the registry (error {r})"));
        }
    }
    Ok(())
}

/// Lokale datum+tijd: ("2026-12-24 20:50:01", "2026-12-24_20-50-01").
pub fn local_stamp() -> (String, String) {
    let mut st: windows_sys::Win32::Foundation::SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut st) };
    let d = format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay);
    (
        format!("{d} {:02}:{:02}:{:02}", st.wHour, st.wMinute, st.wSecond),
        format!("{d}_{:02}-{:02}-{:02}", st.wHour, st.wMinute, st.wSecond),
    )
}

/// Lokale tijd als "uu:mm:ss".
pub fn local_time() -> String {
    let mut st: windows_sys::Win32::Foundation::SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut st) };
    format!("{:02}:{:02}:{:02}", st.wHour, st.wMinute, st.wSecond)
}

/// Maakt de groottes in een WAV-header kloppend (sommige API's sturen "onbekend").
pub fn fix_wav_header(mut wav: Vec<u8>) -> Vec<u8> {
    if wav.len() < 12 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return wav;
    }
    let len = wav.len();
    let riff = (len - 8) as u32;
    wav[4..8].copy_from_slice(&riff.to_le_bytes());
    let mut pos = 12;
    while pos + 8 <= len {
        let id = [wav[pos], wav[pos + 1], wav[pos + 2], wav[pos + 3]];
        let size = u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]]) as usize;
        if &id == b"data" {
            let real = len - (pos + 8);
            if size == 0 || size > real {
                wav[pos + 4..pos + 8].copy_from_slice(&(real as u32).to_le_bytes());
            }
            break;
        }
        pos += 8 + size + (size & 1);
    }
    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bouw een minimale RIFF/WAVE met een fmt-chunk (PCM, mono, 16 kHz, 16 bit) en een
    /// data-chunk waarvan de opgegeven grootte `declared` is (mag liegen).
    fn riff_with_data_size(declared: u32, pcm: &[u8]) -> Vec<u8> {
        let mut w = Vec::new();
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&0u32.to_le_bytes());
        w.extend_from_slice(b"WAVE");
        w.extend_from_slice(b"fmt ");
        w.extend_from_slice(&16u32.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes());
        w.extend_from_slice(&16000u32.to_le_bytes());
        w.extend_from_slice(&32000u32.to_le_bytes());
        w.extend_from_slice(&2u16.to_le_bytes());
        w.extend_from_slice(&16u16.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&declared.to_le_bytes());
        w.extend_from_slice(pcm);
        w
    }

    #[test]
    fn parse_wav_reads_format_and_data() {
        let pcm = vec![0u8; 3200];
        let wav = riff_with_data_size(pcm.len() as u32, &pcm);
        let parsed = parse_wav(&wav).expect("geldige WAV moet parsen");
        // WAVEFORMATEX is packed(1): velden eerst waardekopiëren, want assert_eq
        // neemt referenties en die mogen niet naar packed velden wijzen.
        let (tag, channels, rate, bits) = (
            parsed.format.wFormatTag,
            parsed.format.nChannels,
            parsed.format.nSamplesPerSec,
            parsed.format.wBitsPerSample,
        );
        assert_eq!(tag, 1);
        assert_eq!(channels, 1);
        assert_eq!(rate, 16000);
        assert_eq!(bits, 16);
        assert_eq!(parsed.pcm.len(), 3200);
    }

    #[test]
    fn parse_wav_takes_rest_when_data_size_lies() {
        let pcm = vec![1u8; 100];
        // Mistral stuurt soms "onbekend" (0) of een te grote grootte in de header.
        for declared in [0, u32::MAX] {
            let wav = riff_with_data_size(declared, &pcm);
            let parsed = parse_wav(&wav).expect("WAV met liegende data-grootte moet parsen");
            assert_eq!(parsed.pcm.len(), 100, "declared={declared} moet de rest van het bestand opleveren");
        }
    }

    #[test]
    fn parse_wav_rejects_non_riff() {
        assert!(parse_wav(b"geen wav").is_none());
        assert!(parse_wav(&[]).is_none());
    }

    #[test]
    fn parse_wav_reads_own_to_wav_output() {
        let wav = crate::audio::to_wav(&vec![0.0f32; 1600]);
        let parsed = parse_wav(&wav).expect("eigen to_wav-output moet parsen");
        let (channels, rate, bits) = (
            parsed.format.nChannels,
            parsed.format.nSamplesPerSec,
            parsed.format.wBitsPerSample,
        );
        assert_eq!(channels, 1);
        assert_eq!(rate, crate::audio::SAMPLE_RATE);
        assert_eq!(bits, 16);
        assert_eq!(parsed.pcm.len(), 1600 * 2);
    }

    /// Handmatige test op een echte pc, draai met:
    /// cargo test playback_stop_and_completion -- --ignored --nocapture
    /// Deel 1: een stuk van 1 seconde moet ook echt ongeveer 1 seconde duren.
    /// Deel 2: een stuk van 5 seconden moet na 0,4 s door stop_sound() afgebroken worden.
    /// Bewust één test: de gedeelde stopvlag en PLAY_LOCK maken parallelle tests onbetrouwbaar.
    #[test]
    #[ignore = "speelt echte audio af via de standaardapparaten"]
    fn playback_stop_and_completion() {
        // Deel 1: natuurlijke afsluiting.
        let wav = crate::audio::to_wav(&vec![0.0f32; crate::audio::SAMPLE_RATE as usize]);
        let start = Instant::now();
        play_wav_sync(&wav);
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(900), "te vroeg klaar: {elapsed:?}");
        assert!(elapsed < Duration::from_secs(4), "te laat klaar: {elapsed:?}");

        // Deel 2: onderbreken via stop_sound().
        let wav = crate::audio::to_wav(&vec![0.0f32; (crate::audio::SAMPLE_RATE * 5) as usize]);
        let start = Instant::now();
        let player = std::thread::spawn(move || play_wav_sync(&wav));
        std::thread::sleep(Duration::from_millis(400));
        stop_sound();
        player.join().unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "stop_sound moet de playback direct afbreken, duurde {:?}",
            start.elapsed()
        );
    }
}
