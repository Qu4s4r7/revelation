# Building revelation

`revelation` is built with Cargo and targets Wayland compositors supporting `wlr-layer-shell` (such as Hyprland).

## Dependencies

- Rust toolchain (`rustc` and `cargo`)
- Wayland client libraries and `wlr-layer-shell` support in your compositor
- Runtime utilities referenced by your Lua configuration/modules (as applicable to your setup)

## Build

```bash
cargo build --release