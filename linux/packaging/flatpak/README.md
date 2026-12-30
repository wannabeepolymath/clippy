# Local Flatpak

Use a native x86_64 or aarch64 Linux machine with Flatpak, flatpak-builder
and recent stable Cargo. Have these components installed for that architecture
before building (GNOME 50 uses the Freedesktop 25.08 SDK extensions).

- `org.gnome.Platform//50`
- `org.gnome.Sdk//50`
- `org.freedesktop.Sdk.Extension.rust-stable//25.08` (current stable)

From the checkout root, run `linux/packaging/flatpak/build`. Only the initial
`cargo vendor --locked` step may need network access. For a fully cached
build, set `CARGO_NET_OFFLINE=true` when invoking the script. The builder
uses only the staged sources and frozen Cargo dependencies. It checks the
files and runs `clippy --version` against the runtime with display access
disabled. The unsigned bundle lands in
`target/packages/clippy-clipboard-<version>-<arch>.flatpak`.
Nothing is installed or published. The bundle needs the runtime separately.
Run `linux/packaging/flatpak/test` for fixture checks without Flatpak or Cargo.

## Desktop behavior

- Both Wayland and X11 sockets are available. Clippy needs Wayland data-control
  or X11 with XFixes. Even on Wayland, XWayland can provide recording and
  password-manager hints. X11 access also allows observing other X clients
  and sending them input. Clipboard privacy hints can be lost during bridging.
- The only extra D-Bus permission is for the KDE StatusNotifierWatcher.
  Some panels may ignore the tray icon or its sandbox-local theme path.
  Global shortcuts and automatic paste depend on desktop protocols and
  portal support or consent. For a manual shortcut, bind
  `flatpak run io.github.wannabeepolymath.Clippy toggle`.
- **Launch at login** shows manual startup instructions. To start hidden, add
  `flatpak run io.github.wannabeepolymath.Clippy --background` in the desktop’s
  startup settings. The popup uses a regular window without GTK layer-shell.
- History and preferences are separate under
  `~/.var/app/io.github.wannabeepolymath.Clippy/`. The app has no network
  or general host file access. Copied file paths may be inaccessible.
  Quit any native Clippy first because it uses the same D-Bus application ID.
