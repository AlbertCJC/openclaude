# Third-party notices

OpenClaude is MIT licensed (see [LICENSE](LICENSE)). It depends on the open-source packages below, each under its own license. Full license texts ship inside each package in `node_modules/<package>/LICENSE`. The Windows desktop app is written in Rust (egui); it bundles no Electron, Chromium or WebView2.

## Runtime dependencies
| Package | License |
|---|---|
| ai, @ai-sdk/openai-compatible, @ai-sdk/react (Vercel AI SDK) | Apache-2.0 |
| next | MIT |
| react, react-dom | MIT |
| react-markdown, remark-gfm | MIT |
| lucide-react | ISC |
| zod | MIT |

## Build and desktop tooling
| Package | License |
|---|---|
| typescript | Apache-2.0 |
| eslint, eslint-config-next, @eslint/eslintrc | MIT |
| @types/node, @types/react, @types/react-dom | MIT |

## Rust dependencies

The native Windows desktop (`rust/` workspace: `oc-core`, `oc-cli`, `oc-gui`) is built from crates
on [crates.io](https://crates.io); each crate page links its upstream repository. No vendored crate
license text ships in this repo. Direct dependencies:

| Crate (upstream) | Used for | License |
|---|---|---|
| [serde](https://github.com/serde-rs/serde), [serde_json](https://github.com/serde-rs/json), [indexmap](https://github.com/indexmap-rs/indexmap) | config/chat serialization | MIT OR Apache-2.0 |
| [thiserror](https://github.com/dtolnay/thiserror) | error types | MIT OR Apache-2.0 |
| [aes-gcm](https://github.com/RustCrypto/AEADs), [scrypt](https://github.com/RustCrypto/password-hashes) | `enc2:` key encryption at rest | Apache-2.0 OR MIT / MIT OR Apache-2.0 |
| [rand](https://github.com/rust-random/rand) | salts, IVs | MIT OR Apache-2.0 |
| [url](https://github.com/servo/rust-url), [regex](https://github.com/rust-lang/regex), [base64](https://github.com/marshallpierce/rust-base64), [http](https://github.com/hyperium/http), [futures-util](https://github.com/rust-lang/futures-rs) | parsing, tool globs, async streams | MIT OR Apache-2.0 |
| [hostname](https://github.com/djc/hostname) | machine-bound key derivation input | MIT |
| [tokio](https://github.com/tokio-rs/tokio) | async runtime | MIT |
| [reqwest](https://github.com/seanmonstar/reqwest) (rustls) | provider HTTP/SSE | MIT OR Apache-2.0 |
| [rmcp](https://github.com/modelcontextprotocol/rust-sdk) (pinned `=3.12.1`) | MCP client | Apache-2.0 |
| [rusqlite](https://github.com/rusqlite/rusqlite) (bundled SQLite) | long-term memory store | MIT |
| [eframe](https://github.com/emilk/egui/tree/main/crates/eframe) / egui, [egui_commonmark](https://github.com/lampsitter/egui_commonmark) | GUI + markdown | MIT OR Apache-2.0 |
| [rfd](https://github.com/PolyMeilex/rfd) | native file/folder/confirm dialogs | MIT |
| [single-instance](https://github.com/WLBF/single-instance) | second launch focuses the window | MIT |
| [tray-icon](https://github.com/tauri-apps/tray-icon), [windows-sys](https://github.com/microsoft/windows-rs), [winreg](https://github.com/gentoo90/winreg-rs), [winresource](https://github.com/BenjaminRi/winresource) | tray, autostart, exe metadata (Windows) | MIT OR Apache-2.0 / MIT |
| [tempfile](https://github.com/Stebalien/tempfile), [junction](https://github.com/tesuji/junction) (dev) | tests | MIT OR Apache-2.0 / MIT |

## Acknowledgements
The provider and API-key setup (one `*_API_KEY` per provider, numbered keys with fallback, `provider/model` naming, custom providers) follows the approach of [free-claude-code](https://github.com/Alishahryar1/free-claude-code). No code from that project is included.

"Claude" is a trademark of Anthropic. OpenClaude is an independent project and is not affiliated with or endorsed by Anthropic.

## Bundled skills
`skills/{skill-creator,frontend-design,webapp-testing,mcp-builder,pdf,docx,xlsx,pptx}` are copied unmodified from https://github.com/anthropics/skills at commit e4bb5d960d87126ff3b3a8af1a104b7db67560ba.
Each is licensed under the Apache License 2.0; the full text is in its own `LICENSE.txt`. Copyright Anthropic, PBC.
Re-sync with `node scripts/sync-skills.mjs [sha]`.
