# Kite

A lightweight, cross-platform Rust + Rune desktop voice, text, and ink agent (**Annotate-to-Act** + **Guide** + **Background** + **Drive**), built first-class for Omarchy/Hyprland.

Inspired by OpenAI Skydive, [Freefall](https://github.com/walidboulanouar/freefall), [Nanodive](https://github.com/Nanodiveapp/nanodive), [Parachute](https://github.com/yiss/parachute), and [Anomaly Hex Annotate](https://github.com/anomalyco/hex).

See [PILLARS.md](PILLARS.md) for the locked intent and architecture pillars.

## Try it

```sh
cargo run -p kite -- doctor                      # what works on this machine (--json for scripts)
cargo run -p kite -- dry-run --text "hello"      # observe the screen and plan; injects nothing
cargo run -p kite -- dry-run --fake              # the same on a built-in fake desktop, on any OS

# Run the agent loop in any of the four modes
cargo run -p kite -- run --mode dry-run --text "click save" --fake
cargo run -p kite -- run --mode guide --bundle note.hexannotation
cargo run -p kite -- run --mode background --pid 1234 --text "fill the form"
cargo run -p kite -- run --mode drive --text "open settings" --allow-confirm
cargo run -p kite -- run --mode drive --audio recording.wav --provider openai-compat \
  --base-url http://127.0.0.1:11434/v1 --model qwen2.5:7b
cargo run -p kite -- stop                        # stop every running Kite
```

Configuration lives in `~/.config/kite/config.toml` (or `config.json`) and can be overridden with
`KITE_PROVIDER`, `KITE_BASE_URL`, `KITE_MODEL`, `KITE_STT`, `KITE_MEMORY_DIR` and friends. Markdown
memory files (`user.md`, `instructions.md`, `memory.md`) and `history.jsonl` timings live in
`~/.config/kite/memory`. Providers: OpenAI-compatible (OpenAI, OpenRouter, Ollama, DeepSeek,
CLIProxyAPI), Anthropic, and the `claude` / `codex` CLIs. STT: local `hex` (Parakeet) or any
OpenAI-compatible `/v1/audio/transcriptions` server.

`cargo test --workspace` runs offline on any OS. `scripts/live-wayland-test.sh` drives a real GTK
window inside a throwaway headless compositor, without touching your own desktop.
