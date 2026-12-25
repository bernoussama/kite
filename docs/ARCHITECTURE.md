# Architecture

Kite is a Rust workspace for a desktop voice, text and ink agent (**Annotate-to-Act**,
**Guide**, **Background**, **Drive**), built first-class for Omarchy/Hyprland. Five crates:
`kite-core` (OS-neutral model, ScreenGraph and safety gate), `kite-platform` (OS backends
behind core traits), `kite-brain` (streaming LLM loop, providers, memory, vision, audio/STT),
`kite-overlay` (Rune UI: canvases, HUD, settings) and `kite` (the application: overlay and CLI).
`core`, `platform` and `brain` are Rune-free.

## System at a glance

```mermaid
flowchart LR
  CLI[kite CLI<br/>doctor / dry-run / run / stop] --> RES[resolve request<br/>text · bundle · audio→STT]
  RES --> RUN[AgentRunner<br/>observe / stream / step / confirm]
  RUN --> PROV[LlmProvider<br/>OpenAI-compat · Anthropic · CLI · fake]
  PROV --> PARSER[Protocol parser<br/>SSE + emit_actions JSON]
  RUN --> COMP[Compositor<br/>clean + annotated JPEG · strokes]
  RUN --> MEM[Memory<br/>markdown · history.jsonl]
  RUN --> S[Session<br/>observe / step / confirm]
  S --> G[SafetyGate<br/>Permit&lt;T&gt; · modes · freshness]
  G -->|Permit&lt;InputOp&gt;| IN[InputInjector<br/>virtual pointer/keyboard]
  G -->|Permit&lt;AxOp&gt;| AX[Accessibility<br/>AT-SPI]
  G -->|Overlay / Done / Wait| S
  S --> SN[ScreenSnapshot<br/>tiles + redacted AT-SPI]
  S --> CAP[ScreenCapture<br/>Hyprland/grim · wlroots]
  S --> STOP[StopMonitor<br/>stop file · SIGUSR1 · /dev/input]
  CLI --> PLAT[detect_platform<br/>probe protocols / portal / compositor]
  PLAT --> CAP
  PLAT --> IN
  PLAT --> AX
  PLAT --> STOP
  APP[kite gui<br/>intent loop · run thread] --> OVERLAY[OverlayApp / OverlayController<br/>Rune canvases · HUD · Settings]
  OVERLAY --> STATE[UiState reducer<br/>Rune-free]
  RUN -->|RunEvent| OVERLAY
  OVERLAY -->|UserIntent| APP
  APP -->|one run| RUN
  APP -->|Stop / Cancel| STOP
  KEYS[Hotkeys<br/>xx_hotkey_manager_v1] --> APP
```

## Subsystems & entrypoints

