# Architecture

Kite is a Rust workspace for a desktop voice, text and ink agent. Four crates exist today:
`kite-core` (OS-neutral model, ScreenGraph and safety gate), `kite-platform` (OS backends
behind core traits), `kite-brain` (streaming LLM providers, protocol parser, memory, vision
compositor, audio/STT and the safety-gated agent loop) and `kite`, the CLI on top. `core`,
`platform` and `brain` are Rune-free; no overlay process or Rune runtime is wired in yet.

## System at a glance

```mermaid
flowchart LR
  CLI[kite CLI<br/>doctor / dry-run / run / stop] --> RES[resolve request<br/>text · bundle · audio→STT]
  RES --> RUN[AgentRunner<br/>observe / stream / step / confirm]
  RUN --> PROV[LlmProvider<br/>OpenAI-compat · Anthropic · claude/codex CLI · fake]
  PROV --> PARSER[Protocol parser<br/>SSE + emit_actions JSON]
  RUN --> COMP[Compositor<br/>clean + annotated JPEG · stroke meta]
  RUN --> MEM[Memory<br/>user/instructions/memory.md · history.jsonl]
  RUN --> S[Session<br/>observe / step / confirm]
  S --> G[SafetyGate<br/>Permit&lt;T&gt; · modes · freshness]
  G -->|Permit&lt;InputOp&gt;| IN[InputInjector<br/>Wayland virtual pointer/keyboard]
  G -->|Permit&lt;AxOp&gt;| AX[Accessibility<br/>AT-SPI]
  G -->|Overlay / Done / Wait| S
  S --> SN[ScreenSnapshot<br/>ScreenGraph: tiles + redacted AT-SPI]
  S --> CAP[ScreenCapture<br/>Hyprland/grim · wlroots]
  S --> STOP[StopMonitor<br/>stop file · SIGUSR1 · /dev/input]
  AX --> SN
  CAP --> SN
  CLI --> PLAT[detect_platform<br/>probe protocols / portal / compositor]
  PLAT --> CAP
  PLAT --> IN
  PLAT --> AX
  PLAT --> STOP
```

## Subsystems & entrypoints

