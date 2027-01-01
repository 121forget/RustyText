<p align="center">
  <img src="assets/readme/icon.png" alt="RustyText icon" width="120" height="120">
</p>

<h1 align="center">RustyText</h1>

<p align="center"><b>Native Windows text-selection toolbar · Lightweight · Low memory</b></p>

<p align="center">
  <a href="https://github.com/121forget/RustyText/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/121forget/RustyText?style=flat-square&label=Release"></a>
  <a href="https://github.com/121forget/RustyText"><img alt="GitHub Stars" src="https://img.shields.io/github/stars/121forget/RustyText?style=flat-square&label=Stars&color=yellow"></a>
  <a href="https://github.com/121forget/RustyText/releases"><img alt="Downloads" src="https://img.shields.io/github/downloads/121forget/RustyText/total?style=flat-square&label=Downloads&color=brightgreen"></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/badge/License-GPL--3.0--or--later-red?style=flat-square"></a>
  <a href="https://www.rust-lang.org/"><img alt="Rust" src="https://img.shields.io/badge/Rust-1.85%2B-orange?style=flat-square&logo=rust&logoColor=white"></a>
  <a href="https://github.com/121forget/RustyText/releases"><img alt="Windows" src="https://img.shields.io/badge/Platform-Windows-blue?style=flat-square&logo=windows&logoColor=white"></a>
</p>

<p align="center"><a href="README.md">简体中文</a> | <b>English</b></p>

<p align="center"><a href="https://rustytext.pages.dev/">Website &amp; Action Library</a> | <a href="https://rustytext.pages.dev/qq-group.png" title="Open the QQ group QR code">QQ group: 1139667225</a></p>

<p align="center">
  <img src="assets/readme/demo-translate.gif" width="820" alt="Select an English paragraph, the toolbar appears, click Translate, and the result streams into a popup">
</p>
<p align="center"><sub>01 · Translate: select an English paragraph, click "Translate", and the result streams into a popup</sub></p>

RustyText is a native Windows text-selection toolbar rewritten and extended from **TextGO**. Select some text to translate it, search the web, open links, convert naming styles, or run custom actions.

## Demo

Real recordings of built-in actions and action library scenarios (the number identifies the action):

| 02 · Bilingual translation | 03 · Jump to editor |
| --- | --- |
| <img src="assets/readme/demo-bilingual.gif" width="390" alt="Select a Chinese paragraph and it is translated into English automatically"> | <img src="assets/readme/demo-editor-jump.gif" width="390" alt="Select editor_jump.rs:381 to jump to that line in the editor"> |
| With Chinese and English configured, the translation direction follows the selected text | Select `file:line` to open the matching editor at that line (requires the "Jump to editor" extension) |
| **04 · Open link** | **05 · Platform search** |
| <img src="assets/readme/demo-open-link.gif" width="390" alt="Select a GitHub link and click Open link"> | <img src="assets/readme/demo-search.gif" width="390" alt="Select a keyword and choose a platform search action"> |
| Select a link and click "Open link" to open it in the default browser | Select a keyword to use the default search, or platform actions such as Zhihu or Bilibili (platform actions must be installed from the action library) |
| **06 · Local file search** | **07 · Naming conversion** |
| <img src="assets/readme/demo-local-search.gif" width="390" alt="Select a keyword and search local files with File Explorer"> | <img src="assets/readme/demo-naming.gif" width="390" alt="Select a variable name and convert it to camelCase, replacing the selection"> |
| Select a keyword and search local files with File Explorer (requires the "Search with File Explorer" script from the action library) | Select a variable name and use built-in actions such as camelCase or snake_case; the result replaces the selection directly |

## Highlights