| Subsystem | Key files | Responsibility |
|---|---|---|
| CLI | `crates/app/src/main.rs` | `doctor`, `dry-run`, `run` (4 modes, text/bundle/audio, provider/STT flags, `--fake`), `traces`, `stop`; no command means `gui` |
| Application | `crates/app/src/{gui,stop,voice}.rs` | Intent loop, one thread per run, hotkeys, capture without Kite, annotation import; Stop/Cancel as a `StopMonitor`; push-to-talk and hands-free microphone thread |
| Global hotkeys | `crates/platform/src/hotkeys.rs`, `src/linux/hotkeys.rs`, `protocols/xx-hotkey-v1.xml` | Chord parsing; Hyprland's `xx_hotkey_manager_v1` on its own connection; `Allow` (`Super+Alt+Y`) bound only while a risky question is open |
| Core types | `crates/core/src/{action,coords,os}.rs` | `AgentAction`/`Target`/`OverlayCmd`, normalised/global/display coordinates, OS traits (`ScreenCapture`, `Accessibility`, `InputInjector`, `StopMonitor`, `SttProvider`) and `Platform` |
| ScreenGraph | `crates/core/src/screen_graph.rs` | Snapshot tying window identity, display, redacted `AxTree` and 32×32 tile hashes into one coherent view |
| SafetyGate | `crates/core/src/safety.rs` | Single decision point: mode rules, stop state, process/freshness checks, `Risk` (`Harmless`/`Unknown`/`Risky`), `Landing` resolution, 5s Cancel-only countdown / 60s Allow question, `Permit<T>` issuance |
| Target resolution | `crates/core/src/landing.rs` | Shared `Landing` (`On(Spot)` / `Unknown`) for gate, history and trace: hit-test chain reading, dialog/sending-field/terminal rules, covered-target handling, settled hit sampling |
| Session | `crates/core/src/session.rs` | Only path from `AgentAction` to a backend: `observe`, `look`, `step`, `confirm`; owns the gate and per-display tile grids |
| Annotations | `crates/core/src/annotation.rs` | `.hexannotation` v1 reader/writer preserving unknown fields; normalised `Stroke` points in `0..=10_000` |
| Fakes | `crates/core/src/fakes.rs` | Deterministic fake desktop/backend for offline tests and `--fake` |
| Brain config | `crates/brain/src/config.rs` | `BrainConfig` from `~/.config/kite/config.{toml,json}` plus `KITE_*` env overrides; `save_changes` writes only changed keys |
| AgentRunner | `crates/brain/src/runner.rs` | Observe → compose → provider stream → `Session::step`/`confirm` loop; refusal/staleness feedback, stall cap, `RunEvent`s, timings; `Conversation` remembers earlier runs |
| Providers | `crates/brain/src/provider.rs` | `LlmProvider::stream_turn` over OpenAI-compatible SSE, Anthropic SSE, `claude`/`codex`/`opencode` CLIs and their model lists, scripted fake. `TurnRequest::thinking` becomes each one's own effort setting |
| Protocol | `crates/brain/src/protocol.rs` | `emit_actions` tool schema; incremental SSE/tool-call parsing and non-streaming fallback |
| Memory | `crates/brain/src/memory.rs` | Bounded Markdown memory into the system prompt; append-only `history.jsonl` timings |
| Traces | `crates/brain/src/trace.rs` | One private folder per run (`trace.jsonl` plus the pictures sent); `report` behind `kite traces` |
| Compositor | `crates/brain/src/compositor.rs` | Scaled clean JPEG plus optional annotated JPEG with numbered stroke polylines and normalised metadata |
| Audio / STT | `crates/brain/src/{audio,utterance}.rs`, `crates/platform/src/stt.rs` | Microphone list and choice (PulseAudio, else ALSA), capture/resample/WAV helpers, speech RMS check, `Utterances` (voice detector that cuts a stream into sentences), OpenAI-compatible transcription, local `hex transcribe --json` |
| Platform dispatch | `crates/platform/src/lib.rs`, `src/{stt,tool,unsupported}.rs` | Selects OS module; shared tool lookup, Hex STT and unsupported stubs |
| Linux backend | `crates/platform/src/linux/mod.rs` | Probes Wayland globals, Hyprland, AT-SPI and portals; chooses Hyprland / Wlroots / Portal / None; assembles `Platform` and `doctor` checks |
| Hyprland + capture | `crates/platform/src/linux/hyprland.rs`, `wayland.rs` | Displays/windows via `hyprctl`, pixels via `grim`; `focus()` refocus for focus-follows-mouse via Hyprland Lua dispatch (classic fallback) with visibility/overlap guards; probe globals, Wayland sessions |
| Input injection | `crates/platform/src/linux/wayland.rs`, `keyboard.rs` | `zwlr_virtual_pointer_v1`; `zwp_virtual_keyboard_v1` with fixed US keymap, `wtype` fallback |
| Accessibility | `crates/platform/src/linux/atspi.rs` | AT-SPI tree walk, password/secret flagging, action/value writes, `hit()` via `GetAccessibleAtPoint` with two-agree sampling; passes through visible zero-area containers but never documents; `SharedControls` turns accessibility on while the overlay runs |
| Stop channels | `crates/platform/src/linux/stop.rs`, `private.rs`, `portal.rs` | Stop file (private dir, symlink-safe), `SIGUSR1`, `/dev/input` takeover; portal probe and restore-token storage |
| Stubs | `crates/platform/src/macos/mod.rs`, `crates/platform/src/windows/mod.rs` | Compilable trait stubs returning `Unsupported` |
| Overlay state | `crates/overlay/src/{state,draft}.rs` | Rune-free `UiState` reducer for `UiMsg`/`UserIntent` and `RunEvent`, stroke drafts ↔ `Stroke`, editable `SettingsDraft` |
| Overlay surfaces | `crates/overlay/src/{app,canvas,hud,settings,theme,lib}.rs` | `OverlayApp` owns Rune `OverlaySpec` surfaces; `OverlayController` drives shared state from any thread; canvas/HUD/settings views; shared theme |
| Headless scenes | `crates/overlay/src/scenes.rs`, `src/bin/kite-overlay-snap.rs`, `tests/snap.rs` | Render named scenes to PNG/tree with no display server; rejects flags that could open a window |
| Live test harness | `scripts/live-wayland-test.sh`, `crates/platform/tests/live_wayland.rs`, `crates/platform/tests/fixture.py` | Real GTK fixture inside throwaway headless labwc, never the user's desktop |

