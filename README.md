<p align="center"><img src="assets/icon.png" width="112" alt="Madify icon"></p>

<h1 align="center">Madify</h1>

<p align="center"><b>Source code of Madify — a lightweight web browser for Windows 10 and 11, written in Rust.</b></p>

<p align="center">
  <a href="https://github.com/madriztra/Madify/releases/latest"><b>Download</b></a>
  &nbsp;·&nbsp; <a href="https://getmadify.github.io/">Website</a>
  &nbsp;·&nbsp; <a href="https://github.com/madriztra/Madify">Releases &amp; issues</a>
  &nbsp;·&nbsp; <a href="#contributing">Contributing</a>
</p>

Madify is a free, lightweight web browser for Windows. The whole app — window, tabs, menus, settings, home page — is native Rust, about 1.4 MB. Web pages are rendered by Microsoft's WebView2 (Chromium), which Windows 11 already includes, and the web engine only starts when you open a website.

This repository holds the full source. Releases, the download, documentation, and the issue tracker live in the [madriztra/Madify](https://github.com/madriztra/Madify) repository.

## Build

You need [Rust](https://rustup.rs/) with the MSVC toolchain on 64-bit Windows.

```powershell
.\build.ps1 -Test
```

This runs the tests and writes `Madify.exe`, `Madify-Setup.exe`, and `Madify-Portable.zip` to `dist\`. Drop `-Test` to skip the tests. To build just the browser binary:

```powershell
cargo build --release -p madify
```

## Project layout

| Path | What it is |
| --- | --- |
| `src/` | The browser: window, tabs, UI drawing, settings, home page, extensions |
| `src/engine.rs` | WebView2 integration (the Chromium web engine) |
| `src/crx.rs`, `src/ext.rs` | Chrome Web Store extensions (CRX3 download and management) |
| `src/translate.rs` | Page translator and quick translate, contributed by [PhamTriHien](https://github.com/PhamTriHien) |
| `src/google.rs`, `src/sync.rs` | Optional Google sign-in (OAuth) and sync |
| `setup/` | The installer and uninstaller (one self-drawn exe) |
| `assets/` | Icon, logo, and `lang.txt` (the five-language string table) |
| `store/` | Microsoft Store packaging |
| `build.ps1` | Builds the browser, the installer, and the portable zip into `dist\` |

Interface strings are keyed in Indonesian in the code and translated in `assets/lang.txt` as `id|en|es|zh|ar`. The tests check that every key is present in all five languages.

## Contributing

Contributions are welcome — bug fixes, features, translations, and documentation.

1. Open an [issue](https://github.com/madriztra/Madify/issues) first for anything larger than a small fix, so we can agree on the approach.
2. Fork, create a branch, and make your change. Keep it focused.
3. Run `.\build.ps1 -Test` and make sure the tests pass.
4. Open a pull request describing what changed and why.

Please keep the code style consistent with what is already there. By contributing you agree that your contribution is licensed under the project's MIT license.

## Google sign-in (optional)

Google sign-in needs a `google.json` OAuth client file from Google Cloud. It is read at build time (and at runtime from beside `Madify.exe` or the data folder) and is intentionally **git-ignored** — it is never committed. The browser builds and runs fine without it; Google sign-in is simply disabled.

## License

[MIT](LICENSE) © 2026 madriztra.

Madify renders pages with Microsoft WebView2, which is made by Microsoft and governed by Microsoft's own terms.