| Subsystem | Key files | Responsibility |
|---|---|---|
| CLI | `crates/app/src/main.rs` | `doctor`, `dry-run`, `run` (all 4 modes, `--text`/`--bundle`/`--audio`, provider/STT config and flags, `--fake`), `stop` |
| Core types | `crates/core/src/{action,coords,os}.rs` | `AgentAction` / `Target` / `OverlayCmd`, normalised and global coordinates, OS traits (`ScreenCapture`, `Accessibility`, `InputInjector`, `StopMonitor`, `SttProvider`) and the `Platform` bundle |
| ScreenGraph | `crates/core/src/screen_graph.rs` | Snapshot tying window identity, display, redacted `AxTree` and 32×32 pixel tile hashes into one coherent view |
| SafetyGate | `crates/core/src/safety.rs` | The single decision point: mode rules, stop state, process/freshness checks, destructive confirmation tickets, and `Permit<T>` issuance |
| Session | `crates/core/src/session.rs` | Only path from `AgentAction` to a backend: `observe`, `step`, `confirm`; owns the gate and per-display tile grids |
| Annotations | `crates/core/src/annotation.rs` | Reader/writer for Hex Annotate `.hexannotation` v1 packages, preserving unknown fields |
| Fakes | `crates/core/src/fakes.rs` | Deterministic fake desktop/backend for offline workspace tests, `dry-run --fake` and `run --fake` |
| Brain config | `crates/brain/src/config.rs` | `BrainConfig` from `~/.config/kite/config.toml`/`.json` plus `KITE_*` env overrides: provider, STT, memory dir, turn/token/image limits, `headless_deny_confirm` |
| AgentRunner | `crates/brain/src/runner.rs` | Observe → compose → provider stream → `Session::step`/`confirm` loop; refusal/staleness feedback, stall cap, `RunEvent`s and timing summary |
| Providers | `crates/brain/src/provider.rs` | `LlmProvider::stream_turn` over OpenAI-compatible SSE, Anthropic Messages SSE, `claude`/`codex` CLI and `ScriptedFakeProvider`; request builders include text, AX summary, clean/annotated JPEG and stroke metadata |
| Protocol | `crates/brain/src/protocol.rs` | `emit_actions` tool schema; incremental SSE parsers (OpenAI `tool_calls`/content deltas, Anthropic `input_json_delta`) with brace-scanning incremental action extraction and non-streaming JSON fallback |
| Memory | `crates/brain/src/memory.rs` | Bounded Markdown memory files rendered into the system prompt; append-only `history.jsonl` command timings |
| Compositor | `crates/brain/src/compositor.rs` | Scaled clean JPEG plus optional annotated JPEG with numbered high-contrast stroke polylines/badges and normalised bbox metadata |
| Audio / STT | `crates/brain/src/audio.rs`, `crates/platform/src/stt.rs` | Mic capture/resample/WAV helpers, speech RMS check, OpenAI-compatible transcription client; local `hex transcribe --json` Parakeet STT |
| Platform dispatch | `crates/platform/src/lib.rs`, `src/{stt,tool,unsupported}.rs` | Selects the OS module; shared tool lookup, Hex STT and unsupported stubs |
| Linux backend | `crates/platform/src/linux/mod.rs` | Probes Wayland globals, Hyprland, AT-SPI and portals; chooses Hyprland / Wlroots / Portal / None; assembles `Platform` and `doctor` checks |
| Hyprland + capture | `crates/platform/src/linux/hyprland.rs`, `wayland.rs` | Displays/windows via `hyprctl`, pixels via `grim`; probe globals, connect Wayland sessions |
| Input injection | `crates/platform/src/linux/wayland.rs`, `keyboard.rs` | `zwlr_virtual_pointer_v1` pointer events; `zwp_virtual_keyboard_v1` with fixed US keymap, `wtype` fallback |
| Accessibility | `crates/platform/src/linux/atspi.rs` | AT-SPI tree read, password/secret flagging, action/value writes |
| Stop channels | `crates/platform/src/linux/stop.rs`, `private.rs`, `portal.rs` | Stop file (private dir, change detection), `SIGUSR1`, `/dev/input` takeover; portal probe + restore-token storage |
| Stubs | `crates/platform/src/macos/mod.rs`, `windows/mod.rs` | Compilable trait stubs returning unsupported |
| Live test harness | `scripts/live-wayland-test.sh`, `crates/platform/tests/live_wayland.rs`, `fixture.py` | Runs real GTK fixture inside throwaway headless labwc without touching the user's desktop |

## Request / data lifecycle

1. **Platform detection**: `detect_platform()` probes Wayland globals, Hyprland version, AT-SPI and
   portals, picks a backend, and arms the stop monitor. `run` builds the `SafetyGate` for the
   chosen mode (Background binds a process via `--pid` or focused window).
2. **Resolve request**: CLI text, `.hexannotation` strokes/transcript and `--audio` transcription
   (local Hex or OpenAI-compatible STT) merge into one `AgentRequest`; STT time is recorded.
3. **Observe**: each turn `Session::observe()` captures displays/windows/tree/frame, retries until
   window identity and bounds are stable, redacts secrets in `AxTree::new`, and blacks out
   sensitive bounds before tile hashing. The compositor encodes a clean scaled JPEG and, when the
   user drew ink, a second annotated JPEG plus normalised stroke metadata.
4. **Think**: the runner sends system prompt (mode rules + bounded Markdown memory), history, AX
   summary, dirty rect, images and stroke metadata to the configured provider. Actions stream
   out through the protocol parser and emit `ActionPlanned` as they arrive.
