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

### 2026-12-24: Full-display capture stays, without focused-window blackout

- **Choice**: The model gets the whole captured display. Only fields the focused window's accessibility tree reports as secret are blacked out. Decided by the owner.
- **Why**: Annotate-to-Act often points at things outside the focused window. Secrets in other windows, in apps without AT-SPI or shown as ordinary text do reach the configured provider.
- **Rejected alternatives**: Blacking out everything outside the focused window; an opt-in flag for full-display capture.

### 2026-12-24: Cancel and Stop are a per-run stop channel that does not arm Drive

- **Choice**: The overlay's Cancel, Stop and Esc set a latch created for each run and wrapped around the platform's `StopMonitor`. `armed()` still lists only the other channels.
- **Why**: `Session::confirm` already polls that monitor until the action, so a cancel needs no second path, and an old cancel cannot reach the next run. A button in Kite's own window is not a kill switch if that window hangs, so it must not let Drive start.
- **Rejected alternatives**: A cancel method on `Session`; one global latch reset between runs.

### 2026-12-24: The countdown names only a key that is bound

- **Choice**: Kite asks for plain Esc during a run and always binds `Super+Alt+Escape`. The Cancel button shows whichever the compositor granted, or no key.
- **Why**: Hyprland 0.57.2 refuses plain Esc. A fixed "Cancel (Esc)" label was tested there, did nothing, and the destructive click ran.
- **Rejected alternatives**: Exclusive keyboard focus for the HUD, which would take keys from the app Drive types into; editing the user's Hyprland config.

### 2026-12-24: Clear the overlay for each screenshot and wait for the frame

- **Choice**: Draw the overlay transparent, wait until every surface's empty frame is presented, capture, restore on drop. Fail the capture if that is not confirmed within a second.
- **Why**: `exclude_from_capture` does nothing on Wayland, and a fixed delay would sometimes leak Kite into the picture. The cost is a visible blink per look.
- **Rejected alternatives**: Unmapping the surfaces, which loses focus and layer order; sleeping; masking Kite's area, which hides what is under it.

### 2026-12-24: Physical takeover depends on the mode

- **Choice**: Any key or mouse movement stops Drive, armed one second after Run. Guide, Background and Dry-run need Esc twice.
- **Why**: Only Drive shares the pointer with the user, who has just used the mouse to press Run.
- **Rejected alternatives**: Any input stopping every mode, which would end a Background run as soon as the user works on.

### 2026-12-24: Hotkeys through a vendored Hyprland protocol

- **Choice**: Vendor `xx-hotkey-v1.xml` and generate its client code, with the `Interface` tables written by hand.
- **Why**: The generated tables need `unsafe`, which the workspace forbids. The protocol gives press and release, which push-to-talk needs, without touching the user's config.
- **Rejected alternatives**: The GlobalShortcuts portal, which leaves the chords to the user's config; `hyprctl keyword bind`.

### 2026-12-24: Saving settings merges only changed keys

- **Choice**: `BrainConfig::save_changes` writes only values that differ from the config loaded before the edit, through a temporary file and rename, following a symlink to its target.
- **Why**: Environment overrides (`KITE_*`) stay temporary, hand-written comments and unknown keys survive, and a failed write does not truncate the user's config.
- **Rejected alternatives**: Serialising the whole config over the file (drops comments and unknown keys, makes env overrides permanent); writing in place.

### 2026-12-24: Microphones through cpal's PulseAudio host

- **Choice**: Enable cpal's `pulseaudio` feature, which prefers PulseAudio or `pipewire-pulse` and falls back to ALSA. Save the chosen source's id and name; report a missing one instead of using another.
- **Why**: ALSA lists plugins and raw cards that PipeWire holds busy, so it cannot fill a picker. The PulseAudio client is pure Rust and gives real names, stable ids and the default source. Recording from the wrong microphone unnoticed is worse than an error.
- **Rejected alternatives**: cpal's `pipewire` feature, which needs libpipewire and bindgen to build; calling `pactl`; reading the mute state, which cpal does not expose, so the message suggests checking it.

### 2026-12-24: Agent CLIs answer, only Kite acts

- **Choice**: Claude Code runs with `--tools ""` and no MCP servers; OpenCode with an agent that denies every permission, passed in `OPENCODE_CONFIG_CONTENT`; Codex with no shell, apps or plugins, `--ignore-user-config` and the read-only sandbox. Each gets the screenshots as attachments and runs in an empty folder.
- **Why**: Screen content is in the prompt, so a web page can address the model. A stand-in model that tried to run a command and write a file succeeded through OpenCode's default agent and through Codex as Kite used to start it (with the sandbox off in its config), past the safety gate. Before this, screenshots were only named by path, so Claude and Codex never received them.
- **Cost**: Codex ignores the user's default model and custom providers. OpenCode starts a private server each turn, and has no option to not save a session, so Kite chooses the session id and deletes it.
- **Rejected alternatives**: A separate `OPENCODE_DB`, which loses accounts stored in it; OpenCode's background service, which ignores the per-run agent.

