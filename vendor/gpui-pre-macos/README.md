# gpui-pre-macos 0.3.16, patched

A copy of the macOS platform layer of [GPUI](https://github.com/zed-industries/zed) as published
in `gpui-pre-macos` 0.3.16 (Apache-2.0, see `LICENSE-APACHE`), used through `[patch.crates-io]` in
the workspace's `Cargo.toml`.

## Why

GPUI has no way to zoom a whole window: `rem` sizes scale, pixel sizes do not.

## What differs

- `src/zoom.rs` (new): `set_content_zoom` and the conversions.
- `src/platform.rs`: the Services menu is the submenu, not the item that holds it.
- `src/window.rs`: the viewport, scale factor, mouse position, events, native view hit tests and
  input method rectangles go through them.
