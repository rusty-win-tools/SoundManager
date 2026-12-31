<p align="center"><img src="docs/images/banner.svg" width="100%" alt="Rusty Sound Manager: Adjust playback devices and individual app volumes"></p>
<h1 align="center"><img src="docs/images/icon.svg" width="40" height="40" align="middle" alt=""> Rusty Sound Manager</h1>
<p align="center"><a href="#windows-downloads">Install</a> &middot; <a href="#mix-playback">Mix playback</a> &middot; <a href="#keyboard-shortcuts">Shortcuts</a> &middot; <a href="#privacy-and-limits">Privacy</a> &middot; <a href="#build-from-source">Build</a> &middot; <a href="https://github.com/rusty-win-tools/SoundManager/blob/main/docs/images/icon.ico?raw=true">Windows icon</a></p>

A native Windows playback mixer. Check the master and individual app sessions on a specific output, see live peak meters and preview changes to several controls together.

## Windows downloads

Choose the download that matches **Settings > System > About > System type**. No GitHub account is required.

| Your PC | Installer | Portable |
| --- | --- | --- |
| Intel or AMD (x64) | [Install x64](https://github.com/rusty-win-tools/SoundManager/releases/latest/download/SoundManager-windows-x64.msi) | [x64 ZIP](https://github.com/rusty-win-tools/SoundManager/releases/latest/download/SoundManager-windows-x64.zip) |
| Windows on Arm (ARM64) | [Install ARM64](https://github.com/rusty-win-tools/SoundManager/releases/latest/download/SoundManager-windows-arm64.msi) | [ARM64 ZIP](https://github.com/rusty-win-tools/SoundManager/releases/latest/download/SoundManager-windows-arm64.zip) |

- **Installer:** Close the app before updating. Run the MSI, then open **Rusty Sound Manager** from Start. It installs for your account only. Uninstall in **Settings > Apps** without removing your data or portable copies.
- **Portable:** Extract the ZIP to a folder and run `SoundManager.exe`. No setup is required.

The [latest release](https://github.com/rusty-win-tools/SoundManager/releases/latest) includes standalone executables and checksums.
To verify an MSI, ZIP or EXE, open PowerShell in your download folder and run
`Get-FileHash .\SoundManager-windows-x64.msi -Algorithm SHA256`, replacing the filename with yours.
Compare the hash with the entry for that filename in `SHA256SUMS.txt` from the same release.

Use Windows 10 or 11. If the app is already running, use its taskbar button.

## Mix playback

1. Check the output name above **Master**. Sound Manager starts on the Windows media default if available. **Outputs** lists playback devices, their availability and their Windows default roles. Select a connected one to edit it. This does **not** route sound or change the Windows default; use **Settings → System → Sound** for that.
2. Drag a slider, focus it and use arrow keys, or click the number and type a percentage. **Mute** and **Unmute** work independently of the level. These controls change real Windows settings immediately; Windows or the app can remember them after Sound Manager closes.
3. Search by app name or process ID. Each row controls one audio session, so an app can have several rows. **Active only** hides idle sessions. **Live peaks** toggles playback meters; values are sampled peaks in dBFS, not speaker loudness.
4. Use **Quiet** to cap the master at 20%, or **Solo** to mute other sessions without unmuting the selected one. **Quick actions** can also cap app levels, mute apps or remember one set of volume levels in memory. Caps never raise a level. Remembered levels exclude mute state and only restore on the same output and matching session instances.
5. Review the exact controls before applying a quick action. The preview can include idle and filtered sessions. **Undo action** previews reversing the last successful quick action on its original output, not individual slider or mute adjustments. Ended sessions and controls changed since the preview or action are skipped. Failed or partial changes are reported.

## Keyboard shortcuts

| Shortcut in Sound Manager | Action |
| --- | --- |
| F5 | Refresh devices and sessions |
| Ctrl+M | Toggle master mute on the Mixer page |
| Ctrl+F | Focus app or device search |
| Ctrl+U | Preview quick-action undo |
| Ctrl+B | Toggle the sidebar |

## Privacy and limits

Sound Manager runs offline. It uses documented Windows Core Audio playback interfaces only. It reads device names, session identifiers, process names and IDs, volume, mute and peak values. It doesn't open microphones, record audio, send telemetry or require an account. Remembered levels and undo are forgotten on exit. `%LOCALAPPDATA%\Rusty\SoundManager` holds only appearance preferences and a single-instance lock.

Windows Audio and a connected playback device are required. The selected device stays pinned if the Windows default changes or the device disconnects. Choose another output or reconnect it. If an app is missing, start playback on that output, wait a few seconds for automatic refresh or press **F5**. An active stream can be silent. Some drivers expose no meter or report peaks before mute; exclusive-mode audio can bypass shared session controls. Drivers may round volume to supported steps.

## Worksets and offline guide

Open **Worksets** from the sidebar or press **Ctrl+Alt+J**. Search page names,
saved worksets and the built-in guide. Press Enter to open the first matching page.
Choose **Build**, add pages in the order you use them, rearrange the steps and
save a named workset. Reopen it under **Saved** and choose a step to go there.
Press **Ctrl+Alt+J** again to pick up at the next step. A step changes the view;
it never automatically runs a command. Up to 24 worksets are stored locally in
`worksets.txt` alongside appearance settings.

## WinUI 3 preview

The optional WinUI 3 interface uses a local Rust engine. It stores its own settings
and Worksets under `%LOCALAPPDATA%\Rusty\SoundManager.WinUI`. The release downloads
still use the original interface; some features and shortcuts differ.

From the repository root, with the .NET 10 SDK, Windows App Runtime 2, stable Rust
for MSVC, Visual C++ tools and the Windows SDK:

```powershell
dotnet build .\winui\RustySoundManager.csproj -c Release -r win-x64
cargo test --locked --release --manifest-path .\winui\engine\Cargo.toml
```

Open `RustySoundManager.exe` in the build output. Keep `rusty-soundmanager-engine.exe` and
the other output files beside it. Press **Ctrl+Alt+J** for Worksets and help.

## Build from source

Use current stable Rust with the MSVC toolchain, Visual Studio C++ Build Tools and a Windows SDK (including `rc.exe`). For a cross-build, install the matching Rust target and MSVC libraries. From PowerShell at the repository root:

```powershell
cargo test --locked
.\release.ps1
# Or choose the target explicitly:
.\release.ps1 -Architecture arm64
```

Tests use simulated devices and sessions without calling the Windows mixer. Release output goes to `dist`.

### Build the Windows installer

From the repository root in PowerShell 7.3 or later, with the .NET 8 SDK or newer:

```powershell
.\release.ps1 -Architecture x64
.\installer\build.ps1 -Architecture x64
```

Use `arm64` in both commands for Windows on Arm. The installer script restores WiX 5.0.2
in a temporary folder and checks the packaged executable against the ZIP before writing
the MSI to `dist`.
