# Kite

A lightweight, cross-platform Rust + Rune desktop voice, text, and ink agent (**Annotate-to-Act** + **Guide** + **Background** + **Drive**), built first-class for Omarchy/Hyprland.

Inspired by OpenAI Skydive, [Freefall](https://github.com/walidboulanouar/freefall), [Nanodive](https://github.com/Nanodiveapp/nanodive), [Parachute](https://github.com/yiss/parachute), and [Anomaly Hex Annotate](https://github.com/anomalyco/hex).

See [PILLARS.md](PILLARS.md) for the locked intent and architecture pillars.

## Try it

Early days: Kite can look and plan, but no model is connected yet.

```sh
cargo run -p kite -- doctor                      # what works on this machine (--json for scripts)
cargo run -p kite -- dry-run --text "hello"      # observe the screen and plan; injects nothing
cargo run -p kite -- dry-run --fake              # the same on a built-in fake desktop, on any OS
cargo run -p kite -- stop                        # stop every running Kite
```

`cargo test --workspace` runs offline on any OS. `scripts/live-wayland-test.sh` drives a real GTK
window inside a throwaway headless compositor, without touching your own desktop.
