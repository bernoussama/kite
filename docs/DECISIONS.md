# Decisions

Append-only log of non-obvious tradeoffs. New entries go at the bottom.

### 2026-12-24: Safety enforced by typed permits

- **Choice**: `Permit<T>` is constructible only inside `safety.rs` and is not `Clone`; `InputInjector::inject` and `Accessibility::perform` accept only permits. `Session` (`observe`/`step`/`confirm`) is the only path from an `AgentAction` to a backend. Destructive actions return `NeedsConfirmation` with a 5s countdown; `confirm()` re-runs every check, applies in Background as well as Drive, and requires an armed stop channel.
- **Why**: Makes it impossible for a caller or backend to bypass the gate by forgetting a check; a countdown without an interruptible stop channel would not be a safeguard.
- **Rejected alternatives**: Relying on callers to remember to call the gate before each backend call.

### 2026-12-24: Native virtual keyboard with fixed US keymap, wtype only as fallback

- **Choice**: Type through `zwp_virtual_keyboard_v1` using one fixed US XKB keymap; fall back to `wtype` only for characters/keys the keymap lacks (text over stdin).
- **Why**: `wtype` for everything uploads a new keymap on each call and assigns made-up keycodes, breaking shortcuts in GTK and apps that read physical keys.
- **Rejected alternatives**: `wtype` for all input. `ydotool`, because it needs a daemon and its uinput events look like physical input, which would trip the physical-input stop monitor.

### 2026-12-24: Three independent stop channels

- **Choice**: A stop file (fires on any change since arming, so an old request does not block later runs; symlinks refused), `SIGUSR1`, and physical input read from `/dev/input`. Any physical input stops Drive by default; `TakeoverPolicy::DoubleEscape` is an option.
- **Why**: Multiple independent kill switches cover lost files, processes without a terminal, and direct user takeover; arming-time baseline lets repeated runs work without manual cleanup.
- **Rejected alternatives**: Single stop mechanism; treating a pre-existing stop file as an active stop request.

### 2026-12-24: Redaction at the ScreenGraph boundary

- **Choice**: `AxTree::new` redacts password/secret nodes and descendants at construction; password text is never requested from AT-SPI; sensitive bounds are blacked out in the captured frame before tile hashing.
- **Why**: Structurally prevents secrets from entering model-visible snapshots or tile hashes instead of filtering them at use sites.
- **Rejected alternatives**: Filtering sensitive fields when formatting prompts or plans.
- **Known limit & open owner choice**: Because `Session::observe` queries AT-SPI for the focused window only while capturing the full display, blackout covers only AT-SPI-reported password fields in the focused window; secrets in other windows, apps without AT-SPI, or plain text (terminals, `.env` files, editors) stay in the JPEG sent to the provider. Default unconfigured `BrainConfig` uses local loopback `openai_compat` (`http://127.0.0.1:11434/v1`, `qwen2.5:7b`, empty `api_key_env`) and local `hex_cli` STT. Simplest fix (pillar change, awaiting owner decision): black out everything outside `window.bounds` inside `ScreenSnapshot::new` before the frame leaves `Session::observe`, with opt-in when full-display context is needed.

### 2026-12-24: Native wlr/Wayland backends first, portals probed only

- **Choice**: Choose Hyprland when native capture and virtual pointer globals are present, Wlroots without window identity, Portal when only portals exist, else None. Portal capture/remote-desktop sessions are only probed (restore-token storage exists) and return `Unsupported`.
- **Why**: Hyprland/wlroots is the first-class target; keeping portal scope to probing avoids shipping an untested consent/session flow while still reporting capability in `doctor`.
- **Rejected alternatives**: Blocking native backends on a full XDG portal implementation.

### 2026-12-24: Brain stays a thin client over Session

- **Choice**: The `AgentRunner` loop emits nothing directly; every `AgentAction` passes through `kite_core::session::Session::step`/`confirm` and the `SafetyGate`, even in fake/scripted runs. Stale refusals abort the remaining actions in that turn's batch and feed an explanation into the next turn.
- **Why**: Keeps the safety boundary structurally impossible to bypass from the brain or a provider, and prevents the model from spending a whole batch on a screen that already changed.
- **Rejected alternatives**: Letting the runner call injectors/accessibility directly in DryRun or fake modes, or continuing the batch after a stale refusal.

