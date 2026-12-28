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
- Thumbnails are made on every CPU core, starting with what is on screen. The rest of the folder
  is prepared in the background.
- Thumbnails are saved in `~/.cache/image-viewer-rust`, up to 2 GB. It is safe to delete.
- Memory use stays level, because thumbnails far from the screen are dropped.

Image decoders are compiled in, so nothing depends on the system's image libraries. Video uses
`libmpv`, which the package installs. Without it, images still work.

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

Pushing a tag such as `v0.1.0` publishes a release with the `.deb` attached.