### 2026-12-24: Speech runs without a click

- **Choice**: A transcript with words submits the prompt. Silence, an open Settings window or a run in progress submits nothing and keeps the words.
- **Why**: The owner asked for it. A misheard request still meets the mode, the countdown and Stop.
- **Rejected alternatives**: Filling the prompt and waiting for Run.

### 2026-12-24: Hands-free listening with a local voice detector

- **Choice**: `earshot`, a pure-Rust neural detector, decides on this machine what is speech. A sentence starts after 130 ms of voice, keeps the 400 ms before it, and ends after 1 s of silence.
- **Why**: Only speech should be transcribed. Twenty seconds each of typing, pink noise, white noise and a tone gave no sentence; three synthetic voices over each noise gave exactly one. Listening costs about 4% of one core.
- **Cost**: It acts on any voice it hears. It is off by default.
- **Rejected alternatives**: A loudness threshold, which cannot tell typing from talking; Silero, which needs the ONNX runtime; a wake word, until people talking nearby proves a problem.

### 2026-12-24: Traces of real use, kept on the machine

- **Choice**: Every overlay and command-line run leaves a trace in the memory folder, on by default, off with one setting, summed up by `kite traces`.
- **Why**: The owner wants to see what models struggle with, and a failure cannot be understood without the picture the model saw.
- **Cost**: The pictures show whatever was on the screen, and nothing deletes old ones.
- **Rejected alternatives**: Uploading them; keeping typed text; automatic deletion, until the size matters.

### 2026-12-24: "Done" needs a look at the result

- **Choice**: A `done` in the same reply as steps that act is not believed. Kite waits half a second, looks again and asks.
- **Why**: In 6 of the owner's 7 runs that acted, the model said done together with its last step, and twice the video it "played" was still paused.
- **Cost**: One more model turn per task, after the steps ran. A fast decision model is meant to take over this check.
- **Rejected alternatives**: Trusting the prompt alone; comparing pixels, which shows that something changed but not that it is right.

### 2026-12-24: A click may land on something that moves

- **Choice**: Changed pixels under a target are accepted if they were moving on their own when the model looked and still are, and the same element is there. The target's own 32-pixel tile has to move, not one beside it. Each look takes a second picture for this.
- **Why**: Every click on a playing video was refused as stale, at 6 to 10 seconds each. Requiring movement at both ends keeps refusing a page that was still loading.
- **Cost**: In an app that shows no controls, a click on a video is still refused, and so is one on a part of a video that stands still for a moment.
- **Rejected alternatives**: Accepting it without an element to compare, or when only a neighbouring tile moves: both let a click through onto a popup that had just covered the target; a tolerance for small changes, which a video exceeds.

### 2026-12-24: Accessibility is on only while Kite runs

- **Choice**: The overlay turns `org.a11y.Status.IsEnabled` on when it starts and off when it ends, if it was off before.
- **Why**: Browsers show no controls without it, which left the model with pixels only. The owner does not want it on otherwise, since apps do extra work for it.
- **Cost**: A browser started before Kite has to be restarted once to show its controls.
- **Rejected alternatives**: Leaving it on; asking the user to set it.

### 2026-12-24: The folded icon shows Kite's side too

- **Choice**: Beside the folded icon Kite shows its answer in full, errors, the current step and the countdown, not only the user's words. A countdown no longer opens the bar. The overlay sits at the bottom or the top of the screen.
- **Why**: The owner works with Kite folded and saw only their own transcription.
- **Cost**: An answer covers part of the app for 8 seconds plus a second per 15 characters. Clicks pass through its text, except in an answer long enough to scroll.
- **Rejected alternatives**: Desktop notifications, which would end up in the pictures sent to the model; opening the bar for each answer.

### 2026-12-25: Resolve targets before acting; judge risk as harmless, unknown or risky

