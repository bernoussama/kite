# Decisions

Append-only log of non-obvious tradeoffs. New entries go at the bottom.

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
