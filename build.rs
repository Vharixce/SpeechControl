//! Zet het icoon (assets/icon.ico) in het .exe-bestand, zodat Windows het overal toont.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon_with_id("assets/icon.ico", "1");
    res.set("ProductName", "SpeechControl");
    res.set("FileDescription", "SpeechControl");
    res.compile().expect("could not add the icon to the program");
}
