# Settings UX: comparison and decision

Baseline: `d203f9c` on develop. This compares user-facing surfaces, not whole-product parity.

| Pattern from primary sources | What Perihelion already has | Decision |
| --- | --- | --- |
| [VS Code reduced-motion setting](https://code.visualstudio.com/updates/v1_66#_reduce-motion-mode) and [JetBrains on OS vs. IDE animations](https://support.jetbrains.com/hc/en-us/articles/40251244691474-Disable-UI-animations-IDE-Registry-keys-and-OS-reduce-motion-settings) | The macOS listener updates GPUI from System Settings, but the app has no local motion choice. | Implement **Follow system** (default) or **Always reduce** under Appearance. Avoid a force-animation mode that overrides the user's accessibility choice. |
| [VS Code Settings search](https://code.visualstudio.com/docs/configure/settings): `@modified` filters changed settings. | Cross-section search indexes public labels and synonyms, not customer values. No list of changed preferences. | Candidate: a **Changed from defaults** review of supported safe settings. Do not index credentials or commands when comparing or searching. |
| [JetBrains selective settings export/import](https://www.jetbrains.com/help/idea/sharing-your-ide-settings.html), [Warp settings file](https://docs.warp.dev/terminal/settings/) | Theme presets, shortcuts, and local persistence exist. No selective portable app preferences UI. | Candidate: explicitly export just appearance and keybindings, preview differences before import. Never include providers, secrets, permission rules, MCP or executable overrides. No cloud sync required. |

Existing features not new proposals: global/project defaults for new sessions, local diagnostic retention and export, notification filters, and rebindable shortcuts. The local motion setting is device-local, not a project override. The other comparison rows are proposals, not implementations.
