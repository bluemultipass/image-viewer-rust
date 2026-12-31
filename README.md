# Local Image Viewer

A fast gallery for folders with hundreds or thousands of images and videos. This is a native
Rust version of the Electron app `image-viewer-electron`, for Ubuntu 22.04 and 24.04.

## Install

One package works on both Ubuntu versions:

```sh
sudo apt install ./image-viewer-rust_*_amd64.deb
```

Then open **Local Image Viewer** from your apps, or run `image-viewer-rust ~/Pictures`.

## Use

| Where | Key or action | Does |
|---|---|---|
| Gallery | Click | Open full window |
| Gallery | Page Up/Down, Home, End | Scroll |
| Viewer | Left/Right | Previous or next |
| Viewer | F or F11 | Full screen |
| Viewer | Space, M | Pause or mute a video |
| Viewer | Esc | Close |
| Both | Right-click | Copy image or path, open in another app |

The gallery shows GIFs first, then videos, then images. It reads JPEG, PNG, GIF, WebP, AVIF,
BMP, TIFF, ICO, SVG and MP4.

## Why it is fast

- Only the cards on screen are drawn.
- Thumbnails are made as they come into view, on every CPU core.
- Memory use stays level, because thumbnails far from the screen are dropped.

## Optional thumbnail cache

Nothing is saved to disk by default. For very large images or slow drives, start the app with
`image-viewer-rust --cache`. It then:

- saves thumbnails in `~/.cache/image-viewer-rust`, so folders open faster the next time
- prepares the rest of the folder in the background, on about half the CPU cores
- shows a **Clear cache** button at the bottom of the sidebar

The cache is limited to 1 GB. The oldest thumbnails are removed when the app starts with `--cache`.

## Libraries

Image decoders are compiled in, so nothing depends on the system's image libraries. Video uses
`libmpv`, which the package installs. Without it, images still work. Video stills are made in a
separate process, so a damaged video can't close the app.

## Known limits

- Embedded colour profiles are ignored, so wide-gamut photos can look slightly muted.
- The gallery doesn't notice new files by itself. Press **Load Folder** to refresh.

## Build

```sh
sudo apt install build-essential cmake nasm libmpv1   # libmpv2 on 24.04
cargo run --release -- ~/Pictures
cargo test
cargo install cargo-deb && cargo deb   # needs Ubuntu 22.04 to make a package for both versions
```

To publish a version, create a release on GitHub with a new tag such as `v0.1.0`. The `.deb` is
attached to it once the build and install tests pass.
