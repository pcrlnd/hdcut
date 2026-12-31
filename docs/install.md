# Installing hdcut

## Install

Windows (PowerShell):

```powershell
irm https://pcro.land/hdcut.ps1 | iex
```

Linux / macOS:

```sh
curl -fsSL https://pcro.land/hdcut | sh
```

The scripts download the latest release from GitHub (checking its SHA-256) and install it. They do not download ffmpeg and ffprobe: do that later with `hdcut --get-tools` or in the app (Tools > Tools setup). Run the command again to update. They never use sudo.

- Windows: `%LOCALAPPDATA%\Programs\hdcut\hdcut.exe`; the folder is added to the user PATH (not the machine PATH) and a Start menu and a desktop shortcut are created.
- Linux (x86-64): `~/.local/share/hdcut/hdcut`, with config.toml next to it and the downloaded tools in `~/.local/share/hdcut/tools` (so they never shadow your system's ffmpeg); that folder is added to your PATH in `~/.bashrc`, `~/.zshrc`, fish's `conf.d/hdcut.fish` or `~/.profile`, plus an application menu entry, `~/.local/share/applications/hdcut.desktop`.
- macOS: `/Applications/hdcut.app`, or `~/Applications/hdcut.app` if `/Applications` is not writable; the quarantine flag is removed. The app's `Contents/MacOS` folder is added to your PATH (in `~/.bash_profile`, `~/.zshrc`, fish's `conf.d/hdcut.fish` or `~/.profile`) so `hdcut` starts it from a terminal.

The installers also associate `.hdcut` project files with hdcut, so double-clicking a project opens it: on Windows per user in the registry (`HKCU\Software\Classes`, without overriding a choice you made in Explorer), on Linux with a MIME type (`~/.local/share/mime/packages/hdcut.xml`) and the `MimeType` of the desktop entry, and on macOS the app declares the file type and is registered with Launch Services. On Linux and macOS hdcut is also listed under "Open with" for mp4, mkv and ts files, without becoming their default program.

To install by hand, see [Download](#download).

## Download

Prebuilt packages are on the [GitHub Releases](https://github.com/pcrlnd/hdcut/releases) page:

- Windows x64
- Linux x64
- macOS universal

The one-line installers in [Install](#install) do this for you. The macOS app is not signed. On first launch, right-click it and choose Open, or allow it in System Settings > Privacy & Security.

## Requirements

ffmpeg and ffprobe are needed to open and export files. hdcut can download both (see below), or you can install them yourself. Exporting needs ffmpeg 7.0 or newer; an older one is refused with a message when an export starts. mpv is optional, for the alternative video player.

### Downloading the tools

Tools > Tools setup… (also in the welcome box when a tool is missing) opens a window where you choose how ffmpeg and ffprobe are found: *Find automatically* (the places listed below), *Set up manually* (choose the folder of ffmpeg and ffprobe) or *Download to the tools folder* (only the downloaded tools are used). The choice applies at once, and the window always shows which ffmpeg and ffprobe are in use. In the download mode the window lists the tools with the installed version and where it is, the latest version and the status, with a progress bar while they download. One button below downloads what is missing or out of date, downloads everything again, or cancels. `hdcut --get-tools` (`-gt`) does the same from a command line: it downloads what is missing or out of date, with a progress line, and exits; `--force` downloads everything again. Every download is verified with its SHA-256. After a download hdcut uses the new tools at once.

- ffmpeg and ffprobe: the latest stable GPL static build (the release tagged `latest`) from [BtbN's FFmpeg-Builds](https://github.com/FFmpeg-Builds/FFmpeg-Builds) on Windows and Linux (x86-64), from [ffmpeg.martin-riedl.de](https://ffmpeg.martin-riedl.de/) on macOS (the build for the Mac's architecture, arm64 or x86-64).

Only what is missing or out of date is downloaded. A tool that is only found in PATH or next to the program but not in the tools folder counts as not installed, so it is downloaded (a build that does not come from the sources above, such as a distribution's ffmpeg, is replaced too, but only in the tools folder: nothing outside it is touched).

Where the tools are saved:

- Windows: the `tools` folder in the folder of the hdcut executable, next to `config.toml`.
- Linux: the `tools` folder in the folder of the hdcut executable (`~/.local/share/hdcut/tools`), so the tools are not on the PATH.
- macOS: `~/Library/Application Support/hdcut/tools` when hdcut runs from an `.app` bundle (the signed bundle is never written to); otherwise the `tools` folder in the folder of the executable.

A new file is written next to the destination and renamed into place. On Windows a running (locked) tool is renamed to `<name>.exe.old` first; the leftover is removed the next time.

In *Find automatically* mode hdcut looks for the tools in this order:

1. the tools folder (above);
2. the folder of the hdcut executable;
3. PATH (and, on macOS, `/opt/homebrew/bin` and `/usr/local/bin`).

ffprobe is taken from the folder of the ffmpeg that was found. *Set up manually* uses only the chosen ffmpeg folder (and ffprobe in it). *Download to the tools folder* uses only the tools folder.

## Troubleshooting: graphics backend

hdcut draws with wgpu. On Windows it uses DirectX 12 by default. If the window stays blank or white (for example over remote desktop tools such as RustDesk) or the rendering is wrong, set the environment variable `WGPU_BACKEND` before starting hdcut: `gl` or `dx12` on Windows, `vulkan` or `gl` on Linux. When `WGPU_BACKEND` is set, it overrides the default and wgpu uses the backend you named. When it is not set, Windows uses DX12; on Linux wgpu chooses between Vulkan and OpenGL, and on macOS it uses Metal. An empty or unknown value is ignored.

On Windows, DX12 shows its frames through DirectComposition by default, so the window doesn't jitter while it is resized. To use the older HWND swap chain instead, set `WGPU_DX12_PRESENTATION_SYSTEM` to `hwnd` (`visual` is the default).

PowerShell example: `$env:WGPU_BACKEND = "gl"; .\hdcut.exe`

The same from the command line: `hdcut.exe -wb gl`.

## Building from source

```
cargo build --release
```

On Linux no GTK is needed: file dialogs use the XDG desktop portal, with zenity as a fallback.

