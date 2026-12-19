# Tempa website

A static page without a build step, analytics, external fonts, or agent calls.

```sh
python3 -m http.server --directory website 8080
```

## Visual direction and provenance

The hero shows the native macOS app, not a generated illustration or HTML mock. The camera frames are responsive crops of one real capture from an isolated profile, a synthetic Orbit Notes repository, and a seeded offline handoff fixture. The worktree in the capture is a real Git worktree of the synthetic project. The review chapter uses Tempa’s actual changed-file summary next to an exact Git diff excerpt; it does not depict the native Review pane or a live agent run. Only the app window was captured. No personal project was used.

The narrative uses the [And–But–Therefore framework](https://abtframework.com/books-abt/): agents are useful, but switching tools can scatter the conversation, so Tempa keeps the thread, worktree, and review together. [Nova](https://nova.app/) informed the authentic app-first frame. [GitButler Desktop](https://gitbutler.com/client) informed the plainspoken feature story and warm editorial surface. [Osmo](https://www.osmo.supply/) informed demos that demonstrate the product, not ornamental movement. No third-party imagery or layouts were copied.

Presets, workspace features, and feature status follow the [ACP launch definitions](../crates/tempa-acp/src/launch.rs), [README](../README.md), and [changelog](../CHANGELOG.md). The [ACP Registry UI](../crates/tempa-desktop/src/settings_view/registry.rs) and [browser pane](../crates/tempa-desktop/src/workspace/browser.rs) are on develop, not dated releases. Space Grotesk is [OFL 1.1](assets/space-grotesk-OFL.txt).

## Check

Exercise the clickable walkthrough, arrow-key focus, replay/pause, deep links, filters, and clipboard fallback. Reduced motion hides replay and preserves manual control; no JavaScript leaves all three captures and the setup instructions readable.