- **Native and lightweight**: the tray, selection monitoring, and toolbar are built with Rust and Win32, and the settings page is a native GPUI window in Rust that opens on demand and releases its UI resources when closed, returning to the tray baseline. The app does not depend on WebView2 at all. In our Windows testing, background memory usage is about **5 MB** with settings closed and around **50+ MB** while settings are open.
- **Everyday actions built in**: translate, bilingual translation, open links, web search, camelCase / PascalCase / snake_case / CONSTANT_CASE naming conversions, text and regex processing — all ready out of the box, with results able to replace the selection directly. Platform searches and local file search can be downloaded on demand as actions from the action library, and the editor jump is installed on demand as an extension (currently the only online extension).
- **Action groups**: keep several common actions in one group. Clicking the group in the toolbar opens a secondary panel anchored to that button, and right-clicking runs the first action in the group directly; each item can set its own icon and output mode (copy, popup, direct replace, and so on).
- **Application jump**: send selected text straight to a chosen app — switch to its existing window when it is running, or bring it back from the tray or launch it when it is not.
- **Flexible recognition and actions**: supports mouse drag, double-click, triple-click, Shift + click, and custom keyboard shortcuts. Each shortcut can be configured with its own recognition rules and actions.
- **Fullscreen and scenario handling**: automatically pauses selection while a fullscreen application is active and resumes when leaving fullscreen, reducing accidental triggers in games, videos, and presentations. Also handles lock screen and sleep transitions.
- **Isolated data and security**: uses its own application identity, config directory, and installation directory, separate from TextGO, and never overwrites TextGO files or settings. API keys are encrypted with Windows DPAPI, and config exports exclude secrets by default.

## Recent Updates

### v0.6.1

- **Application jump actions** now automatically switch to an existing window or reopen the app from the system tray. If no usable window is found, RustyText launches the app. Existing actions use this behavior automatically.

### v0.6.0

- **Application jump actions** — Configure a separate app-jump action, choose an installed app, set launch arguments and a working directory, or activate an already-running window. Launch arguments support selected text and clipboard tokens, and each app action can set its own default output mode.
- **Action group icons** — Set a built-in or custom icon independently for every item inside an action group.
- **Popup insertion target** — With a result popup pinned, click another app's input field before choosing Insert to send the result to that window.
- **Contact** — The About page now shows the RustyText QQ group QR code and can copy the group number.

### v0.5.4

- **Script result popup** — Script actions support “Popup” and “Popup + Copy” from the selection toolbar and quiet keyboard shortcuts. The shared result window supports copying, pinning, inserting, and viewing the source text. It uses the configured corner radius, opacity, and font size. The Text Statistics action package defaults to popup output when imported.
- **Default script output** — The script editor adds a “Default output” button with five choices (Copy, Popup, Popup + Copy, Direct replace, and No output). Rules set to “Follow action” use the script default. An explicit rule setting takes precedence.
- **Import preview** — Corrected support status for script popups, default script output, predicate scripts, and action groups.
- **About page links** — “GitHub repository” and “Website & Action Library” now appear side by side with icons and text.
- **Script execution reliability** — Interpreter startup clears options injected by the host and automatic discovery prefers standalone Node.js and Python installations. JavaScript and Python actions and JavaScript predicates run from temporary files. Execution failures are logged, and the app shows a specific message when Windows application control explicitly denies interpreter startup.

### v0.5.3

- **Nested scrolling fixed**: fixed the settings page scrolling together with the "custom list" and the web-search browser dropdown. A visible-scroll-position wheel arbiter now lets the inner container claim the wheel while it can still move, then chains to the outer settings page at the edge—no simultaneous scrolling and no getting stuck at the boundary.
- **`rustytext://` deep links**: added `rustytext://open` to open settings and `rustytext://install?url=...` to download an action package from an action library. Downloads only open the settings import preview; configuration changes require explicit user confirmation. Only HTTPS download URLs are accepted (HTTP is allowed for loopback addresses).
- **Release workflow**: added the `Sync version tag` GitHub Actions workflow to create a matching version tag when `Cargo.toml` changes on `main`.

### v0.5.2