## Request / data lifecycle

1. **Platform detection**: `detect_platform()` probes Wayland globals, Hyprland version, AT-SPI
   and portals, picks a backend, and arms the stop monitor. `run` builds the `SafetyGate` for
   the chosen mode (Background binds a process via `--pid` or the focused window).
2. **Resolve request**: CLI text, `.hexannotation` strokes/transcript and `--audio`
   transcription merge into one `AgentRequest`; STT time is recorded.
3. **Observe**: `Session::look()` observes, then captures once more to learn which tiles move
   on their own. `Session::observe()` captures displays/windows/tree/frame, retries until the
   window identity and bounds are stable, redacts secrets in `AxTree::new`, and blacks out
   sensitive bounds before tile hashing. The compositor encodes clean and, when ink exists,
   annotated JPEGs plus stroke metadata.
4. **Think**: the runner sends the system prompt (mode rules + bounded memory), history, AX
   summary, images and stroke metadata to the provider; actions stream out via the parser and
   emit `RunEvent::ActionPlanned` as they arrive.
5. **Act**: each action goes through `Session::step`/`confirm`. `Session` re-observes the
   screen and `SafetyGate` judges, issuing a `Permit<T>`; DryRun plans; destructive actions
   return a 5s `Ticket` and wait out `confirm`, re-checking everything. Refusals/staleness
   feed back into the next turn.
6. **Show**: the runner hands each snapshot and `RunEvent` to `OverlayController`; `UiState`
   updates every surface through a shared `Hub`. `UserIntent`s come back on a queue that never
   blocks, so Stop and Cancel always get through.
7. **Finish**: `done` ends with `RunOutcome::Done`, but in the same reply as steps that act it
   only counts after a fresh look, unless no turn is left; consecutive stalled turns stop after
   `MAX_CONSECUTIVE_STALLS` (`RepeatedRefusals`); `max_turns` yields `MaxTurns`. Timings append
   to `history.jsonl`.

## Invariants & sharp edges

