//! Minimal headless harness for the engine core. P1 grows `oc chat` / `oc serve`.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version") | Some("-V") => println!("oc-cli {}", env!("CARGO_PKG_VERSION")),
        Some("config-show") => match oc_core::config::load() {
            Ok(c) => {
                // Never prints key material — only which providers have keys.
                println!("model: {}", c.model);
                println!("workspace: {}", c.workspace);
                let providers: Vec<&str> = c.keys.keys().map(String::as_str).collect();
                if providers.is_empty() {
                    println!("keys: none");
                } else {
                    println!("keys: {}", providers.join(", "));
                }
            }
            Err(e) => {
                eprintln!("config: {e}");
                std::process::exit(1);
            }
        },
        _ => {
            eprintln!("usage: oc-cli --version | oc-cli config-show");
            std::process::exit(2);
        }
    }
}
