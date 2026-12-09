//! Embeds `rust/assets/icon.ico` as the exe icon (Explorer, taskbar, tray
//! icon, NSIS shortcuts). Windows-only; other targets have nothing to embed.

fn main() {
    #[cfg(windows)]
    {
        let icon = format!(
            "{}/../../assets/icon.ico",
            std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR")
        );
        println!("cargo:rerun-if-changed={icon}");
        let mut res = winresource::WindowsResource::new();
        res.set_icon(&icon);
        res.compile().expect("embed exe icon");
    }
}
