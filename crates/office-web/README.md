# office-web — browser viewer

A read-only viewer for rust-office documents that runs in the browser
(WebAssembly) and is published to GitHub Pages by
[`.github/workflows/pages.yml`](../../.github/workflows/pages.yml).

- **Drag and drop** a file anywhere on the page, or use **Open file…**.
- Writer: `.docx` `.odt` `.roffice.json` · Calc: `.xlsx` `.xlsm` `.xls` `.ods` `.csv` ·
  Impress: `.pptx` (slide list, ←/→ navigation, speaker notes).
- Files are read locally in the browser and never uploaded.
- `?src=<url>` opens a document from a URL (the host must allow CORS).

It reuses the same importers and renderers as the desktop app; PDF export is
disabled for the web build (`office-format` / `office-render` `pdf` feature).

## Build locally

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.128 --locked   # match Cargo.lock
CJK_FONT=/usr/share/fonts/opentype/ipafont-gothic/ipag.ttf crates/office-web/build-web.sh
python3 -m http.server -d crates/office-web/dist 8080
```

`CJK_FONT` is optional; it is copied to `dist/fonts/cjk.ttf` and loaded at
startup so Japanese text renders. The same viewer also runs natively:
`cargo run -p office-web -- path/to/file.docx`.
