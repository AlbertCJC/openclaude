// GNU-target Tauri builds link WebView2Loader.dll dynamically; webview2-com-sys ships it, so copy it beside the exe for bundling.
import fs from 'fs';
import path from 'path';
const roots = ['src-tauri/target/release/build', 'src-tauri/target/debug/build'].filter(fs.existsSync);
const hit = roots.flatMap(r => fs.readdirSync(r).filter(d => d.startsWith('webview2-com-sys-')).map(d => path.join(r, d, 'out/x64/WebView2Loader.dll'))).find(fs.existsSync);
if (!hit) throw new Error('WebView2Loader.dll not found; run `cargo build` in src-tauri once first');
fs.copyFileSync(hit, 'src-tauri/WebView2Loader.dll');
