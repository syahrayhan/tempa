# Tempa website

A static GitHub Pages site. Serve `website/` directly; there are no dependencies, build step, analytics, external fonts, or agent calls.

```sh
python3 -m http.server --directory website 8080
```

The Pages workflow deploys this directory after changes reach `develop`. The primary CTA opens the source-build instructions, not a guessed installer URL. Keep platform requirements and product claims in sync with the [project README](../README.md).

## Design and content

The home page follows one example: fixing a notes app that reports a save before a disk write completes. The four steps demonstrate an agent handoff, an isolated Git worktree, a review comment, and a symbol-anchored project note. Controls manipulate examples in the page only. The guide distinguishes local workspace storage from network behavior of agents and providers.

Research decisions:
- [Linear](https://linear.app/) shows a concrete project in the interface before expanding into capabilities. Tempa follows a single bug rather than presenting an unrelated feature carousel.
- [Zed's AI workflow](https://zed.dev/ai) separates delegation and human review. The Tempa example lets the visitor use a different control in each phase and see the result.
- [Raycast](https://www.raycast.com/) demonstrates a keyboard-first product with recognizable objects and sample interactions. Here the `/` step finder navigates the actual walkthrough rather than pretending to run agent commands.
- [Cursor](https://cursor.com/) makes the entry action prominent and separates the agent's work from the developer's decisions. Tempa's first action leads to setup; the adjacent link lets someone evaluate the workflow first.

The three floating glass layers are an original, local SVG, not third-party brand art. The etched traces and warm core represent one thread passing through layers. System type, opaque reading surfaces and solid border fallbacks keep the text independent of compositing effects.

## Interaction checks

- Resize from 320 px to wide desktop: keep navigation, the setup commands and all four steps reachable.
- Use the step links with JavaScript disabled. All four examples and the build instructions should remain readable.
- With JavaScript, use arrow keys, Home and End on the tabs. Use `/` or **Find a step**, filter, select, and close with Escape.
- Try each example's action and reset, and switch the preview theme. No data leaves the page.
- Test the source command copy on a secure origin and with clipboard access unavailable. The fallback selects the complete commands.
- Enable reduced motion: changing steps should not animate.
