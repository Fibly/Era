# Era

A liquid-glass media player for Windows and Arch Linux, built as a native Rust app on
[rust-glass](https://github.com/MasterKPG/rust-glass) — no webview, no Tauri.

Era plays video into a GPU texture that the glass UI bends and blurs around:
the pill-shaped control bar, the quick menus, the settings window and the seek
previews are all real glass elements rendering over the picture, in a single
window. The experience is tuned around local media: folder playlists,
remembered audio and subtitle choices, styled subtitles, frame-accurate
seeking, and live-tunable glass appearance.

## Arch Linux

Install the x86_64 `.pkg.tar.zst` from GitHub Releases with `sudo pacman -U`,
or use `yay -S moonshift-era-bin` once the AUR listing is live. Launch
**Era** from your desktop or run `moonshift-era`. See the
[Arch guide](packaging/arch/README.md) for dependencies, builds, Wayland
behavior and automatic AUR updates.

## Features

- **Native video playback** — decoded by an FFmpeg-backed engine; every frame
  is converted to RGBA (with HDR tone mapping and aspect handling) and drawn
  behind the glass controls, so refraction and blur bend the actual picture.
- **Liquid-glass controls** — play/pause, ±10 s skip, a seek bar with hover
  thumbnails, volume and mute, track and settings menus, and fullscreen, all
  on one adaptive glass pill.
- **Custom window chrome** — a draggable title bar with open, minimize,
  maximize/restore and close. Era fits the window when a video loads.
  On Windows, resize drags also preserve the video’s aspect ratio.
- **Folder playlists** — opening a video builds a playlist from its folder.
  Autoplay advances when another file is available. Play or Space replays
  a finished file. Loop repeats the current video, audio or sequence until
  disabled or Era closes. It overrides Autoplay without changing the saved
  preference. Use `N` / `P` to jump between videos.
- **Audio and subtitle tracks** — switch streams from the quick menu or
  settings. Era remembers your choices per series and re-applies them to
  similar videos, with a one-click "forget" action.
- **Subtitle overlay** — text and bitmap cues render above the video with
  configurable size, weight, colors, background opacity, outline, and
  vertical position.
- **Seek previews** — hovering the scrubber decodes and shows the frame at
  that position, then hides when the cursor leaves the bar.
- **Glass settings** — dark appearance, tint, reduced transparency, reduced
  motion, and increased contrast map directly onto the rust-glass theme and
  persist in settings.
- **Settings window** — a sidebar-driven overlay covering Playback,
  Audio & Subtitles, Subtitle Style, Appearance, Image Sequences, Default Player, and Updates.
- **Dynamic fullscreen** — hide the title bar while keeping the window at its
  current size and position, so the picture fills the space the frame used;
  or true borderless fullscreen.
- **Keyboard shortcuts** — Space toggles playback, ←/→ seek ±5 s (hold to
  repeat), `,` / `.` step one frame, `N` / `P` move through the playlist, and
  Escape leaves fullscreen.
- **Zoom** — Scroll over the picture to zoom around the pointer. Press
  `+` or `=` to zoom in, `-` to zoom out and `0` to fit. Zoom ranges from
  25% to 800% of the fitted picture and resets when a new file opens.
  When zoomed in, hold the left mouse button and drag the picture to pan.
- **Single instance** — launching Era again (for example "Open with" on a
  media file while it runs) hands the file to the running player.

## Image sequences

Use **Open media**, drop a file, or open it from Explorer. Choose any
frame from an EXR, PNG, JPEG, TIFF, BMP, TGA
or WebP sequence. Era matches the last number in the name and requires
the same prefix, suffix and extension. Playback starts at the first
available frame in numeric order and skips gaps. To see the exact file you
opened instead, press **C** and choose **View selected image only**.
Single EXRs still use the color controls.
Sequence images are limited to 8192 pixels on either axis and the decoder’s
allocation limit. Large frames keep their resolution and need more memory.

Click the **fps** button or press **C** over the player for frame rate and
color controls. Space pauses or resumes. Comma and period step one frame.
The timeline shows frame positions from 1 to the number of files.

The default is 24 fps. Set the saved rate before opening a sequence. A
change during playback lasts for that open sequence. At open, Era checks
the following sources in order and takes the first valid rate from 1 to
240 fps.

1. Shot files next to the frames. For `shot.0001.exr`, use `shot.info.json`,
   `shot.json`, `shot.info.txt` or `shot.txt`.
2. The first frame's EXR `framesPerSecond` attribute.
3. `sequence.json`, `info.json`, `sequence.txt` or `info.txt` in the frame folder.
4. The saved default.

Examples include `{"fps":"24000/1001"}` in JSON and `Frame Rate: 25 fps` in
text. Era ignores malformed sidecars and files larger than 64 KiB.

### OpenColorIO

Use **Choose** to load your own Blender, ACES or other compatible `.ocio`
file. Leave the associated LUT folders beside it. Choose the input color
space, display and view for the shot. Era remembers these choices and
applies them to detected sequences and EXR stills. The display
transform runs on floating-point values before conversion to the player's
8-bit surface. Check the input space when changing productions.

**Clear** removes the selection. With no config, Era assumes linear RGB
for EXR and converts it to sRGB. Other sequence images keep their encoded
RGB. No profiles or LUTs ship with Era. If a config or LUT goes missing,
restore the files, choose another config or clear the selection.

## Keep on top

On Windows and X11, use the pin beside Minimize or the switch under **Settings → Appearance** to keep this window on top until you unpin or quit.

## Appearance

In **Settings → Appearance**, choose a custom icon or accent. Era
saves a square copy of the icon in its app data folder. Reset restores the
built-in mark. The title bar, empty state and running window use this icon.
Installed shortcuts and the executable keep their original icon. Bright
accents are darkened on controls to keep white labels readable.

### Audio visualizer

Open an audio file to see its frequency spectrum. With embedded artwork, Era
shows the cover, track title and artist over a blurred copy of the cover.
If the title is missing, Era uses the filename. Tracks without usable
artwork show bars only.

In **Settings → Appearance → Album artwork**, choose **Cover and backdrop**
(the default), **Backdrop only**, **Cover only** or **Bars only**. The bars
follow the actual stereo output. Pausing playback stops spectrum analysis.

## Default player

In **Settings → Default Player**, search for file types or browse the
categories, select extensions and choose **Open Windows Settings**. Confirm
each association in Windows. Era registers the current executable for
those formats under your account. Install or move it to its permanent
location first.

On Linux, select **Set as default** to apply the selected MIME types.

## Building

For Arch Linux use the [Linux build wrapper](packaging/arch/README.md#build-locally).

### Windows

You need Rust 1.90+ (the project pins a recent stable toolchain), a GPU with
Vulkan or DirectX 12, FFmpeg development libraries for the `ffmpeg-next`
crate, and LLVM for bindgen. Check out [Photon](https://github.com/moonshift-studio/Photon)
as a sibling folder named `Video Rendering Pipeline`. Windows and Arch use
the same revision with [shared decoded frames](https://github.com/moonshift-studio/Photon/pull/6).
From the Era directory in PowerShell run

```powershell
git -C "../Video Rendering Pipeline" fetch origin 3342c4adc2571ab19000678e364a58fc5952452c
git -C "../Video Rendering Pipeline" checkout --detach FETCH_HEAD
./scripts/build-player.ps1
```

This release script uses a local Cargo path override under `target` to
exclude the OCIO crate's internal identity profile, then checks the
executable. The installer uses the same script. A plain Cargo developer
build may contain the library's internal raw profile.

For the optimized Windows release, run `./scripts/build-optimized.ps1` in
PowerShell with Git installed. It applies the version-checked patches in
`scripts` to private copies of rust-glass and cosmic-text under `target`
and delegates to `build-player.ps1` when that script is present. The
release tries hardware Vulkan before normal adapter selection and respects
`WGPU_BACKEND`. Font discovery and the first font matches run during
graphics setup. Eligible local videos show a paused first picture during
graphics initialization. The optimized Windows and Arch builds hold the
playback clock through the first visible redraw. If the audio driver
fails to open or stalls at startup, Era warns once and continues silently.
Check the audio output and restart Era to retry.

The optimized renderer reuses matching video textures and returns pixel
buffers to Photon after upload. Streamed frames build only the mip levels
needed for the current scale, including after resizing while paused. A
native-size fullscreen picture without overlays goes straight to the
output without a second filtering or dithering pass. Plain Windows Cargo
builds use the upstream renderer. Run `./scripts/build-player.ps1 -Test`
to test the installer’s renderer and frame handoff without signing.

Both Windows and Arch use the same playback command queue, cached
library views, background artwork decoding and keyboard navigation for
long lists. Changes to settings take effect immediately and are saved in
batches. Closing the player flushes pending edits. Photon sends subtitles
at cue boundaries and starts the output stream when it receives audio.
Windows can start in silent mode when no default audio device exists.

The binary lands at `target/release/era.exe`. Run `cargo test` for the unit
tests (format classification, playlist naming, and the aspect-lock math).

FFmpeg is typically provided through vcpkg (`vcpkg install ffmpeg[x264,x265,...]
--triplet x64-windows`) with `PKG_CONFIG_PATH` pointed at its pkg-config files,
matching how the release workflow sets it up.

## Architecture

```
src/
  main.rs          entry: single-instance handshake, engine startup, run()
  app.rs           the rust-glass App: layout, title bar, control pill
  ui/              glass overlays: pill, quick menus, settings window,
                   seek preview, subtitles, toasts, visualizer
  state.rs         shared state between the UI, engine and pumps
  sequence.rs      frame discovery, transport, metadata and display transforms
  player.rs        engine wiring, transport, tracks, fullscreen, pumps
  video.rs         engine frames → RGBA textures, window fitting
  formats.rs       media extensions read from the FFmpeg demuxer registry
  library.rs       folder playlists and per-series track memory
  settings.rs      persisted settings (settings.json)
  thumbnail.rs     scrubber-hover thumbnail decoder
  audio_meter.rs   frequency analysis of the player’s stereo output
  updates.rs       self-updating against the signed release manifest
  window_frame.rs  aspect-ratio-locked resize drags (Win32 subclass)
```

## Release

`scripts/release.ps1` cuts a release: it bumps the version in Cargo.toml and
Cargo.lock (`patch`, `minor`, or `major`), commits, tags `v<version>` and
pushes both atomically, which triggers the GitHub release workflow:

```
powershell -File scripts\release.ps1 patch
```

The workflow builds FFmpeg through vcpkg, packages the Windows installer,
and publishes the tested Arch package and checksum on the same release.
[Configure AUR publishing](packaging/arch/README.md#enable-automatic-aur-updates)
once to update the listing with each release. To build the installer locally without releasing:

```
powershell -File packaging\build-installer.ps1 -Sign -Manifest
```

Add `-Publish` to also create the GitHub release (needs `gh`); signing
materials come from `deploy\scripts\setup-signing.ps1`, which stores the
code-signing certificate and the updater minisign key under `packaging\keys`.

## Updates

Arch users update through their package manager. On Windows, Era checks
`latest.json` from GitHub Releases at startup and from
Settings → Updates. Installing happens in the app: Era downloads the signed
setup exe, verifies its minisign signature against the embedded updater key,
and hands control to the deploy installer, which swaps the files and relaunches.
