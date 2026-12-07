mod assets;
mod config;
mod font;
mod runtime;
mod services;
mod svg;
mod ui;
mod wayland;

fn main() {
    config::ensure_defaults(); // crea ~/.config/revelation/ la primera vez
    wayland::run();
}
