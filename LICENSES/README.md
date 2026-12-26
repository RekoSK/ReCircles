# Third-party notices for ReCircles

[Cargo.txt](Cargo.txt) indexes the direct and transitive Rust packages for x86-64 and AArch64 GNU/Linux. Each entry gives the version, upstream license expression, and references to the full notices below the index. The inventory includes build dependencies and optional features.

The [Rust standard library notices](Rust-standard-library.html) come from the [toolchain used for this snapshot](Rust-version.txt). The MIT notice for [ReLib 2.1.0 at commit `07c375a4bc5d4c85bdf213d8a3c4f91196887d7c`](https://github.com/RekoSK/ReLib/commit/07c375a4bc5d4c85bdf213d8a3c4f91196887d7c) included in the executable is indexed under `reko-lib` in Cargo.txt.

## Native libraries

ReCircles uses the system’s shared libraries for its Linux interface. GTK 3 and GDK, GLib (including GIO and GObject), ATK, and GdkPixbuf use LGPL-2.1-or-later. Pango permits LGPL-2.0-or-later. Cairo permits LGPL-2.1-only or MPL-1.1. The included LGPL version 2.1 covers these uses. The Wayland client library uses the MIT license. [GTK licensing](https://docs.gtk.org/gtk3/) · [GdkPixbuf license](https://github.com/GNOME/gdk-pixbuf/blob/2.44.8/README.md#license) · [LGPL version 2.1](LGPL-2.1.txt) · [Wayland notice](Wayland-MIT.txt)

The native GTK Layer Shell library uses LGPL-3.0-or-later and includes MIT-licensed code. Its Rust bindings use MIT. Users may replace the LGPL libraries with compatible modified versions and reverse engineer the application to debug those modifications. [LGPL version 3](LGPL-3.0.txt) · [Native MIT notice](gtk-layer-shell-MIT.txt) · [Rust bindings MIT notice](gtk-layer-shell-gir-MIT.txt)

GNU/Linux builds also use glibc and the GCC runtime supplied by the operating system. glibc uses the LGPL and the GCC runtime carries the GCC Runtime Library Exception. [GCC Runtime Library Exception](GCC-exception-3.1.txt)

## Preparing a release

Ship the top-level LICENSE and this entire LICENSES directory with each binary. When offering a binary for download, offer its complete corresponding source alongside it at no additional charge. Include the application sources and assets, Cargo.lock, the non-system dependency sources, and the scripts and patches needed to build and install that version. [GPL version 3, sections 1 and 6(d)](https://spdx.org/licenses/GPL-3.0-only.html)

Cargo.toml and Cargo.lock pin `reko-lib` 2.1.0 directly to [ReLib commit `07c375a4bc5d4c85bdf213d8a3c4f91196887d7c`](https://github.com/RekoSK/ReLib/commit/07c375a4bc5d4c85bdf213d8a3c4f91196887d7c), so Cargo fetches the exact revision from GitHub without a local sibling checkout. For an offline or self-contained source distribution, include the corresponding source for that ReLib revision along with the other non-system Cargo dependencies, and check that it builds independently with `cargo build --release --locked`.

Refresh the Rust notices with the release toolchain using [update-notices.py at that ReLib commit](https://github.com/RekoSK/ReLib/blob/07c375a4bc5d4c85bdf213d8a3c4f91196887d7c/tools/update-notices.py) (run `python3 /path/to/update-notices.py .` from this project). Review new dependencies for embedded notices. If the package bundles shared libraries or links them statically, include the notices and corresponding source or relinking materials required for that build.

[Download the sources and rebuild the release packages](SOURCE.md).
