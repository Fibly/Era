# Era on Arch Linux

## Install and update

On x86_64 Arch, download the `.pkg.tar.zst` and matching `.sha256` from
the same [GitHub release](https://github.com/moonshift-studio/Era/releases).
In a directory containing just that version, run

```sh
sha256sum -c moonshift-era-bin-*.pkg.tar.zst.sha256
sudo pacman -U ./moonshift-era-bin-*.pkg.tar.zst
```

After the first AUR publication, you can also install the same binary with
`yay -S moonshift-era-bin` or `paru -S moonshift-era-bin`. Review the recipe
first. Update through your AUR helper or repeat the direct install for a new
version. Remove with `sudo pacman -R moonshift-era-bin`. User data stays in place.

Launch **Era** from the desktop or run `moonshift-era "/path/to/video.mkv"`.
Opening another local file sends its absolute path to the running player.
In **Settings → Default Player**, choose formats and click **Set as default**.
Linux groups related extensions by MIME type. Installation alone leaves
your current defaults intact.

Use a Vulkan driver for your GPU, an ALSA output (including PipeWire's ALSA
plugin), and a desktop portal backend with a file chooser. On Wayland the
compositor controls focus, stacking and placement. Era hides the pin button
there. Floating windows request an initial fit. Interactive resize follows
the desktop's rules while the picture keeps its proportions. File and folder
pickers use Era as their parent so they can appear above a floating player.
On Wayland, Era prefers mailbox presentation when supported. This keeps
the latest frame synchronized with the compositor and avoids stalls when
the driver and compositor use different clocks.

A cold start holds the playback clock through the first visible redraw.
If the audio device fails to open or takes over two seconds to start,
Era warns once and continues silently. Check your audio route and restart
Era to retry. With PipeWire, check that the session manager is running.

Settings and custom icons use `$XDG_CONFIG_HOME/studio.moonshift.era`.
Library data and media sources use `$XDG_DATA_HOME/studio.moonshift.era`.
The source cache uses `$XDG_CACHE_HOME/studio.moonshift.era`. Defaults are
`~/.config`, `~/.local/share` and `~/.cache` respectively. An unlocked Secret
Service provider such as GNOME Keyring stores the key for saved credentials.
Without it, Era warns that new credentials last only for the session.

## Build locally

Start from the Era checkout with an up-to-date Arch system. Use the current
Vulkan driver for your GPU, or `vulkan-swrast` for software tests.

```sh
sudo pacman -S --needed base-devel git rust clang jq ffmpeg alsa-lib fontconfig \
  libx11 libxcursor libxi libxrandr libxkbcommon libxkbcommon-x11 wayland vulkan-icd-loader \
  libsecret shared-mime-info xdg-utils xdg-desktop-portal desktop-file-utils
git clone https://github.com/moonshift-studio/Photon "../Video Rendering Pipeline"
git -C "../Video Rendering Pipeline" fetch origin 3342c4adc2571ab19000678e364a58fc5952452c
git -C "../Video Rendering Pipeline" checkout --detach FETCH_HEAD
scripts/linux test --release
scripts/linux build --release
packaging/arch/build
```

Use `scripts/linux` for Cargo commands on Linux. The wrapper patches private
copies under `target` without changing the registry. The rust-glass hook
shares the window with Era and sets the desktop app ID. Linux also uses the
Windows renderer's texture reuse, frame buffer recycling and on-demand
mipmaps. On a CPU Vulkan adapter, a single unscaled opaque picture can go
directly to the X11 or Wayland window buffer. Controls, subtitles, zoom,
transparency and other compositions use Vulkan. Set
`ERA_DISABLE_SOFTWARE_PRESENT=1` to compare the Vulkan path on a CPU adapter.
The OCIO workaround matches the Windows build and rejects embedded profiles in the release binary.
If you set `CARGO_TARGET_DIR`, pass the binary path to `packaging/arch/build`.

### Test playback and responsiveness

Run the checks for recycled buffers, rendered pixels and switching
subtitle tracks mid-cue. The subtitle test generates a short video with
two local SRT tracks using the FFmpeg command-line tool.

```sh
scripts/linux test --release -- --ignored ui::video_layer::tests:: native_picture_survives startup_waits_for_redraw subtitle_events_follow --test-threads=1 --nocapture
```

Use the same adapter and build profile when comparing runs. The render
test starts with an opaque 1080p RGBA frame and waits for offscreen
completion. It excludes decoding, the compositor and vsync. There are ten
warmup and fifty timed frames per scene. On a software adapter the native
scene can use direct XRGB output. To measure the Vulkan path instead, set
`ERA_DISABLE_SOFTWARE_PRESENT=1`.

```sh
for scene in native scaled window controls subtitles; do
  ERA_BENCH_SCENE=$scene scripts/linux test --release -- --ignored measure_1080p_render --nocapture
done
scripts/linux test --release -- --ignored measure_playlist_menu --nocapture
scripts/linux test --release -- --ignored measure_episode_scroll measure_library_progress \
  measure_browsing_snapshot measure_volume_updates --test-threads=1 --nocapture
```

The playlist test creates 10,000 temporary files and times UI work and
completed frames separately. The episode test measures layout and scrolling
for 10,000 rows with alternating heights. The library and Jellyfin tests
use synthetic in-memory data. The volume test measures both per-edit time
and the burst through the final save. It reloads the file to verify the result.
No benchmark contacts an online service or requires an account.

### Build the package

Run the packaging step as a regular user. It uses `makepkg` twice, compares
both packaged binaries with the tested executable, and writes the download,
its checksum and the AUR files under `packaging/dist/arch`. The second build
uses a local copy of the future release download. Run `packaging/arch/test-publish`
to verify the publisher offline against a temporary Git repository. It checks
corruption, a first push, a duplicate retry and an older tag. No AUR account
or upload is needed.

## Release setup

The Arch workflow runs on pull requests and can also run manually. In its
disposable container it installs and removes the package. Run
`packaging/arch/smoke` with Xvfb, xdotool, xorg-xprop and xdg-desktop-portal-gtk,
or `packaging/arch/smoke-wayland` with Weston, to repeat the installed-player
checks. Both use a temporary home and synthetic video. The X11 test checks
that the portal attaches its file picker to Era. The Wayland test checks
the application ID and buffer submissions to catch stalls. Test sound, desktop file selection,
fullscreen, track switching, seeking, streaming and keyring persistence on
real Wayland and X11 desktops before announcing support.

The Release workflow checks the tag against the Cargo version. It uploads
the Arch package and checksum to the same release as the signed Windows
installer, signature and manifest. Keep the existing Windows signing setup.

Before publishing, confirm Era's distribution terms and replace
`LicenseRef-Unknown` in `PKGBUILD.in` with the project's declared license
and include any required license files. The checkout currently contains no
Era license. Photon has its own terms.

### Enable automatic AUR updates

1. Establish maintainership of `moonshift-era-bin` under the
   [AUR submission guidelines](https://wiki.archlinux.org/title/AUR_submission_guidelines).
   Check the name again before the first push. Add a dedicated SSH public key
   to the maintainer's AUR account.
2. Set the GitHub Actions secret `AUR_PRIVATE_KEY` to the matching private key.
   Set repository variables `AUR_USERNAME` and `AUR_EMAIL` for the public Git
   commit author, and `AUR_KNOWN_HOSTS` to a verified OpenSSH known_hosts
   entry for `aur.archlinux.org`.
3. Set the repository variable `AUR_ENABLED` to `true`. Until enabled, the
   Windows and Arch downloads work independently of AUR access.

For each new version the AUR job downloads the published package again,
checks it against the build checksum, and pushes the tested `PKGBUILD` and
`.SRCINFO` to the AUR. If the AUR is down, rerun only the failed job in
GitHub Actions once service returns. The job skips equal or newer versions.
Use a new version for changed binaries. Never replace an existing download
under the same tag, since its AUR checksum would no longer match.