5. **Act**: the runner applies each action in order through `Session::step(seen)`. `SafetyGate`
   judges with a fresh observation; permitted actions execute via a `Permit<T>`, DryRun plans,
   destructive actions start a 5s countdown (`confirm`, or refused when headless denial is on).
   A `Refusal::Stopped` ends the run; a stale refusal aborts the remaining batch and asks the
   model to re-observe; malformed output and refusals are fed back in the next user turn.
6. **Finish**: `done` ends with `RunOutcome::Done`; consecutive turns without any executed or
   planned action stop after `MAX_CONSECUTIVE_STALLS`; `max_turns` yields `MaxTurns`. Timings are
   appended to `history.jsonl`.

## Invariants & sharp edges

- **Permits are the safety boundary.** `Permit<T>` has a private constructor and is not
  `Clone`; only `safety.rs` mints it, and backends consume it. Never add a public constructor,
  `Clone`, or a backend method that takes raw `InputOp`/`AxOp`.
- **Session is the only action path.** The brain never calls a backend directly; every
  `AgentAction` goes through `Session::step`/`confirm`, and `run` never bypasses the gate for
  convenience or for fake/mock providers.
- **Secret handling is structural, within the focused window's AT-SPI view.** `AxTree::new`
  is the only constructor; it redacts password roles/attributes and descendants, password text
  is never requested from AT-SPI, and reported sensitive bounds are blacked out in the frame
  *before* tile hashing and JPEG composition. **Limit:** `Session::observe` queries AT-SPI
  for the **focused window only**, while capturing the **entire display**; secrets in other
  windows on that display, in apps without AT-SPI, or as ordinary text (terminals, `.env`
  files, editors) remain in the JPEG sent to the configured provider.
- **Default provider & open redaction choice.** Unconfigured `BrainConfig::default()` uses
  `openai_compat` on local loopback `http://127.0.0.1:11434/v1` (`qwen2.5:7b`, empty
  `api_key_env`) and local `hex_cli` STT; screen content only leaves the machine once a remote
  or CLI provider is configured. **Open pillar decision for owner:** black out everything
  outside `window.bounds` inside `ScreenSnapshot::new` before leaving `Session::observe` (with
  opt-in for full-display tasks), vs keeping full-display capture as-is.
- **Freshness guards.** Window identity/bounds, node bounds/role/name, focus and the tile hash
  under a target point must match between `seen` and `now`. After a stale refusal the runner
  aborts the rest of the batch and feeds staleness back before re-observing.
- **Countdown honesty.** A destructive countdown refuses if `armed` is empty (`NoStopChannel`);
  `confirm()` re-runs every check. Headless runs deny confirmation unless `--allow-confirm`.
  The typed-text buffer joins text across actions (`su` + `do` is judged as `sudo`).
- **Stop channels.** Stop file fires on any change since arming; symlinks refused. Physical
  input from `/dev/input` stops Drive by default, so `ydotool` must never be used. Virtual
  Wayland input does not appear in `/dev/input`.
- **Keyboard.** Fixed US XKB keymap via `zwp_virtual_keyboard_v1`; `wtype` only for characters
  or keys that keymap lacks, fed over stdin.
- **Tile history.** `Session` keeps one `TileGrid` per display across snapshots so revision
  numbers and dirty rects stay meaningful.
- **Provider abstraction.** One `LlmProvider` trait with a streaming iterator of `Result<
  AgentAction, ProviderError>`; CLI providers write prompts via private temp files, and the
  parser supports non-streaming JSON responses as fallback.
- **Honest limits today:** injection was live-tested on headless labwc, not Hyprland itself.
  Portal capture/remote-desktop sessions are only probed. macOS and Windows are stubs. The
  destructive classifier is label/keyword based. No Rune runtime, overlay process or persistent
  long-term memory agent exists yet (memory files are loaded, not automatically written except
  explicit notes/timings).
