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

### 2026-12-24: Native wlr/Wayland backends first, portals probed only

- **Choice**: Choose Hyprland when native capture and virtual pointer globals are present, Wlroots without window identity, Portal when only portals exist, else None. Portal capture/remote-desktop sessions are only probed (restore-token storage exists) and return `Unsupported`.
- **Why**: Hyprland/wlroots is the first-class target; keeping portal scope to probing avoids shipping an untested consent/session flow while still reporting capability in `doctor`.
- **Rejected alternatives**: Blocking native backends on a full XDG portal implementation.
