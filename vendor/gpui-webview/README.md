# gpui-webview 0.13.0, patched

A copy of `crates/webview` of [GPUI Kit](https://github.com/longbridge/gpui-component) at revision
`67b36e114e8c0a9b84f30719ade0d307207598a5` (Apache-2.0, see `LICENSE-APACHE`), used through
`[patch]` in the workspace's `Cargo.toml`.

## What differs

For the window zoom of `vendor/gpui-pre-macos`: `set_geometry` places the native view in points,
and clicks forwarded from the page are given in GPUI's pixels.