- **Long-press trigger**: fixed long-press not firing. It no longer goes through selection capture and instead opens a paste-only toolbar at the pointer; added a "Silent paste on long press" toggle that sends Ctrl+V immediately without showing the toolbar.
- **General settings**: split into separate cards for Selection, Long press, Behavior and permissions, History, and Blacklist; script source fields now use a code editor with line numbers and syntax highlighting for Python / Shell / PowerShell / JavaScript.
- **Install and uninstall**: the installer finish page now offers "Add or merge preset rules" or "Don't ask again", shown only until the preset choice has been handled; existing configs merge the preset by id/name while preserving current settings and credentials, fresh installs apply it directly, and the built-in preset contains no API credentials or custom providers. The uninstaller adds an optional "Also delete user configuration and data" choice.
- **Import messages**: removed legacy TextGO format compatibility hints; unrecognized config files now consistently report a missing `schemaVersion`, while the legacy `longPressSilentPaste` setting is still imported.

### v0.5.1

- **Selection keeps working while settings is open**: with the settings window left open, selecting text in other apps such as browsers and editors still shows the toolbar as usual; dragging inside the settings page's own controls does not trigger it. Previously opening settings paused all selection monitoring, and toolbar requests could not be shown until settings was closed.

### v0.5.0

- **Result popup**: both the source text and the output are directly editable. The source appears above the output as a single line by default and expands via the chevron or Ctrl+Enter, with an accent-colored bar on the left. After editing the source, click "Rerun" to execute the current action again with the new text; streaming output never overwrites manual edits. After a translation finishes, the target-language picker stays visible at the bottom and switching the language re-translates the current source, while the other result-page buttons remain unchanged.
- **Action group right-click**: left-click a toolbar action group to open its secondary panel, right-click to run its first action directly (no context menu), including groups inside the secondary panel. Action group settings now explain this behavior.
- **Title bar theme toggle**: a dark/light toggle button now sits left of the minimize button (sun in light mode, moon in dark mode). Clicking switches and saves immediately, syncing the tray, toolbar, and result popup appearance.
- **Custom lists**: the six custom lists (classification models, regex, scripts, AI chat, script execution, web search) now have a selection circle at the start of each row, with move-up/move-down and vector delete icons at the end. The header adds import and "Export selected" buttons, exporting selected rows as re-importable config JSON; the expanded editor panel no longer duplicates the delete button.

### v0.4.1

- **Built-in text action fixes**: word splitting and naming conversions (camelCase, PascalCase, snake_case, kebab-case, CONSTANT_CASE, lower case, upper case, Start Case) now match original TextGO (es-toolkit) — word splitting keeps emoji and handles mixed-script text and non-ASCII digits; Start Case lowercases the rest of each word; Deburr covers more Latin Extended characters and combining marks; HTML unescape decodes zero-padded entities such as `&#039;`.
- **Toolbar label**: the camelCase action is now titled "小驼峰命名" (lower camel case naming) in the toolbar, making it clearly distinct from Pascal Case.

### v0.4.0

- **Action groups**: a rule's action can be an action group with a custom name and icon, containing multiple selected actions. Clicking a group in the toolbar opens a secondary panel anchored to that button without hiding the toolbar; click again to collapse it. Groups can also be opened directly from "More".
- **Unified output modes**: output is unified into six modes: Follow action, Copy, Popup, Popup + Copy, Direct replace, and Silent. An action group is a container without its own output setting, while each item inside configures its output independently. Rule rows and group items share the same icon-only output button, with the current mode shown on hover.
- **Direct replace**: writes the result to the clipboard, switches back to the source window, and pastes it over the selection. If pasting fails, the result stays on the clipboard with a notice. Built-in text processors such as reverse text, trimming, and case/naming conversions use Direct replace by default.
- **Browser selection for web search**: choose Chrome, Edge, Firefox, Opera, or domestic browsers such as Quark, QQ Browser, 360 Secure/Extreme, Sogou, Cheetah, 2345, and Maxthon, or provide a custom browser executable path. Leave empty to use the system default browser.
- **Installer**: the finish page now offers a "Launch RustyText now" option.

### v0.3.0

