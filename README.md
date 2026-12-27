# Kite

A lightweight, cross-platform Rust + Rune desktop voice, text, and ink agent (**Annotate-to-Act** + **Guide** + **Background** + **Drive**), built first-class for Omarchy/Hyprland.

Inspired by OpenAI Skydive, [Freefall](https://github.com/walidboulanouar/freefall), [Nanodive](https://github.com/Nanodiveapp/nanodive), [Parachute](https://github.com/yiss/parachute), and [Anomaly Hex Annotate](https://github.com/anomalyco/hex).

See [PILLARS.md](PILLARS.md) for the locked intent and architecture pillars.

## Run it

Needs a Rust toolchain and, on Linux, `pkg-config` with the development files of libxkbcommon, wayland,
ALSA and D-Bus. `grim` takes the screenshots.

```sh
cargo run --release -p kite                      # open the overlay
cargo run -p kite -- gui --fake                  # a fake desktop and scripted model behind the real overlay
cargo run -p kite -- gui --bundle note.hexannotation
cargo run -p kite -- doctor                      # what works on this machine (--json for scripts)
```

Choose a mode, then type or draw what you want and press Run, or say it. Speech runs as soon as its
words arrive, together with anything already typed or drawn:

| Mode | What Kite does |
|---|---|
| Dry run | Plans and logs. Touches nothing. |
| Guide | Draws on your screen to show you where to go. |
| Background | Works in the app in front through accessibility, without your pointer. |
| Drive | Uses the pointer and keyboard. Let go of both: touching either stops it. |

Actions that post, send, delete or pay ask for your yes first; no answer cancels them. When Kite cannot
tell what a target is, it counts down for five seconds unless cancelled. Cancel, Stop, the stop hotkey
and `kite stop` all prevent it. "Open annotation" next to the pen loads a `.hexannotation` package.

Kite remembers your last six requests for 15 minutes, so "now pause it" works. Nothing of that is saved.

On Linux the overlay turns the desktop's accessibility setting on while it runs, and off again when it stops, so
that apps describe their buttons to it. **Restart your browser once after starting Kite**: browsers only look at
the setting when they start.

### Hotkeys

| Default | Does |
|---|---|
| `Super+Alt+A` | Open or fold Kite (then click the text field to type) |
| `Super+Alt+P` | Pen on or off |
| `Super+Alt+V` | Speak while held; runs when you let go |
| `Super+Alt+Y` | Allow a prompted action (bound only while asking) |
| `Super+Alt+Escape` | Stop |

They need a compositor with `xx_hotkey_manager_v1`, such as Hyprland 0.57. Elsewhere Kite says so and
the buttons do the same. Hyprland does not give apps plain Esc; Esc twice on the physical keyboard also
stops a run if you are in the `input` group (`kite doctor` tells). To stop Kite from your own binding,
have it run `kite stop`.

### Command line

```sh
cargo run -p kite -- dry-run --text "hello"      # observe the screen and plan; injects nothing
cargo run -p kite -- run --mode dry-run --text "click save" --fake
cargo run -p kite -- run --mode guide --bundle note.hexannotation
cargo run -p kite -- run --mode background --pid 1234 --text "fill the form"
cargo run -p kite -- run --mode drive --text "open settings" --allow-confirm
cargo run -p kite -- run --mode drive --audio recording.wav --provider openai-compat \
  --base-url http://127.0.0.1:11434/v1 --model qwen2.5:7b
cargo run -p kite -- traces                      # how each model does, and what goes wrong
cargo run -p kite -- stop                        # stop every running Kite
```

## Configure it

Use Settings in the overlay, or edit the file:

```toml
hands_free = false                      # true: always listen
position = "bottom"                     # or "top", under your bar
traces = true                           # false: keep no record of runs
thinking = "low"                        # or "medium", "high", "xhigh", "max"; leave out for the model's default

[provider]
type = "openai_compat"                  # or "anthropic", "cli"
base_url = "http://127.0.0.1:11434/v1"
model = "qwen2.5:7b"
api_key_env = "MY_API_KEY"              # the variable's name, never the key

[stt]
type = "hex_cli"                        # or "openai_compat", "disabled"

[microphone]                            # leave out to follow the desktop's default
id = "pulseaudio:alsa_input.usb-X.mono" # choose it in Settings, which writes this
name = "Desk microphone"

[hotkeys]                               # restart Kite after changing these
open = "Super+Alt+A"
```

Configuration lives in `~/.config/kite/config.toml` (or `config.json`) and can be overridden with
`KITE_PROVIDER`, `KITE_BASE_URL`, `KITE_MODEL`, `KITE_THINKING`, `KITE_HANDS_FREE`, `KITE_TRACES`,
`KITE_STT`, `KITE_MEMORY_DIR` and friends. Markdown
memory files (`user.md`, `instructions.md`, `memory.md`) and `history.jsonl` timings live in
`~/.config/kite/memory`. Providers: OpenAI-compatible (OpenAI, OpenRouter, Ollama, DeepSeek,
CLIProxyAPI), Anthropic, and the Claude Code, Codex and OpenCode CLIs. STT: local `hex` (Parakeet) or any
OpenAI-compatible `/v1/audio/transcriptions` server.

### Claude Code, Codex and OpenCode

Kite uses these with the accounts they are signed in to. Choose one in Settings and pick from its models, or
type to narrow the list. In the file:

```toml
[provider]
type = "cli"
tool = "opencode"                       # or "claude", "codex"
model = "opencode-go/gpt-6-luna"        # leave out for the CLI's default
```

They only answer; they cannot act on your computer. Kite starts Claude Code and OpenCode without any tools, and
Codex without a shell, without your `config.toml` (so without your MCP servers, and with Codex's default model
unless you pick one) and in its read-only sandbox.

- Pick a model that accepts images. OpenCode also lists models that do not, and those cannot see the screen.
- Kite keeps one private OpenCode server running, so the first request after a start takes a few seconds longer than
  the rest. Restart Kite after changing OpenCode's configuration. No screenshot is saved in an OpenCode session.
- Claude Code cannot list its models, so Kite offers the aliases for the latest ones.
- Not every model has every thinking level. OpenCode and most APIs refuse one a model lacks. OpenCode needs a chosen model
  to set a level; for a level of its own, leave Thinking on Default and type `provider/model#level` as the model.

### Speech

Kite records from the desktop's default microphone, or from the one chosen under Speech in Settings.
A chosen microphone that is unplugged is reported, never swapped for another. `kite doctor` shows which
one would be used, without recording. If Kite "heard nothing", check whether that microphone is muted;
Kite does not change your audio settings.

What Kite heard is shown in every mode, in the bar and in the log. Folded to its icon, Kite shows beside it what you
said, what it is doing, its answer or what went wrong, and a countdown with its Cancel button. An answer stays long
enough to read, or until you dismiss it. Clicks on the text reach the app beneath.

**Hands-free:** set Listen to Always in Settings and just talk. A small voice detector on this machine watches
the microphone, and only speech is transcribed; silence and typing are dropped. One second of silence ends a
sentence and runs it. Say "stop" to end a run; the last other thing you say during a run starts when it is over.
The microphone button pauses and resumes listening.

Hands-free acts on anyone it hears, a video or a colleague included, and each request sends a picture of the
screen to your model. Guide is a safer mode for it than Drive.

On Linux, microphones come from PulseAudio or PipeWire's `pipewire-pulse`. Without either, Kite uses ALSA
and lists one entry per sound card.

`cargo test --workspace` runs offline on any OS. `scripts/live-wayland-test.sh` drives a real GTK
window inside a throwaway headless compositor, without touching your own desktop.

## What the model sees

Each turn sends a picture of **the whole display** to the provider you configured, with password fields
of the focused window blacked out. Other windows, terminals and secrets shown as plain text are not
hidden. The default provider is a local server, so nothing leaves the machine until you change it.

## Traces

Kite keeps a record of each run on this machine, in `traces` inside the memory folder: what you asked, the pictures
and controls the model was given, each action, each refusal and how the run ended. `kite traces` sums them up per
model and lists the most common problems and the latest runs that did not finish.

Traces are never uploaded. Text the model types is only counted, but the pictures show whatever was on your
screen. Nothing deletes old traces: remove the folder when you like, or turn Traces off in Settings.

## Not tested yet

- Kite ran on isolated Hyprland 0.57.2 and labwc, not on a daily desktop: several or scaled displays,
  physical mouse and keyboard takeover and real models are untested in the overlay.
- Recording was tested with virtual PipeWire microphones, not with a real one.
- Hands-free was tested with synthetic voices over typing and noise, not with a real voice in a real room.
- Displays plugged in while Kite runs get no overlay until it restarts.
- macOS and Windows backends are stubs. Portal sessions are not implemented.
