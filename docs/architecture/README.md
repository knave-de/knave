# Architecture documentation

Knave is the umbrella owner for the desktop-wide architecture, configuration,
package versions, build, and change-impact policy.

- [Component boundaries](component-boundaries.md)
- [Configuration](configuration.md)
- [Session lifecycle](session.md)
- [Package versions](versioning.md)
- [CLI contract](cli.md)
- [Build and packaging](build-and-packaging.md)
- [ADR 0010: isolated development bundles](decisions/0010-isolated-development-bundles.md)
- [Performance and resource usage](performance.md)
- [Change impact](change-impact.md)
- [ADR 0001: environment boundaries](decisions/0001-knave-environment-boundaries.md)

These documents describe the Rust/Cargo-first environment. Knave is an
independent desktop environment; host desktop integration is out of scope.
The supported shell path is the Rust/wgpu implementation, and public control
commands belong to Knave's `knave` contract.

- [ADR 0004: Overview service lifecycle](decisions/0004-overview-service-lifecycle.md)

- [Window appearance contract](window-appearance.md)
- [ADR 0005: Window appearance](decisions/0005-window-appearance.md)

- [ADR 0006: Desktop portals](decisions/0006-desktop-portals.md)

- [ADR 0012: notifications and retained history](decisions/0012-notifications.md)

- [ADR 0013: window dragging](decisions/0013-window-dragging.md)

- [ADR 0015: native Polkit agent](decisions/0015-native-polkit-agent.md)
- [ADR 0016: XWayland environment for startup commands](decisions/0016-startup-xwayland-environment.md)

- [ADR 0017: single executable and private internal IPC](decisions/0017-single-executable.md)
- [ADR 0021: two direct DRM outputs](decisions/0021-direct-drm-two-outputs.md)
