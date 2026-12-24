//! Embeds `rust/assets/icon.ico` as the exe icon (Explorer, taskbar, tray
//! icon, NSIS shortcuts) and the version info from package.json. Windows-only;
//! other targets have nothing to embed.

fn main() {
    // package.json holds the version people see; Cargo's stays at 0.1.0.
    let package = format!(
        "{}/../../../package.json",
        std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR")
    );
    println!("cargo:rerun-if-changed={package}");
    let json = std::fs::read_to_string(&package).expect("read package.json");
    let version = json
        .split_once("\"version\"")
        .and_then(|(_, rest)| rest.split('"').nth(1))
        .expect("version in package.json");
    println!("cargo:rustc-env=OC_VERSION={version}");
    #[cfg(windows)]
    {
        let icon = format!(
            "{}/../../assets/icon.ico",
            std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR")
        );
        println!("cargo:rerun-if-changed={icon}");
        let mut res = winresource::WindowsResource::new();
        res.set_icon(&icon);
        // Properties > Details show these; the defaults would name the crate.
        res.set("ProductName", "OpenClaude")
            .set("FileDescription", "OpenClaude")
            .set("ProductVersion", version)
            .set("FileVersion", version);
        // Windows wants four numbers packed into 64 bits: major.minor.patch.0.
        let packed = version
            .split('.')
            .take(3)
            .enumerate()
            .fold(0_u64, |v, (i, n)| {
                v | (n.parse::<u64>().unwrap_or(0) << (48 - 16 * i))
            });
        res.set_version_info(winresource::VersionInfo::FILEVERSION, packed)
            .set_version_info(winresource::VersionInfo::PRODUCTVERSION, packed);
        res.compile().expect("embed exe icon and version info");
    }
}
