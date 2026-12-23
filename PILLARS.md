# Kite — Intent & Locked Pillars

## Intent

1. **Goal:** Build a lightweight, cross-platform Rust + Rune desktop voice/text/ink agent (Annotate-to-Act + Guide + Background + Drive), first-class on Omarchy/Hyprland.
2. **Must not change:** Safe-by-default execution (Dry-run/Guide/Background never hijack pointer; Drive always has a working kill switch & destructive countdown; password fields are redacted; zero forced cloud lock-in).
3. **Done when:** On this Omarchy Hyprland laptop you can speak/type and draw on screen, run `doctor`, Dry-run, Guide (GPU highlights/arrows), Background (AT-SPI), and Drive (live control with instant stop) against any configured model + local Hex Parakeet STT, with cross-platform OS traits tested via fakes in CI.

## Locked Architecture Pillars

- **A1:** Standalone Rust + Rune workspace (`core`, `platform`, `brain`, `overlay`, `app`), keeping `core`/`platform`/`brain` Rune-free.
- **B2:** Annotate-to-Act (user draws/circles while speaking/typing; `.hexannotation` v1 compatible) + Guide overlay draws back.
- **C1:** Cross-platform OS traits with deterministic Fakes + Hyprland-native Linux backend (`hyprctl`, `ext_image_copy_capture`/`grim`, `zwlr_virtual_pointer_v1`, `zwp_virtual_keyboard_v1`/`wtype`, `xx_hotkey_manager_v1`, AT-SPI, physical-input takeover + stopfile + `SIGUSR1`) + XDG Portal fallback (`restore_token`) + compilable macOS/Windows trait modules.
- **D1:** Single-model Rust loop + ScreenGraph (32×32 tile hashes + AT-SPI `a`-IDs + password redaction + freshness guards) + multi-provider (OpenAI-compat/OpenRouter/Ollama/CLIProxy, Anthropic, `claude`/`codex` CLI) + local `hex transcribe --json` (Parakeet 0.6B) & OpenAI-compat STT.
- **Modes:** All 4 modes in v1 — `DryRun`, `Guide`, `Background` (AT-SPI only), `Drive` (live control + armed kill switch + 5s destructive countdown).
