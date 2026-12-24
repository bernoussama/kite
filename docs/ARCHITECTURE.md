# Architecture

Kite is a Rust workspace for a desktop voice, text and ink agent. Three crates exist today:
`kite-core` (OS-neutral model, ScreenGraph and safety gate), `kite-platform` (OS backends
behind core traits) and `kite`, a small CLI on top. No model, Rune runtime or overlay is
wired in yet; the CLI exercises observe, plan and doctor.

## System at a glance

```mermaid
flowchart LR
  CLI[kite CLI<br/>doctor / dry-run / stop] --> S[Session<br/>observe / step / confirm]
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
| CLI | `crates/app/src/main.rs` | `doctor` (capabilities, `--json`), `dry-run` (observe + sample plan, fake desktop with `--fake`), `stop` |
| Core types | `crates/core/src/{action,coords,os}.rs` | `AgentAction` / `Target` / `OverlayCmd`, normalised and global coordinates, OS traits (`ScreenCapture`, `Accessibility`, `InputInjector`, `StopMonitor`, `SttProvider`) and the `Platform` bundle |
| ScreenGraph | `crates/core/src/screen_graph.rs` | Snapshot tying window identity, display, redacted `AxTree` and 32×32 pixel tile hashes into one coherent view |
| SafetyGate | `crates/core/src/safety.rs` | The single decision point: mode rules, stop state, process/freshness checks, destructive confirmation tickets, and `Permit<T>` issuance |
| Session | `crates/core/src/session.rs` | Only path from `AgentAction` to a backend: `observe`, `step`, `confirm`; owns the gate and per-display tile grids |
| Annotations | `crates/core/src/annotation.rs` | Reader/writer for Hex Annotate `.hexannotation` v1 packages, preserving unknown fields |
| Fakes | `crates/core/src/fakes.rs` | Deterministic fake desktop/backend for offline workspace tests and `dry-run --fake` |
| Platform dispatch | `crates/platform/src/lib.rs`, `src/{stt,tool,unsupported}.rs` | Selects the OS module; shared tool lookup, STT placeholder (Hex CLI) and unsupported stubs |
| Linux backend | `crates/platform/src/linux/mod.rs` | Probes Wayland globals, Hyprland, AT-SPI and portals; chooses Hyprland / Wlroots / Portal / None; assembles `Platform` and `doctor` checks |
| Hyprland + capture | `crates/platform/src/linux/hyprland.rs`, `wayland.rs` | Displays/windows via `hyprctl`, pixels via `grim`; probe globals, connect Wayland sessions |
| Input injection | `crates/platform/src/linux/wayland.rs`, `keyboard.rs` | `zwlr_virtual_pointer_v1` pointer events; `zwp_virtual_keyboard_v1` with fixed US keymap, `wtype` fallback |
| Accessibility | `crates/platform/src/linux/atspi.rs` | AT-SPI tree read, password/secret flagging, action/value writes |
| Stop channels | `crates/platform/src/linux/stop.rs`, `private.rs`, `portal.rs` | Stop file (private dir, change detection), `SIGUSR1`, `/dev/input` takeover; portal probe + restore-token storage |
| Stubs | `crates/platform/src/macos/mod.rs`, `windows/mod.rs` | Compilable trait stubs returning unsupported |
| Live test harness | `scripts/live-wayland-test.sh`, `crates/platform/tests/live_wayland.rs`, `fixture.py` | Runs real GTK fixture inside throwaway headless labwc without touching the user's desktop |

## Request / data lifecycle

1. **Platform detection**: `detect_platform()` probes Wayland globals, Hyprland version, AT-SPI and
   portals, picks a backend (native capture + virtual pointer → Hyprland or Wlroots; else Portal;
   else None), and arms the stop monitor (default `TakeoverPolicy::AnyInput`).
2. **Observe**: `Session::observe()` captures displays, windows and the AT-SPI tree, then the
   frame. Retries up to 3 times until the window identity and bounds are unchanged before/after
   capture, so pixels and tree describe the same window. `AxTree::new` redacts secrets and
   `ScreenSnapshot::new` blacks out sensitive node bounds before hashing 32×32 tiles.
3. **Plan / propose**: the agent (today the CLI's sample plan) picks an `AgentAction` targeting a
   normalised point, global point or AT-SPI id from the snapshot it saw.
4. **Judge**: `Session::step` re-observes the current screen, gathers `GateContext` (seen vs now,
   armed channels, bound process, stop poll last, clock) and calls `SafetyGate::evaluate`.
5. **Verdict**:
   - DryRun → `Verdict::Plan` (destructive notes flagged, secrets hidden as character counts).
   - Mode/stop/process/staleness failure → `Refusal`.
   - Destructive action in a live mode → requires an armed stop channel, then returns
     `NeedsConfirmation` with a 5s ticket.
   - Otherwise → `Allowed` carrying a non-cloneable `Permit<InputOp>` or `Permit<AxOp>`.
6. **Execute**: `Session` hands the permit to the backend; only `InputInjector::inject` and
   `Accessibility::perform` accept permits. Overlay/Wait/Done are returned to the caller.
7. **Confirm** (destructive): `Session::confirm` sleeps until `ticket.ready_at` in 20ms polls,
   returning early on a stop, then re-observes and re-runs every check in `SafetyGate::confirm`
   before executing. The countdown applies in Background as well as Drive.

## Invariants & sharp edges

- **Permits are the safety boundary.** `Permit<T>` has a private constructor and is not
  `Clone`; only `safety.rs` mints it, and backends consume it. Never add a public constructor,
  `Clone`, or a backend method that takes raw `InputOp`/`AxOp`.
- **Session is the only action path.** Do not call a backend directly from a caller; `step` and
  `confirm` re-observe and poll stop immediately before deciding.
- **Secret handling is structural.** `AxTree::new` is the only constructor and redacts password
  roles/attributes and descendants; password text is never requested from AT-SPI. Sensitive
  bounds are blacked out in the frame *before* tile hashing. Changing capture order (tree after
  frame) or redaction logic can leak secrets into snapshots or the model.
- **Freshness guards.** Window identity/bounds, node bounds/role/name, focus, and the tile hash
  under a target point must match between `seen` and `now`; repainting one tile stales only
  targets on that tile. Coordinates must land on some display.
- **Countdown honesty.** A destructive countdown refuses if `armed` is empty (`NoStopChannel`).
  `confirm()` must re-run all permits checks, not just check elapsed time. The typed-text buffer
  joins text across actions (`su` + `do` is judged as `sudo`) and clears on Enter, so splitting a command cannot dodge
  classification.
- **Stop channels.** Stop file fires on *any* change since arming (old files do not block later
  runs); symlinks are refused. Physical input from `/dev/input` stops Drive by default; this is
  why `ydotool` must never be used (its events look physical). Virtual Wayland input does not
  appear in `/dev/input`.
- **Keyboard.** Native injection uses one fixed US XKB keymap; `wtype` is only for characters
  or keys that keymap lacks, fed over stdin. Keep it that way; `wtype` for everything breaks
  shortcuts by inventing keycodes per call.
- **Tile history.** `Session` keeps one `TileGrid` per display across snapshots. Every update
  hashes the whole frame; the kept grid is what gives tile revisions and the dirty rectangle,
  so dropping it would mark the whole frame dirty each time.
- **Honest limits today:** pointer/keyboard injection was live-tested on headless labwc, not on
  Hyprland itself. Portal capture/remote-desktop sessions are only probed, not implemented
  (backend returns `Unsupported`). macOS and Windows are stubs. The destructive classifier is
  label/keyword based and cannot recognise unlabelled controls. No model, Rune runtime or
  overlay process exists yet.
