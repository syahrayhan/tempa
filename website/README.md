# Tempa landing page

A static page (plain HTML, CSS and JavaScript, no build step) that
`.github/workflows/pages.yml` deploys to GitHub Pages whenever `website/`
changes on `develop`.

Preview it locally with any static server, for example:

```bash
python3 -m http.server -d website 8080
```

Colors and theme presets mirror `crates/tempa-desktop/src/theme.rs`; the logo is
a resized copy of `crates/tempa-desktop/assets/logo.png`.
