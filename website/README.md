# Tempa website

This static site has no build step, analytics, or network calls to agents. The previews simulate ACP handoff, diff review and a symbol-linked note in the page. The panels are illustrative, not screenshots of the native app.

```sh
python3 -m http.server --directory website 8080
```

## Design and source notes

- The prior page separated the stack artwork and product demo. This version uses the workspace as the hero, surrounded by original beveled violet rails. Handoff changes the active agent and context; review reveals feedback on the same file.
- The feature progression borrows the concrete workflow sequence of [Linear](https://linear.app/) and [Zed](https://zed.dev/ai); [Raycast](https://www.raycast.com/) informed the physical treatment of integration marks. The illustrations and icon forms are original, not third-party brand assets.
- Agent coverage is sourced from [Tempa’s ACP presets](../crates/tempa-acp/src/launch.rs). Claude Code and Codex presets require vendor CLIs and an ACP adapter; the source notes that adapter package names and flags are unverified. No partner or marketplace claims are made.
- Feature status follows the [CHANGELOG](../CHANGELOG.md), distinguishing available source from unreleased develop work. The two exploratory roadmap ideas are from the previous public roadmap, with no delivery dates or promises. Do not add planned items without a source.
- Space Grotesk’s local Latin WOFF2 uses the [included OFL 1.1](assets/space-grotesk-OFL.txt). The native Tempa logo and favicon are unchanged.

## Interaction checks

Exercise phase switching via button or keyboard, the integration filters, the memory demo and both clipboard paths. Check narrow touch layouts, readable no-JavaScript mode, and `prefers-reduced-motion`. The hero’s motion is brief on load; the branch paths trace once on entry. Demo phase changes use a short highlight and nothing loops.
