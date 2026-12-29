# ReCircles

ReCircles is a native Rust launcher for Wayland. Run `recircles` to open a translucent ring around the pointer. Click a sector to open Files, Applications, Alt-Tab, Wi-Fi, or Bluetooth. [Visit website for more information.](https://recircles.rekosk.dev)

## Install

Download the package for your system from [v2.3.1](https://github.com/RekoSK/ReCircles/releases/tag/v2.3.1). These builds are for x86-64 Linux on Wayland with layer-shell support.

On Debian 13, run `sudo apt install ./linux-amd64.deb`.

You can also extract `linux-x86_64.tar.gz` and run `./recircles`. The archive uses your system’s GTK 3, gtk-layer-shell, Wayland and glibc 2.39 or newer.

Run `recircles` to open the ring. With [JANODI](https://github.com/RekoSK/JANODI) running, use `recircles --run notifications` to open your notification history. See [example.json](example.json) for custom circle menus.

## Build and run

Install Rust 1.89 or later, Cargo, pkg-config, and the development files for GTK 3, gtk-layer-shell 0.6 or later, and libwayland-client. On Arch Linux, the native packages are `gtk3`, `gtk-layer-shell`, `wayland`, and `pkgconf`.

```sh
cargo install --locked --path .
recircles
```

Cargo installs to `~/.cargo/bin` by default. You can also run the project directly with `cargo run --release --locked`. To assign a shortcut, bind the installed command in your compositor.

In the Files menu, **Ctrl+Alt+C** copies the full path of the folder you are browsing to the clipboard. **Ctrl+Alt+V** replaces the search with the absolute path on the clipboard, so you can jump to a folder or find a file. Path copying uses `wl-copy` from `wl-clipboard`.

## Documentation

The [ReCircles documentation](https://docs.rekosk.dev/rekosystem/recircles) explains how to configure the app and create your own themes and menus.

## License

ReCircles is licensed under the [GNU General Public License, version 3.0 only](LICENSE).

Copyright © 2026 Andrej "Reko" Revák.

Third-party licenses and binary release instructions are in [LICENSES](LICENSES/README.md).