- **Choice**: Every acting step resolves its landing first through one shared `Landing` value (`landing::point` over a settled AT-SPI hit test) used by the gate, history and trace. `Risk` is `Harmless` (runs), `Unknown` (5s Cancel-only countdown) or `Risky` (explicit Allow / Don't run, 60s timeout, silence is no, answers within 1s ignored). Any dialog button that is not a back-out label is `Risky`. When a covering element is not `Risky`, an aimed element behind it becomes `Landing::Unknown` rather than harmless. `Permit<T>` remains sealed behind `Cleared`.
- **Why**: Checking only keywords on the model's target missed what actually sits under the pointer, and a two-way safe/unsafe bit forced every uncertain target into either auto-run or the destructive flow. A countdown without a "Run Now" lets the user abort an unknown action without pretending it was approved; requiring a deliberate yes for risky actions (and rejecting too-soon answers meant for the previous screen) closes accidental clicks.
- **Rejected alternatives**: A binary destructive flag; clearing an occluded target as harmless; letting the HUD approve or shorten a countdown (removed); treating unknown targets as risky, which would train the user to click Allow on every uncertain click.

### 2026-12-25: AT-SPI hit testing settles on two agreeing answers

- **Choice**: Add `hit()` using `GetAccessibleAtPoint` and discard the first answer until two consecutive answers agree (bounded to 6 tries); read action names with `GetName(i)`; pass through `VISIBLE` non-`SHOWING` zero-area containers while preserving dialog/alert/chooser roles and never documents. On non-Hyprland wlroots sessions `covered()` returns `Unavailable`, so covering checks degrade to `Unknown`.
- **Why**: Chromium answers hit tests from the last painted frame and only then updates, so trusting one reply can name the wrong control. Zero-area containers with no `SHOWING` state are common in dialog stacks, but documents bypassing the walk would hide the whole page. A missing covering check must fail to `Unknown`, not `Harmless`.
- **Rejected alternatives**: Taking the first hit-test answer; calling `GetActions` for names; dropping all zero-area nodes.

### 2026-12-25: Relax physical takeover only during an open risky question

- **Choice**: During `Ask::Yes`, `begin_question`/`end_question` suspend single-input physical takeover (double-Escape and the stop file stay live, and `SYN_DROPPED` during pointer movement does not cancel the question); the hook re-arms before the final re-check and fresh observation, refusing `Stale(Stale::Landing)` if the landing changed. `Guarded` forwards the hooks so the overlay switch still sees Stop/Cancel. The keyboard remains released throughout a run, and the per-run `AnswerBox` is created in `Kite::begin` and cleared on `ApprovalAsked`.
- **Why**: A user reaching for the Allow button with the mouse would otherwise trip Drive's "any input stops" rule and cancel the very question they are answering, while leaving takeover off after the answer would defeat the stop guarantee. A stale landing must be refused because the screen may have changed while the question was open.
- **Rejected alternatives**: Disabling input takeover for the whole run; keeping physical input stopping during questions; trusting the pre-question landing.

### 2026-12-25: Typing and plain keys need a known field or terminal

- **Choice**: Typing or pressing a plain/Shift-only character key outside a known `Field` or recognized terminal class is at least `Unknown` (5s Cancel-only countdown), because single-key shortcuts can delete, archive, or trigger actions without a focused text field. Navigation keys, F1–F24 and other Ctrl/Alt chords stay `Harmless`, while `destructive_chord` still makes `Ctrl+Enter`, `Ctrl+W`, `Ctrl+Q`, `Alt+F4`, modified `Backspace`, and `Delete` (with or without modifiers) `Risky`. Enter/newline in sending fields (`message`, `chat`, `compose`, `mail`, `dm`, `say`, `whisper`, `caption`, `feedback`, `review`, plus phrases like `write email` or `reply to`) is `Risky`; search fields stay `Harmless` and generic fields `Unknown`. `ax_set_value` is `Unknown` on `Unknown` or non-field controls except `slider`/`spin button`. The dialog label rule applies to links and plain boxes as well as buttons, while dialog choices (check/radio, tabs, combo boxes, sliders, list/tree items, table cells and headers, menu choices) stay `Harmless`; risky-word checks now also cover long links/menu items, `clear` except input-ish targets, and 74 words + 15 phrases.
- **Why**: A plain character key can trigger a destructive shortcut when focus is on a link or unknown control; a message box can send on Enter; and dialog controls that only change local state should not demand an Allow. Long link/menu labels were wrongly exempt from keyword checks by the short-label rule.
- **Known limit**: The word list is English-only (`"Supprimer"`, `"Envoyer"`, `"Publier"` remain `Harmless`); non-English labels still rely on target/landing checks and the countdown/approval flow.
- **Rejected alternatives**: Treating all keys as harmless outside fields; treating every Enter in any field as risky; requiring Allow for every dialog checkbox.

### 2026-12-25: Refocus under focus-follows-mouse with Hyprland Lua dispatch

- **Choice**: After a risky `Yes`, `Session` calls `ScreenCapture::focus` for the window the question was shown over, after physical takeover re-arms and before re-observation/re-check. Hyprland tries `hl.dsp.focus({ window = "address:..." })` through `hyprctl dispatch` and falls back to classic `focuswindow`; it checks a hex address, process identity, bounds and active-workspace visibility, and skips refocus if a newer window overlaps the target (floating or tiled). `Workspace::id` uses `#[serde(default)]` because Hyprland 0.57.2 omits `"id"` on inactive `specialWorkspace`, affecting both `focus` and `covered`.
- **Why**: Under focus-follows-mouse, moving the pointer to Allow can focus a sibling window; re-checking and typing into the wrong window would be dangerous. Refusing to raise over an overlapping newer window preserves the user's view and avoids stealing focus after the screen changed.
- **Rejected alternatives**: Never refocusing (then the stale check fails or the action lands on another window); blindly raising the window; assuming `specialWorkspace.id` is always present.

### 2026-12-25: A temporary Allow hotkey answers risky questions

- **Choice**: Add `HotkeyConfig::allow` (default `Super+Alt+Y`), bound only while a risky `Ask::Yes` question is open and shown as `Allow (Super+Alt+Y)` via `UiState::allow_key`/`OverlayController::allow_key`. It obeys the same 1s `TOO_SOON` guard and ignores a late `HotkeyEvent::Bound` after the prompt closed; the HUD button remains the fallback.
- **Why**: Lets keyboard users answer a risky question without moving the pointer, which under focus-follows-mouse can change focus; keeping it bound only during the prompt avoids an always-on approval key.
- **Rejected alternatives**: Permanently binding the Allow chord; letting the hotkey bypass `TOO_SOON`; binding plain Enter as Allow.

### 2026-12-26: French risky words with accent-folded token matching

- **Choice**: Add French risky words and 2–4 word phrases to `crates/core/src/safety.rs`, with dependency-free `tokens()` folding (lowercase, NFC/NFD combining-mark removal, `œ`→`oe`, `æ`→`ae`) reused by `risky_word`, `is_sending_field`, `is_search`, `backs_out` and `command_word`. `effacer`/`clear` is risky except when clearing a search/filter/query/input/text target. Ambiguous French words (`poster`, `tweeter`) stay out of the unqualified single-word list so English labels such as `"Movie poster"` and `"Audio tweeter"` stay harmless, while matching as whole labels (`"Poster"`, `"Tweeter"`) or French phrases (`"Poster maintenant"`, `"J'achète"`, `"Je confirme"`, etc.).
- **Why**: French labels, accents (NFC, NFD, uppercase, ligatures) and conjugated button text must trigger the same explicit approval as English ones without adding a Unicode dependency or flagging harmless English labels.
- **Rejected alternatives**: Adding a Unicode normalization crate; normalizing input only at call sites; putting `"poster"` or `"tweeter"` in the unqualified single-word list.

### 2026-12-27: Keys may follow Kite's own step into a field

- **Choice**: When a `type_text` or `key_chord` is refused because the keyboard focus moved, and an earlier step of the same batch ran, Kite waits for the screen to stand still, looks again, and judges the keys against that look if the window is the same and the focus is in an editable field. Clicks, scrolls, drags and AT-SPI actions are still judged against the screen the model saw. The risk gate runs as before.
- **Why**: In local traces 15 of 29 stale refusals followed Kite's own step. Each cost a model turn of about 5.5 s. A click into a field followed by typing is the clearest case.
- **Cost**: The model has not seen the field the keys go into.
- **Rejected alternatives**: Re-grounding on any focus move in the same window (would recover 8 of the 15 instead of 2, but lets keys follow focus anywhere the model never looked); crossing to another window (5 of the 15); settling between every step (about 0.4 s on each of 127 steps to save two turns).
- **Credit**: Settle, then re-locate is taken from [Skybleed](https://github.com/ribelo/skybleed) (MIT).

### 2026-12-27: Stop when steps have no effect or go in circles

- **Choice**: After a turn that acted, Kite waits for the screen to stand still (300 ms unchanged, at most 2 s) before the next look. If pixels, window and elements are exactly as before, the model is told. Three such turns in a row end the run (`no_effect`). The same steps on the same screen leading to the same screen twice end it too (`loop_detected`).
- **Why**: An executed action counted as progress even when nothing happened, so `MAX_CONSECUTIVE_STALLS` never caught a dead click. Replayed on local traces, the loop rule fires in 2 of 33 runs, both of which failed anyway after 7 and 3 more turns.
- **Cost**: Up to 2 s after each acting turn on a screen with video, and a blink of the overlay for each capture. A step whose effect cannot be seen, such as a global media key pressed twice, stops the run. A blinking caret or a clock hides a dead step.
- **Rejected alternatives**: Masking changing tiles (more code, and it can hide a real one-character effect); stopping at the first unchanged screen.
- **Credit**: `NoEffect` and `LoopDetected` are taken from Skybleed.
