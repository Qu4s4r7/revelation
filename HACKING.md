# Hacking on revelation

This document covers project structure and conventions for working on `revelation`.

## Project layout

- `src/wayland.rs` — Wayland connection, `wlr-layer-shell` surfaces, popups, input handling, and event loop.
- `src/runtime.rs` — Lua runtime (`mlua`), state snapshots, and window/menu requests.
- `src/config.rs` — Configuration loading and live reload watcher.
- `src/ui/` — Layout measurement, component tree, and `tiny-skia` rendering.
- `src/services/` — System services (battery, network, Bluetooth, brightness, volume, datetime, notifications).
- Lua modules (e.g., `modules/`) — UI definitions, widgets, and popups.

## Development workflow

- Keep Wayland/compositor event handling responsive and avoid blocking the main event loop.
- Run `cargo check` / `cargo clippy` before committing changes.