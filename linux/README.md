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