- **Extension management**: the Extensions settings page switches between installed and installable extensions, with details, enable, disable, and uninstall actions, plus installation from local `.rtxext` packages. Upgrades preserve installed extensions and their enabled/disabled state.
- **Editor jump extension**: after installing and enabling it, selecting text like `main.rs:42` or `Program.cs:10:27` opens the matching editor at the specified line or column, supporting VS Code, Notepad++, and others. A toolbar button is added automatically by default and can be disabled in settings.
- **Compatibility and polish**: improved compatibility with the Magic Vision Community edition Dock; added a system tray icon visibility toggle; fixed the console window briefly flashing when launching `rustytext.exe`.

### v0.2.0

- Added an "Insert" button to the result popup that switches back to the original window and pastes the content.
- Appearance settings can upload an application icon and adjust settings window corner radius; toolbar size is now a continuous 60%–200% slider.
- Custom SVG, PNG, and ICO icons can be uploaded for rules and prompts.
- The blacklist in General settings can be populated from installed applications.
- Polished the About page; tray hover shows only RustyText and the context menu displays the version.

## AI Features

### One-way translation

Select text and pick a target language to translate immediately, with no fixed language preset required. Each translation can choose Chinese, English, Japanese, or another target language for the current content.

### Bilingual translation

After choosing two languages, RustyText detects the translation direction from the selected text. For example, with Chinese and English configured, Chinese text is translated to English and English text to Chinese.

### Chat mode

Ask questions about selected text, paragraphs, or code. The result window streams responses and supports follow-up questions, making it useful for explaining code, summarizing articles, analyzing errors, polishing text, or discussing a selection.

## Recognition and Actions

- **Recognition**: built-in rules, regular expressions, classification models, language detection, and recognition methods provided by extensions, enabled per shortcut.
- **Actions**: text conversion, naming conversion, LaTeX to OMML, opening links and paths, scripts, web search, AI actions, and extension actions.
- **Action groups**: one recognition rule can map to an action group holding several common actions, presented as a secondary toolbar panel.
- **Output modes**: every action (and every item inside an action group) independently chooses Follow action, Copy, Popup, Popup + Copy, Direct replace, or Silent.
- **Extensions**: distributed as standalone packages that can be installed, enabled, or uninstalled from Extensions settings; optional capabilities include editor line/column jumps.
- **Minimal toolbar**: supports an icon-only minimal mode, plus system, light, and dark themes.

## Installation

Download the latest `RustyText-0.6.1-setup.exe` from [Releases](https://github.com/121forget/RustyText/releases) and run the installer. You can launch RustyText directly from the final installer page.

## Relationship with TextGO

RustyText is rewritten and extended from [C5H12O5/TextGO](https://github.com/C5H12O5/TextGO), reimplementing background monitoring, the tray, and the toolbar with Rust and native Windows components. Thanks to TextGO author Xylitol (C5H12O5) and project contributors for the original implementation and design.

RustyText adds background resource optimizations, fullscreen selection pausing, on-demand one-way translation with per-translation target language selection, bilingual translation, AI chat mode, as well as action groups, unified output modes with direct replace, and extension management.

RustyText and TextGO run independently with separate application identities, config directories, protocols, and installation directories, and RustyText does not overwrite TextGO program files or user configuration.

## Build

Requires Rust 1.85+, MSVC, Windows SDK, and NSIS 3.11.

```powershell
cargo test --workspace
cargo build --release
.\scripts\build-installer.ps1
```

If NSIS is installed in a custom directory, pass `-MakensisPath` to point to `makensis.exe`. Build outputs go to `target/`. The repository does not include build artifacts, installers, user data, TextGO data, credentials, or key files.

Release: when a push to `main` changes `[workspace.package] version` in `Cargo.toml`, the `Sync version tag` GitHub Actions workflow automatically creates the matching `vX.Y.Z` tag (existing tags are never moved), keeping Release tags in sync with the version.

## License

RustyText continues TextGO's `GPL-3.0-or-later` license; see [LICENSE](LICENSE) for the full terms. Upstream copyright notices and third-party asset licenses are listed in [NOTICE.md](NOTICE.md).