- **Permits are the safety boundary.** `Permit<T>` is constructible only inside `safety.rs`, is not `Clone`, and backends accept only permits. Never add a public constructor or a backend method taking raw `InputOp`/`AxOp`.
- **Session is the only action path.** The brain and overlay never call backends directly; every `AgentAction` goes through `Session::step`/`confirm`, including fake providers.
- **Secret handling is structural, within the focused window's AT-SPI view.** `AxTree::new` is the only constructor; it redacts password roles/attributes and descendants, password text is never requested from AT-SPI, and reported sensitive bounds are blacked out in the frame *before* tile hashing and JPEG composition. **Limit:** `Session::observe` queries AT-SPI for the **focused window only**, while capturing the **entire display**; secrets in other windows on that display, in apps without AT-SPI, or as ordinary text (terminals, `.env` files, editors) remain in the JPEG sent to the configured provider. The overlay's `describe()` logs character counts, never typed text.
- **Default provider & full-display capture.** Unconfigured `BrainConfig::default()` uses `openai_compat` on local loopback `http://127.0.0.1:11434/v1` (`qwen2.5:7b`, empty `api_key_env`) and local `hex_cli` STT; screen content only leaves the machine once a remote or CLI provider is configured. Capturing the full display, without blacking out what lies outside the focused window, is the owner's decision (see DECISIONS.md).
- **Freshness guards.** Window identity/bounds, node bounds/role/name, focus and the tile hash under a target point must match between `seen` and `now`. The hash may differ only if that same tile was moving at both looks (a video) and the same element is still there; without an element it is refused. After a stale refusal the runner aborts the rest of the batch and feeds staleness back before re-observing.
- **Risk is three-way, landing is one value.** Every act resolves what it would touch as a `Landing` (`landing::point` on a settled hit test; an aimed element covered by a non-risky element yields `Unknown`, not `Harmless`). `Harmless` runs at once; `Unknown` waits a 5s Cancel-only countdown; `Risky` asks an explicit `Allow`/`Don't run` for 60s (silence is no; a yes within `TOO_SOON` is ignored; the temporary `Allow` global hotkey can also answer). Risk rules: dialog labels that don't back out are `Risky` on buttons, links and plain boxes, while dialog choices (check/radio, tabs, sliders, list/tree items, table cells) stay `Harmless`; Enter/newline in sending fields is `Risky` and in search fields `Harmless`; typing or plain/Shift-only keys outside a field or known terminal (`alacritty`, `foot`, `kitty`, `ghostty`, `wezterm`, `gnome-terminal`, `konsole`, `xterm`, `urxvt`, `st`, `rio`, `tilix`, `terminator`, `xfce4-terminal`, etc.) are `Unknown`, while navigation keys, F1–F24 and other Ctrl/Alt chords stay `Harmless` (`destructive_chord` keeps `Ctrl+Enter`, `Ctrl+W`, `Ctrl+Q`, `Alt+F4`, modified `Backspace`, and `Delete` with or without modifiers `Risky`); `ax_set_value` needs a field, slider or spin button. Risky-word checks also apply to long links and menu items. All label/keyword matching shares a dependency-free `tokens()` fold (lowercase, NFC/NFD accent removal without splitting words, `œ`→`oe`, `æ`→`ae`; apostrophes, hyphens and punctuation split tokens): risky words and 2–4 word phrases cover English and French across deletes/undoes, others-see-it/account, money/booking/plan and final-step categories; `effacer`/`clear` is guarded as safe only when targeting a search/filter/input field, and short ambiguous French words (`don`, `fin`, `poster`, etc.) stay out of the single-word list to avoid English false positives. Other languages remain a known limit. `Cleared`/`Permit<T>` are still only constructible inside `seal`.
- **Countdown/approval honesty.** A question refuses if `armed` is empty (`NoStopChannel`); physical takeover is relaxed only while the question is open and re-arms before the final look. `confirm()` re-runs every check, refocuses the asked window under focus-follows-mouse (only if still shown and unobstructed), and re-observes after a `Yes` (`Refusal::Stale(Stale::Landing)` if the landing changed). Headless runs deny confirmation unless `--allow-confirm`. The typed-text buffer joins text across actions (`su` + `do` is judged as `sudo`).
- **Focus-follows-mouse refocus.** After a risky `Yes`, `ScreenCapture::focus` puts focus back on the asked window; Hyprland uses `hl.dsp.focus` via `hyprctl dispatch` with classic `focuswindow` fallback, checks hex address, process identity, bounds and active workspace, and skips if a newer window overlaps the target. Inactive `specialWorkspace` without `"id"` (Hyprland 0.57.2) defaults via `#[serde(default)]`.
- **Stop channels.** Stop file fires on any change since arming; symlinks refused. Physical input from `/dev/input` stops Drive, so `ydotool` must never be used. Virtual Wayland input does not appear in `/dev/input`.
- **Microphone.** `BrainConfig::microphone` is a stable `host:device` id plus the name to show; `None` resolves the server's default source at each recording. A missing choice fails by name instead of falling back. Never test a device with cpal's `supports_input()`: it is false for ALSA's working default. Streams ask PulseAudio for 20 ms chunks, because its defaults start 2s late and drop up to 0.7s at the end. Listing asks the sound server, and a CLI for its models, so the GUI does each on its own thread (`UserIntent::FindChoices` → `UiMsg::Microphones`, `UiMsg::Models`).
- **Hands-free.** With `hands_free` the voice thread keeps the microphone open and drains it every 50 ms; only what `Utterances` calls speech reaches the STT provider. `UiState::overhear` runs the words without touching the typed prompt. During a run the last words wait in `HudState::next` and `end_run` starts them, unless the run was stopped or hands-free turned off; "stop"/"cancel" stops it.
- **Traces stay local and hold no typed text.** `type_text` is recorded as a character count, as in the log. The pictures and controls are what the model got. A trace that cannot be written never fails a run. Nothing prunes them.
- **Conversation.** The application keeps one `Conversation` for all runs: the last 6 requests of the last 15 minutes, with their steps and outcome, in memory only. `kite run` starts empty.
- **Accessibility on and off.** `SharedControls` sets `org.a11y.Status.IsEnabled` and puts it back on quit, SIGINT, SIGTERM and SIGHUP, only if Kite turned it on. After SIGKILL it stays on. Browsers read it only when they start.
- **Keyboard.** Fixed US XKB keymap via `zwp_virtual_keyboard_v1`; `wtype` only for characters or keys that keymap lacks, fed over stdin.
- **Tile history.** `Session` keeps one `TileGrid` per display across snapshots so revision numbers and dirty rects stay meaningful.
- **Provider abstraction.** One `LlmProvider` trait with a streaming iterator of `Result<AgentAction, ProviderError>`; CLI providers get the prompt on stdin and the screenshots as attachments, run in an empty folder with their own tools off (see DECISIONS.md), and the parser supports non-streaming JSON responses as fallback.
- **Overlay never acts on the desktop.** The HUD only records the user's answer (`AllowAction`/`DenyAction`/`CancelCountdown`); `SafetyGate::confirm` still owns the decision, and unknown countdowns have no "Run Now". The "move mouse or press a key" hint appears only when `any_input_stops()` is armed.
- **Cancel is a stop channel.** Cancel, Stop and Esc set a latch made fresh for each run, which `StopSwitch` shows the gate through `StopMonitor::poll`; `Session::confirm` polls it until the last moment. The latch is not reported in `armed()`: Drive still needs a channel that works without the overlay. A stop during a hung model request ends the run when the next item arrives.
- **Plain Esc is not always available.** It is bound globally only during a run, and Hyprland refuses it. The countdown therefore names a key only once the compositor has bound it.
- **Takeover per mode.** Drive waits 1s for the user's hands, then any physical input stops it, the mouse on its way to Cancel included. Other modes need Esc twice. Both need the `input` group. During an open risky question physical takeover is relaxed (`begin_question`/`end_question`; double-Escape stays live) so answering does not stop the run; it re-arms before the final re-check. `Guarded` forwards these hooks and keeps keyboard released throughout a run.
- **Only the user's pen captures the pointer.** `click_through_for()` is false solely while `pen_active`; no agent mode captures input, and a run clears the pen. The HUD uses `OverlayInput::Regions`, canvases `OverlayInput::None`/`All`. Keys stay released throughout a run (including countdown and approval prompts) and must be requested again after.
- **Overlay state is Rune-free.** `state.rs` holds the reducer; Rune only lives in views/app. `Hub` locks with poison recovery so a panic cannot kill Stop/Cancel. State must survive calls made before surfaces exist (`Hub::sync` after attach).
- **Kite stays out of its screenshots.** Wayland has no per-surface exclusion, so `OverlayController::clear` draws every overlay surface transparent and waits until those frames are presented; no confirmation within 1s fails the capture. The guard restores them on drop. It shows as a short blink. The settings window is not covered, but cannot be open during a run.
- **Displays are snapshotted at launch.** Displays plugged in later get no canvas until the application restarts. Unmatched displays are logged and skipped.
- **Strokes are single-display.** Ink does not name its display, so `OverlayScene` tracks `ink_display`; drawing elsewhere errors until cleared, and ink is handed over once on submit.
- **Folding hides nothing the user must see.** Beside the orb, `talk()` in `hud.rs` shows the words heard, the step, the countdown and `HudState::reply` (how the last run ended). A typed request is never shown there.
- **One run at a time.** `Submit` is ignored while running or when prompt and ink are empty; mode cannot change while running; `TogglePen` is refused while running.
- **Honest limits today:** the app was tested on isolated, nested Hyprland and headless labwc, with one display and no physical input devices, real microphone or real provider. Without Hyprland there is no window identity, so Drive and Background refuse. Portal capture/remote-desktop sessions are only probed. macOS and Windows are stubs. The destructive classifier is label/keyword based. Memory files are loaded, not written automatically except explicit notes and timings.
