# Clippy for Linux

Clippy keeps a searchable clipboard history on your computer. Open the popup,
type to filter, then press Enter to copy a clip or Alt+Enter to request a paste.

## Desktop support

- Sway supports recording and automatic paste. Other wlroots compositors need
  data-control for native recording and the virtual keyboard protocol for paste.
- KDE Plasma on Wayland supports recording and automatic paste with keyboard access.
- GNOME on Wayland needs XWayland to record and keyboard access to paste automatically.
- X11 needs XFixes for recording and XTEST for automatic paste.

On GNOME and KDE, enable keyboard access under Preferences → Paste. In GNOME’s
Remote Desktop dialog, turn on Allow Remote Interaction and share. On KDE, choose
Share when asked for remote control. Clippy uses this permission only for paste
shortcuts. Without permission, paste the copied clip yourself with Ctrl+V.
Release modifier keys within half a second or Clippy skips the shortcut.
On Wayland, Clippy cannot detect a modifier you press after the popup closes.

When X11 is available, Clippy checks for the KDE password-manager hint even
if the desktop removes it when forwarding a copy. Clippy keeps fingerprints
of private plain text, HTML, RTF and format names in memory while the owner
holds the selection and for up to 60 seconds afterwards (16 previous
selections). It skips matching plain text and identical HTML or RTF, even
when the plain text changes. Copies without readable plain text are skipped
if they share a private format. If a private transfer fails, Clippy may
also skip unrelated copies.

With XWayland, Clippy waits 250 ms for the privacy check to start. A copy
replaced during this wait may be missed. X11 and Wayland events have no
guaranteed order, so a late hint can still let private text reach history.
If X11 disconnects, the same 60-second limit starts for the current owner.
Clippy keeps checking recent fingerprints against Wayland copies and retries
the connection on later copies, at most once every five seconds.

## App filters and image search

In Preferences → Privacy, enter executable names such as `firefox` for native
X11. Names are case-sensitive. The clipboard owner can be a helper or a
clipboard manager. Identification needs local XRes 1.2 and access to the
owner’s executable. Unknown owners are recorded unless **Record only listed
apps** is on. This option blocks all recording on Wayland and in Flatpak.

On desktops with the wlroots foreign toplevel protocol, exclusions can also
match the focused Wayland app ID. A background app can make a copy while
another window has focus. Pause recording for sensitive content.

To search image text offline, install Tesseract and language data for the
languages you use. Restart Clippy after adding languages. It uses up to two
preferred supported languages plus English when available. The Flatpak
includes English, French, German, Hindi and Spanish.

Clippy recognizes PNG, JPEG, TIFF, BMP, WebP and HEIC when the corresponding
GdkPixbuf loaders are installed. On Debian 13, install `webp-pixbuf-loader`
and `heif-gdk-pixbuf` for WebP and HEIC. Images above 16 MiB or 24 megapixels
are skipped. Clippy preserves the copied bytes and never opens a file path
for OCR. Press Ctrl+Shift+C on a recognized image to copy just its text.

## Build and install

Use a current stable Rust toolchain, a C compiler, pkg-config and development
files for GTK 4.12 or later, gtk4-layer-shell and libxkbcommon. From the repository
root, run the following commands to install for your account.

If gtk4-layer-shell is unavailable, add `--no-default-features` to the build
command. On wlroots compositors such as sway, the popup then opens as a normal
window instead of an overlay.

```sh
cargo build --release -p clippy
prefix="$HOME/.local"
id=io.github.wannabeepolymath.Clippy
install -Dm755 target/release/clippy "$prefix/bin/clippy"
install -Dm644 "linux/assets/$id.desktop" "$prefix/share/applications/$id.desktop"
install -Dm644 "linux/assets/$id.metainfo.xml" "$prefix/share/metainfo/$id.metainfo.xml"
for size in 32 64 128 256 512; do
    icon="hicolor/${size}x${size}/apps/$id.png"
    install -Dm644 "linux/assets/$icon" "$prefix/share/icons/$icon"
done
```

Include `$HOME/.local/bin` in your desktop session’s `PATH`. Launch Clippy from
the applications menu or run `clippy` to open history, including on first launch.
Recording continues when you close the popup. **Launch at login** runs
`clippy --background` to start hidden and leaves an existing popup alone.
Run `clippy quit` to stop recording and exit.

## Packages

With Docker running, run these commands from the repository root. The packages
are named `clippy-clipboard` because Fedora uses `clippy` for the Rust linter.

