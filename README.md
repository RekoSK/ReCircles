# ReCircles

ReCircles is a native Rust launcher for Wayland. Run `recircles` to open a translucent ring around the pointer. Click a sector to open Files, Applications, the Window Switcher, Wi-Fi, Bluetooth, Clipboard, or Settings. [Visit website for more information.](https://recircles.rekosk.dev)

## Install

Download the [v1.1.0 release](https://github.com/RekoSK/ReCircles/releases/tag/v1.1.0) for the amd64 Debian package or x86-64 tarball. Use a Wayland compositor with layer-shell support.

Run `recircles --run clipboard` to open clipboard history directly. The menu uses `cliphist` and `wl-clipboard`; start `wl-paste --watch cliphist store` once per Wayland session if you don't already have a watcher. Press **F1** in the ring for keyboard shortcuts.

## Build and run

Install Rust 1.89 or later, Cargo, pkg-config, and the development files for GTK 3, gtk-layer-shell 0.6 or later, and libwayland-client. On Arch Linux, the native packages are `gtk3`, `gtk-layer-shell`, `wayland`, and `pkgconf`.

```sh
cargo install --locked --path .
recircles
```

Cargo installs to `~/.cargo/bin` by default. You can also run the project directly with `cargo run --release --locked`. To assign a shortcut, bind the installed command in your compositor.

## Documentation

See the [Linux setup guide](https://docs.rekosk.dev/recircles/getting-started/linux) to get started and the [ReCircles docs](https://docs.rekosk.dev/recircles) for themes, custom menus, and configuration. For the Windows version, visit [ReCircles for Windows](https://github.com/RekoSK/ReCircles-windows).

## License

ReCircles is licensed under the [GNU General Public License, version 3.0 only](LICENSE).

Copyright © 2026 Andrej "Reko" Revák.

Third-party license texts and copyright notices are included in [LICENSES](LICENSES/README.md).
