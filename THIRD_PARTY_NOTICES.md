# Third-party notices

OpenClaude is MIT licensed (see [LICENSE](LICENSE)). It depends on the open-source packages below, each under its own license. Full license texts ship inside each package in `node_modules/<package>/LICENSE`. The Windows desktop shell is built with [Tauri](https://github.com/tauri-apps/tauri) 2 (MIT OR Apache-2.0); it bundles no Electron or Chromium — the web view is the Windows WebView2 runtime.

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
| @tauri-apps/cli (Tauri 2 desktop shell; `src-tauri/` uses tauri, tauri-plugin-dialog/opener/single-instance) | MIT OR Apache-2.0 |
| typescript | Apache-2.0 |
| eslint, eslint-config-next, @eslint/eslintrc | MIT |
| @types/node, @types/react, @types/react-dom | MIT |

## Acknowledgements
The provider and API-key setup (one `*_API_KEY` per provider, numbered keys with fallback, `provider/model` naming, custom providers) follows the approach of [free-claude-code](https://github.com/Alishahryar1/free-claude-code). No code from that project is included.

"Claude" is a trademark of Anthropic. OpenClaude is an independent project and is not affiliated with or endorsed by Anthropic.

## Bundled skills
`skills/{skill-creator,frontend-design,webapp-testing,mcp-builder,pdf,docx,xlsx,pptx}` are copied unmodified from https://github.com/anthropics/skills at commit e4bb5d960d87126ff3b3a8af1a104b7db67560ba.
Each is licensed under the Apache License 2.0; the full text is in its own `LICENSE.txt`. Copyright Anthropic, PBC.
Re-sync with `node scripts/sync-skills.mjs [sha]`.