### 2026-12-24: Dual JPEG vision context with annotated strokes

- **Choice**: Send the model a clean scaled JPEG plus, only when ink exists, a second JPEG with numbered high-contrast polylines/badges and normalised stroke bbox metadata. Both derive from the already redacted ScreenGraph frame; password fields stay blacked out in both AX text and pixels.
- **Why**: Numbers map strokes to metadata without relying on model vision to trace raw lines, while the clean image avoids overlay clutter when annotation is not needed.
- **Rejected alternatives**: Sending only raw strokes or only an annotated image; drawing annotations over the unredacted capture.

### 2026-12-24: One streaming provider trait with non-streaming fallback

- **Choice**: All providers implement `LlmProvider::stream_turn` returning an iterator of `Result<AgentAction, ProviderError>`. SSE parsers (OpenAI `tool_calls`/content deltas, Anthropic `input_json_delta`) feed a brace-scanning protocol parser that emits actions incrementally; JSON bodies and CLI output fall back to whole-response parsing. Actions are collected per turn before execution, preserving batch semantics.
- **Why**: Uniform handling lets the runner emit `ActionPlanned` early for low first-action latency without committing to per-token control flow, and tolerates providers that ignore streaming.
- **Rejected alternatives**: Separate streaming and blocking provider traits; executing actions mid-stream before the turn output is complete.

### 2026-12-24: Markdown memory and timing history on disk

- **Choice**: Load `user.md`, `instructions.md`, `memory.md` with per-file/total byte caps into the system prompt, and append per-run timings to `history.jsonl` in the memory dir.
- **Why**: Plain files are inspectable and editable by the user, bounded so memory cannot silently bloat prompts, and timings expose STT/first-action/total latency.
- **Rejected alternatives**: Embedding memory in config or an opaque database; loading unbounded files.

### 2026-12-24: Overlay surfaces use Rune OverlaySpec (wlr-layer-shell)

- **Choice**: Canvases and the HUD are Rune `OverlaySpec` surfaces (`OverlayPlacement::FullScreen` for canvases, bottom edge `AboveOverlays` for the HUD), not `WindowOptions::overlay` windows.
- **Why**: At the pinned Rune revision (`60692252`), `WindowOptions::overlay` can neither position nor raise a window on Wayland, so on Hyprland it would behave as an ordinary window instead of a layer-shell overlay above other windows.
- **Rejected alternatives**: `WindowOptions::overlay`; ordinary windows without layer-shell.

### 2026-12-24: Run Now records approval but never skips the countdown

- **Choice**: The HUD's "Run Now" button sets `CountdownBanner.approved` and emits `UserIntent::ApproveCountdown`, but does not shorten or bypass the 5 second countdown. `SafetyGate::confirm` still refuses with `Refusal::CountdownRunning` until `ready_at`; the banner stays visible and Cancel keeps working until then.
- **Why**: The countdown is a safety invariant enforced by the gate; the overlay reports user intent and must not be able to weaken the gate's timing guarantee.
- **Rejected alternatives**: Letting the UI bypass or shorten the gate's countdown when the user clicks Run Now.

### 2026-12-24: One Rune-free reducer behind a shared hub drives the overlay

- **Choice**: All overlay state lives in `state.rs` (`UiState` with `update(UiMsg)` and `apply_run_event(RunEvent)`) with no Rune types, held behind a shared `Hub`; `OverlayController` drives it from any thread and forwards `UserIntent`s to the application. Only the user's pen enables canvas pointer capture (`click_through_for()`); no agent mode ever captures the pointer.
- **Why**: Keeps state testable and Rune-free ahead of UI wiring, lets agent threads update surfaces safely, and guarantees agent-driven modes cannot steal input from the desktop while still letting the user draw when they choose.
- **Rejected alternatives**: Rune-owned widget state or agent modes that capture the pointer; separate per-surface state copies.
