## Iridio v1.0.5

Fast, ultra-low-RAM native **desktop layer for Windows 11**: **Dynamic Island**, **Detachable & Top-Bar-Dockable Taskbar**, **Live Wallpapers** and **Desktop Utility Suite** built in pure Rust + Win32 + Direct2D/DirectWrite.

> **Zero external dependencies:** No Rust toolchain, no .NET, no Electron, no WebView2, and statically linked CRT (`+crt-static`) — works out of the box on any Windows 10/11 x64 PC.

---

### What's New in v1.0.5

- **Full top bar joined to the Island:** in the Full layout the bar touches the Cutout Island's sides and flows into it through a curved fillet; the Island's shadow and border follow the curve.
- **Fix:** the top bar sits flush at the top of the screen (no 1 px gap).

Earlier versions: [CHANGELOG.md](https://github.com/Monard2033/Iridio/blob/main/CHANGELOG.md)

---

### Installation

1. **Recommended (Full Installer):** Download **`Iridio-1.0.5-Setup.exe`** and run it to install into **`C:\Program Files\Iridio\`** (includes `Iridio.exe`, all bundled `assets\fonts\*.ttf`, and docs).
2. **Portable ZIP:** Or download **`Iridio-1.0.5-win64.zip`**, extract anywhere, and run **`Iridio.exe`**.
3. *(Optional)* Use `--settings` to open Settings immediately, or press `Alt + Shift + S` anytime.