```sh
linux/packaging/build deb
linux/packaging/verify deb debian:13
linux/packaging/verify deb ubuntu:26.04
linux/packaging/verify deb ubuntu:26.10
linux/packaging/build noble
linux/packaging/verify noble ubuntu:24.04
linux/packaging/build rpm
linux/packaging/verify rpm fedora:45
linux/packaging/build arch
linux/packaging/verify arch archlinux:latest
```

The Debian, Ubuntu and Fedora builds use Docker’s native architecture. Run the
same commands on an x86_64 machine for x86_64 packages. Arch’s official image
is x86_64 only, so Docker needs amd64 emulation on ARM.

Use the `~ubuntu24.04.1` package on Ubuntu 24.04 (Noble). Its archive lacks
GTK 4 layer-shell, so this build opens history in a normal window on wlroots
desktops. Use the standard Debian package on Debian 13 and Ubuntu 26.04 or 26.10.

Packages in `target/packages/` install `/usr/bin/clippy`, the desktop entry,
AppStream metadata and five icons under `/usr/share/{applications,metainfo,icons/hicolor}`,
and the licence under `/usr/share/doc/clippy-clipboard/` (Debian and Ubuntu)
or `/usr/share/licenses/clippy-clipboard/` (Fedora and Arch).

## Keyboard shortcut

On GNOME and KDE Plasma, turn on **Global shortcut** in Preferences → General.
Clippy suggests **Shift+Super+V**. GNOME needs Clippy’s application menu entry
installed and `clippy` on your desktop session’s `PATH`. When GNOME asks you
to confirm the shortcut, choose **Add**. KDE may open System Settings so you
can change the shortcut.

On other desktops, or if the switch is missing, bind `clippy toggle` to an
unused shortcut. It starts Clippy if needed.

- [GNOME](https://help.gnome.org/gnome-help/keyboard-shortcuts-set) — Settings → Keyboard → View and Customize Shortcuts → Custom Shortcuts. Add the command and choose a key combination.
- [KDE Plasma](https://discuss.kde.org/t/personalized-keyboard-shortcuts-gone-after-update-to-plasma-6-how-to-put-them-back/13126) — System Settings → Shortcuts → Add New → Command or Script. Enter the command, assign the shortcut and apply.
- [Sway](https://github.com/swaywm/sway/blob/master/sway/sway.5.scd) — Add `bindsym Mod4+Shift+v exec clippy toggle` to `~/.config/sway/config` and reload Sway.
- [Hyprland](https://wiki.hypr.land/configuring/core/dispatchers/) — In the Lua configuration, add `hl.bind("SUPER + SHIFT + V", hl.dsp.exec_cmd("clippy toggle"))`. For hyprlang configurations, use `bind = SUPER SHIFT, V, exec, clippy toggle`.

## Files

Settings live in `$XDG_CONFIG_HOME/clippy/config.toml` (default
`~/.config/clippy/config.toml`). History lives in `$XDG_DATA_HOME/clippy/history.sqlite`
(default `~/.local/share/clippy/history.sqlite`).

## Tests

From the repository root with Docker running, run each command separately.
The first invocation builds the development image if needed.

```sh
linux/dev/run cargo test -p clippy-core
linux/dev/run linux/dev/headless wayland cargo test -p clippy -- --test-threads=1
linux/dev/run linux/dev/headless x11 cargo test -p clippy -- --test-threads=1
linux/dev/run linux/dev/widget-tests
```

To exercise the installed packages, start with the local
`clippy-linux-desktops-portal` image and an empty screenshot directory.
Run one job at a time in disposable containers. The test removes the package
at the end. It never needs the host display, session bus, home or clipboard.

```sh
out=$(mktemp -d)
linux/packaging/build deb
docker build -t clippy-installed-deb --target deb -f linux/dev/Dockerfile.installed target/packages
linux/packaging/build noble
docker build -t clippy-installed-noble --target noble -f linux/dev/Dockerfile.installed target/packages
check_installed() {
    docker run --rm --init --network none -v "$PWD/linux/dev:/test:ro" -v "$out:/out" \
        "clippy-installed-$1" /test/installed-test "$2"
}
check_installed deb gnome
check_installed deb kde
check_installed deb x11
check_installed noble sway
```

Inspect the PNGs in `$out` for panel icons, popup placement and scaling.
The tray checks invoke the registered D-Bus menu. X11 uses Openbox with an
explicit shortcut. Sway tests the regular window shipped for Ubuntu 24.04.
