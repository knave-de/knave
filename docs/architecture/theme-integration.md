# Desktop theme integration

Knave UI owns the default colors, accessible variants, component geometry and
CSS cascade. Knave owns the chosen theme and session lifecycle. Application
styles describe layout and content. A theme change should reach native and
external controls even if the light/dark preference stays constant.

## Implementation and release order

1. **Shared primitives.** In knave-ui, separate row selection from selected
   text, placeholder text from disabled labels, and keyboard focus from the
   current page. Use individually filled sidebar rows with a tinted active
   background, 3 px accent on the left and a muted border only for keyboard
   focus. Keep the native ink, cyan and mint identity. Expose semantic roles
   and control dimensions as CSS properties. Check light and dark crossed
   with both contrast and chroma settings, including custom overrides.
2. **Native consumers.** Move Files and Settings to the same sidebar defaults.
   Preserve optional icons, search, pinning, drag targets, scrolling and
   keyboard traversal. Check Notepad, Welcome, Shell and Villain against the
   same UI revision. Keep compositor corner policy independent.
3. **Session.** Resolve the effective policy and named stylesheet on startup
   and after coalesced edits. Watch the selected CSS parent through the
   existing configuration watcher. Skip equivalent inputs and unchanged
   files. Reject malformed CSS before publication. Publish by same-directory
   rename, preserving unrelated files and locally edited output.
4. **Desktop preferences.** Resolve the portal accent through the same cascade.
   Test custom aliases, missing CSS, high contrast, monochrome, override
   priority and SettingChanged. Keep native file subscriptions until clients
   can subscribe to full theme changes, including CSS-only changes, recover
   after session restart and fall back outside Knave. A color-scheme signal
   alone cannot replace that subscription.
5. **External consumers.** Generate GTK 3/4, qt5ct/qt6ct, KDE and Qt Quick
   Controls resources. Check parser diagnostics and real widgets separately.
   Test libadwaita preferences and Kirigami color sets independently. Leave
   existing toolkit choices intact. Do not inject global CSS or force an
   application style. Icons, cursor, motion and terminal palettes are deferred.
6. **Verification.** Use isolated XDG directories. Exercise startup, atomic
   replacement, invalid CSS, switching themes and restoring defaults. Check
   text contrast, active plus focused rows, disabled controls, menu surfaces
   and inactive selection. Compare idle and edit-burst wakeups, CPU, RSS,
   threads, descriptors and processes against the unmodified build. Capture
   nested screenshots and an MP4 with the coordinated workspace binaries.

Publish the tested UI package first, then update dependent lockfiles together.
Until release use a local Cargo patch for coordinated builds. No configuration
schema change is required. Roll back consumers before the UI dependency and
restore the previous toolkit choice. Remove only unchanged generated files.

## Selecting generated themes

The session writes under `$XDG_DATA_HOME` (normally `~/.local/share`).
The source remains `knave/themes/<name>/{light,dark}.css`. Generated output
is separate and selecting a profile does not change other desktop settings.

| Consumer | Output under the data directory | Activation |
| --- | --- | --- |
| GTK 3 and 4 | `themes/Knave/gtk-{3,4}.0/gtk.css` | Select the Knave GTK theme in the toolkit settings. |
| Qt Widgets | `qt5ct/colors/Knave.conf`, `qt6ct/colors/Knave.conf` | Choose the matching palette in qt5ct or qt6ct when using its platform plugin. |
| KDE | `color-schemes/Knave.colors` | Select Knave in a KColorScheme consumer. |
| Qt Quick Controls | `knave/generated/qtquickcontrols2.conf` | Set `QT_QUICK_CONTROLS_CONF` to the absolute file path before starting the app. |

Applications can override their style and may need a restart to read a new
file. Libadwaita receives appearance preferences through the portal. The
session leaves modified outputs in place. To resume generation for one file,
move the edited file aside and restart the session.

## Coordinated development build

With sibling checkouts of Knave UI, Files and Settings, create an external
Cargo config containing the following entries. Substitute the absolute
checkout directory for `/work`.

```toml
[patch.crates-io]
knave-ui = { path = "/work/knave-ui/crates/knave-ui" }
knave-renderer = { path = "/work/knave-ui/crates/knave-renderer" }
knave-app = { path = "/work/knave-ui/crates/knave-app" }
```

Use `cargo build --config /work/coordinated.toml` and
`cargo test --config /work/coordinated.toml` in the dependent checkouts.
Local patches remove registry checksums from the working lockfiles. Restore
the registry resolution with `cargo metadata --format-version 1` before
committing. Files and Settings need the new UI sidebar constructors before
they can build with a registry-only lockfile.
