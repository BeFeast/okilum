# New draft while Okilum is quit on macOS

The app registers the configured global shortcut with Carbon. Its
registration ends with the process, so macOS has no recipient for the next
key press after Quit. Build 42701 opened a draft from Finder and TextEdit
while running. After Quit, the same key from Finder produced no Okilum
process or draft.

Use a signed, bundled per-user LaunchAgent registered with `SMAppService`
when the user enables the shortcut. Follow the existing macOS Sync helper's
bundle and uninstall patterns, with a separate service identifier and
lifecycle. The agent owns the Carbon registration both with the UI open and
after Quit. Keep the app's existing registration as the running-only fallback
when the service is unavailable or awaiting approval. Release the old
registration before transferring ownership and show the effective mode in
Settings.

The agent reads the existing shortcut preference and reloads it when it
changes. On a key press, invoke the containing bundle's executable with
`--new-draft` so the existing single-instance route forwards to the running UI.
Use LaunchServices to start the bundle with that argument when it is closed.
Verify that both paths activate the draft window and create exactly one draft.
Disable and uninstall unregister the service
before deleting its preference or bundle. A rejected shortcut change keeps
the previous registration. No Accessibility permission is required for the
Carbon path.

Acceptance on the installed signed app covers a shortcut from Finder with
Okilum running, after Quit, and after login. Repeat with a changed combination,
service approval pending, shortcut disabled, and after uninstall.
