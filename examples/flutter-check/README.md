# Flutter/Dart check → Problems → Files

This intentionally broken, dependency-free package uses the Dart analyzer bundled with Flutter. No device, agent, or extra Perihelion service is needed.

1. Copy this directory into a fresh project and open that project in Perihelion. For an existing Flutter app, put the example `scripts.check` in its root `perihelion.json` instead. Make sure `dart` is on the login shell's PATH.
2. Open a thread and review the project script before allowing it. Click **Run check** above the composer.
3. The check fails with one problem: **Undefined name 'missingName'**, at **lib/main.dart:2:9**. Click the row to open that worktree's Files editor at the identifier.
4. Change `missingName` to `'hello'`, save, then click **Run the check again**. The check passes and the old problem disappears.

If the project already runs `flutter analyze --no-pub`, its ordinary, uncolored diagnostic lines also work. No script is added automatically. Locations are resolved from the thread's checkout root. Keep checks that print relative paths in that directory or use Dart's machine output (which includes absolute paths). Unknown formats, diagnostics outside the checkout and malformed records aren't links. Problems are drawn from the same bounded output tail as the check card; the exit status and **Send to agent** behavior are unchanged.

## Test this workflow

The desktop integration test clicks the trust prompt, runs the check, clicks the problem, inserts a fix at the caret, saves and reruns. CI uses a shell fixture with the analyzer's record shape, so it doesn't need an SDK. To use the real fixture command on a development machine with Dart installed:

```sh
PERIHELION_TEST_REAL_DART=1 cargo test --locked -p perihelion-desktop --lib check_problem_opens
```
