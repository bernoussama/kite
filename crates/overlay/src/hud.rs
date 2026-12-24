//! The floating command bar, its folded orb, and the destructive-action countdown.

use crate::state::{CountdownBanner, HudForm, HudState, Tone, UiMsg, UiState, Voice};
use crate::theme::{self, ACCENT, DANGER, FIELD, LINE, MUTED, PANEL, TEXT, Weight};
use crate::{Hub, lock};
use kite_core::action::RunMode;
use rune::{
    Cx, El, FileDialogOptions, LiveRegion, ScrollSpec, TextEdit, Tx, col, el, icon, row, text,
    text_input,
};
use std::time::Duration;

/// The HUD's fixed transparent surface. Only its panel takes clicks.
pub const SURFACE: (f32, f32) = (720.0, 480.0);
const WIDTH: f32 = 680.0;
/// How long recognised words stay over the folded orb.
const HEARD_SECS: f64 = 8.0;

const MODES: [(RunMode, &str, &str); 4] = [
    (RunMode::DryRun, "mode-dry-run", "Dry run"),
    (RunMode::Guide, "mode-guide", "Guide"),
    (RunMode::Background, "mode-background", "Background"),
    (RunMode::Drive, "mode-drive", "Drive"),
];

pub struct HudView {
    hub: Hub,
    prompt: TextEdit,
    /// The countdown on screen: its id, when it appeared and how long it runs.
    countdown: Option<(u64, f64, u64)>,
    /// The words shown over the folded orb: their id and when they appeared.
    heard: Option<(u64, f64)>,
    heard_up: bool,
}

impl HudView {
    pub fn new(hub: Hub) -> Self {
        let prompt = TextEdit::new(lock(&hub.ui).hud.prompt.clone());
        Self {
            hub,
            prompt,
            countdown: None,
            heard: None,
            heard_up: false,
        }
    }

    fn send(&mut self, msg: UiMsg) {
        self.hub.dispatch(msg);
    }
}

/// Follow prompt changes made elsewhere (a transcript, a submit) and count down.
pub fn poll(s: &mut HudView, clock: f64, tx: &mut Tx) -> bool {
    let (prompt, banner, heard) = {
        let ui = lock(&s.hub.ui);
        let stale = (ui.hud.prompt != s.prompt.text).then(|| ui.hud.prompt.clone());
        let banner = ui.hud.countdown.as_ref().map(|b| (b.id, b.secs_left));
        (stale, banner, ui.hud.heard.id)
    };
    let mut changed = prompt.is_some() | show_heard(s, heard, clock, tx);
    if let Some(prompt) = prompt {
        s.prompt = TextEdit::new(prompt);
    }
    let Some((id, secs_left)) = banner else {
        s.countdown = None;
        return changed;
    };
    let (_, since, total) = *s.countdown.insert(match s.countdown {
        Some(current) if current.0 == id => current,
        _ => (id, clock, secs_left),
    });
    let elapsed = (clock - since).max(0.0);
    let left = total.saturating_sub(elapsed as u64);
    if left != secs_left {
        s.send(UiMsg::CountdownTick { secs_left: left });
        changed = true;
    }
    if left > 0 {
        tx.wake_after(Duration::from_secs_f64(1.0 - elapsed.fract()));
    }
    changed
}

/// Start the clock of new words, and take them down when it runs out.
fn show_heard(s: &mut HudView, id: u64, clock: f64, tx: &mut Tx) -> bool {
    let before = s.heard;
    if id > 0 && before.is_none_or(|(shown, _)| shown != id) {
        s.heard = Some((id, clock));
    }
    if let Some((_, since)) = s.heard
        && since + HEARD_SECS > clock
    {
        tx.wake_after(Duration::from_secs_f64(since + HEARD_SECS - clock));
    }
    let up = |heard: Option<(u64, f64)>| heard.is_some_and(|(_, t)| t + HEARD_SECS > clock);
    let was_up = std::mem::replace(&mut s.heard_up, up(s.heard));
    before != s.heard || was_up != s.heard_up
}

pub fn view(s: &HudView, _: &mut Cx<HudView>) -> El {
    let ui = lock(&s.hub.ui);
    let content = match ui.hud.form {
        HudForm::Orb => col()
            .items_center()
            .gap(10.0)
            .children(s.heard_up.then(|| bubble(&ui.hud.heard.words)))
            .child(orb(ui.hud.hands_free)),
        HudForm::Bar => bar(s, &ui),
    };
    col()
        .w_full()
        .h_full()
        .justify_end()
        .items_center()
        .pb(20.0)
        .layer_opacity(theme::shown(&ui))
        .on_escape(|s: &mut HudView, _| s.send(UiMsg::Escape))
        .child(content)
}

fn bubble(words: &str) -> El {
    said(words)
        .max_w(WIDTH)
        .px(14.0)
        .py(10.0)
        .radius(14.0)
        .fill(PANEL)
        .border(1.0, LINE)
        .shadow(4.0, 16.0, theme::OUTLINE.alpha(0.45))
}

/// What Kite understood, so a misheard word is easy to notice.
fn said(words: &str) -> El {
    row().key("heard").role("status").child(
        text(format!("\u{201c}{words}\u{201d}"))
            .live_region(LiveRegion::Polite)
            .font(theme::BODY)
            .color(TEXT)
            .max_lines(3),
    )
}

fn orb(listening: bool) -> El {
    el().key("orb")
        .role("button")
        .label("Open Kite")
        .help("Open Kite")
        .focusable(true)
        .focus_ring(2.0, 2.0, ACCENT)
        .hit()
        .size(52.0, 52.0)
        .center()
        .radius(26.0)
        .fill(PANEL)
        .hover(theme::HOVER)
        .border(1.0, LINE)
        .shadow(4.0, 16.0, theme::OUTLINE.alpha(0.45))
        .child(icon(&theme::KITE, 24.0).color(if listening { ACCENT } else { TEXT }))
        .on_press(|s: &mut HudView| s.send(UiMsg::SetForm(HudForm::Bar)))
}

fn bar(s: &HudView, ui: &UiState) -> El {
    let (hud, strokes, marks) = (&ui.hud, ui.scene.strokes.len(), ui.scene.annotations.len());
    let mut panel = col()
        .key("bar")
        .role("group")
        .label("Kite")
        .hit()
        .w(WIDTH)
        .padding(12.0)
        .gap(10.0)
        .radius(14.0)
        .fill(PANEL)
        .border(1.0, LINE)
        .shadow(6.0, 24.0, theme::OUTLINE.alpha(0.45));
    if hud.log_open {
        panel = panel.child(steps(hud)).child(rule("steps-rule"));
    }
    if !hud.heard.words.is_empty() && !hud.log_open {
        panel = panel
            .child(said(&hud.heard.words).w_full().px(4.0))
            .child(rule("heard-rule"));
    }
    if let Some(banner) = &hud.countdown {
        panel = panel
            .child(countdown(banner, ui.stop_keys.last()))
            .child(rule("countdown-rule"));
    }
    if hud.pen_active || strokes > 0 || (marks > 0 && !hud.running) {
        panel = panel
            .child(ink_row(hud, strokes, marks).key("ink-row"))
            .child(rule("ink-rule"));
    }
    // Keyed, so the prompt keeps its focus when a row above it comes or goes.
    panel
        .child(prompt_row(s, hud, strokes).key("prompt-row"))
        .child(mode_row(hud).key("mode-row"))
}

fn rule(key: &'static str) -> El {
    el().key(key).w_full().h(1.0).fill(LINE)
}

fn prompt_row(s: &HudView, hud: &HudState, strokes: usize) -> El {
    let ready = !s.prompt.text.trim().is_empty()
        || strokes > 0
        || (hud.voice != Voice::Off && !hud.hands_free);
    let voice = match hud.voice {
        _ if hud.hands_free => "Pause listening",
        Voice::Off => "Speak",
        Voice::Listening => "Stop listening",
        Voice::Transcribing => "Transcribing",
    };
    let action = if hud.running {
        theme::button("stop", "Stop", Weight::Plain, true)
            .on_press(|s: &mut HudView| s.send(UiMsg::Stop))
    } else {
        theme::button("run", "Run", Weight::Primary, ready)
            .on_press(|s: &mut HudView| s.send(UiMsg::Submit))
    };
    let field = text_input(&s.prompt, theme::BODY)
        .key("prompt")
        .label("What should Kite do?")
        .placeholder("What should Kite do?", MUTED)
        .color(TEXT)
        .caret_color(ACCENT)
        .w_full()
        .on_edit(|s: &mut HudView| &mut s.prompt)
        .on_input_change(|s: &mut HudView, _| s.send(UiMsg::SetPrompt(s.prompt.text.clone())))
        .on_submit(|s: &mut HudView, _| s.send(UiMsg::Submit));
    row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .h(36.0)
                .px(12.0)
                .items_center()
                .radius(8.0)
                .fill(FIELD)
                .child(field),
        )
        .child(
            theme::icon_button("voice", voice, &theme::MIC, hud.voice != Voice::Off)
                .disabled(hud.voice == Voice::Transcribing && !hud.hands_free)
                .on_press(|s: &mut HudView| s.send(UiMsg::ToggleVoice)),
        )
        .child(
            theme::icon_button("pen", "Draw on the screen", &theme::PEN, hud.pen_active)
                .disabled(hud.running)
                .opacity(if hud.running { 0.4 } else { 1.0 })
                .on_press(|s: &mut HudView| s.send(UiMsg::TogglePen)),
        )
        .child(action)
}

fn mode_row(hud: &HudState) -> El {
    let modes = MODES.map(|(mode, key, label)| {
        theme::choice(key, label, mode == hud.mode, !hud.running)
            .on_press(move |s: &mut HudView| s.send(UiMsg::SetMode(mode)))
    });
    let (steps_label, steps_icon) = if hud.log_open {
        ("Hide steps", &theme::CHEVRON_DOWN)
    } else {
        ("Show steps", &theme::CHEVRON_UP)
    };
    row()
        .w_full()
        .gap(4.0)
        .items_center()
        .child(theme::choices("Mode", modes))
        .child(
            text(hud.status.text.clone())
                .key("status")
                .live_region(LiveRegion::Polite)
                .font(theme::SMALL)
                .color(tone(hud.status.tone))
                .truncate()
                .grow(1.0)
                .min_w(0.0)
                .px(8.0),
        )
        .child(
            theme::icon_button("steps-toggle", steps_label, steps_icon, false)
                .expanded(hud.log_open)
                .on_press(|s: &mut HudView| s.send(UiMsg::ToggleLog)),
        )
        .child(
            theme::icon_button("settings", "Settings", &theme::GEAR, false)
                .disabled(hud.running)
                .opacity(if hud.running { 0.4 } else { 1.0 })
                .on_press(|s: &mut HudView| s.send(UiMsg::OpenSettings)),
        )
        .child(
            theme::icon_button("fold", "Fold", &theme::FOLD, false)
                .on_press(|s: &mut HudView| s.send(UiMsg::SetForm(HudForm::Orb))),
        )
}

fn tone(tone: Tone) -> rune::Color {
    match tone {
        Tone::Normal | Tone::You => MUTED,
        Tone::Error => DANGER,
    }
}

fn steps(hud: &HudState) -> El {
    let list = col()
        .key("steps")
        .role("log")
        .label("Steps")
        .w_full()
        .max_h(132.0)
        .gap(6.0)
        .px(4.0);
    if hud.log.is_empty() {
        return list.child(text("No steps yet").font(theme::SMALL).color(MUTED));
    }
    list.scroll(ScrollSpec { stick_bottom: true })
        .children(hud.log.iter().map(|entry| {
            let color = match entry.tone {
                Tone::Normal => MUTED,
                Tone::You => TEXT,
                Tone::Error => DANGER,
            };
            let text_of = match entry.tone {
                Tone::You => format!("You: {}", entry.text),
                _ => entry.text.clone(),
            };
            text(text_of)
                .font(theme::SMALL)
                .color(color)
                .wrap()
                .w_full()
        }))
}

/// Close the pen first: its canvas would cover the dialog.
fn open_annotation(s: &mut HudView, tx: &mut Tx) {
    s.send(UiMsg::TogglePen);
    let options = FileDialogOptions {
        title: "Open annotation".into(),
        ..Default::default()
    };
    // A `.hexannotation` package is a folder.
    tx.open_folder(options, |s: &mut HudView, answer, _| match answer {
        Ok(Some(package)) => s.send(UiMsg::Import(package)),
        Ok(None) => {}
        Err(e) => s
            .hub
            .change(|ui| ui.set_status(Tone::Error, format!("Cannot open a folder: {e}"))),
    });
}

fn ink_row(hud: &HudState, strokes: usize, marks: usize) -> El {
    let count = match (strokes, marks) {
        (0, _) if hud.pen_active => "Draw on the screen".to_owned(),
        (0, 1) => "1 guide mark".to_owned(),
        (0, n) => format!("{n} guide marks"),
        (1, _) => "1 mark".to_owned(),
        (n, _) => format!("{n} marks"),
    };
    let mut tools = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(text(count).font(theme::BODY).color(TEXT).grow(1.0).px(4.0));
    if strokes > 0 {
        tools = tools.child(
            theme::icon_button("undo", "Undo last mark", &theme::UNDO, false)
                .on_press(|s: &mut HudView| s.send(UiMsg::UndoStroke)),
        );
    }
    if strokes + marks > 0 {
        tools = tools.child(
            theme::button("clear-ink", "Clear", Weight::Plain, true)
                .on_press(|s: &mut HudView| s.send(UiMsg::ClearInk)),
        );
    }
    if hud.pen_active {
        tools = tools.child(
            theme::button("open-annotation", "Open annotation", Weight::Plain, true)
                .on_press(open_annotation),
        );
        tools = tools.child(
            theme::button("done-ink", "Done (Esc)", Weight::Plain, true)
                .on_press(|s: &mut HudView| s.send(UiMsg::TogglePen)),
        );
    }
    tools
}

fn countdown(banner: &CountdownBanner, stop_key: Option<&String>) -> El {
    let cancel = stop_key.map_or("Cancel".into(), |key| format!("Cancel ({key})"));
    let title = match (banner.secs_left, banner.approved) {
        (0, _) => "Running now".to_owned(),
        (n, true) => format!("Approved. Running in {n}"),
        (n, false) => format!("Running in {n}"),
    };
    let buttons = row()
        .gap(8.0)
        .child(
            theme::button("countdown-cancel", cancel, Weight::Primary, true)
                .on_press(|s: &mut HudView| s.send(UiMsg::CancelCountdown)),
        )
        .child(
            theme::button("countdown-run", "Run Now", Weight::Plain, !banner.approved)
                .on_press(|s: &mut HudView| s.send(UiMsg::RunNow)),
        );
    row()
        .key("countdown")
        .role("alertdialog")
        .label(title.clone())
        .live_region(LiveRegion::Assertive)
        .w_full()
        .gap(12.0)
        .items_center()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .px(4.0)
                .child(text(title).font(theme::HEADING).color(DANGER))
                .child(
                    text(banner.reason.clone())
                        .font(theme::BODY)
                        .color(TEXT)
                        .max_lines(4),
                ),
        )
        .child(buttons)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::UserIntent;
    use kite_brain::config::BrainConfig;
    use kite_brain::runner::RunEvent;
    use rune::{App, AppSpec, Env, Key, KeyEvent, Runtime};
    use std::sync::mpsc::Receiver;

    fn hud() -> (Hub, Receiver<UserIntent>, Runtime<HudView>) {
        let (hub, intents) = Hub::new(&BrainConfig::default(), Vec::new());
        let state = HudView::new(hub.clone());
        let spec = AppSpec {
            poll: Some(poll),
            ..AppSpec::without_init("hud", SURFACE, view)
        };
        let rt = App::new_with(spec, move || state).headless_runtime(SURFACE, Env::default());
        (hub, intents, rt)
    }

    fn start_countdown(hub: &Hub) {
        hub.change(|ui| {
            ui.apply_run_event(&RunEvent::CountdownStarted {
                secs: 5,
                reason: "Click".into(),
            });
        });
    }

    fn secs_left(hub: &Hub) -> Option<u64> {
        lock(&hub.ui).hud.countdown.as_ref().map(|c| c.secs_left)
    }

    fn frame(rt: &mut Runtime<HudView>, after: f64) {
        rt.update(|_, _| {});
        rt.frame(after);
    }

    #[test]
    fn a_countdown_ticks_and_run_now_approves_without_skipping_it() {
        let (hub, intents, mut rt) = hud();
        start_countdown(&hub);
        frame(&mut rt, 0.0);
        assert_eq!(secs_left(&hub), Some(5));
        frame(&mut rt, 2.5);
        assert_eq!(secs_left(&hub), Some(3));

        rt.click("countdown-run");
        frame(&mut rt, 0.1);
        assert_eq!(intents.try_recv(), Ok(UserIntent::ApproveCountdown));
        assert_eq!(secs_left(&hub), Some(3));

        // A second countdown starts its own clock.
        start_countdown(&hub);
        frame(&mut rt, 0.0);
        assert_eq!(secs_left(&hub), Some(5));
        rt.click("countdown-cancel");
        frame(&mut rt, 0.1);
        assert_eq!(intents.try_recv(), Ok(UserIntent::CancelCountdown));
        assert_eq!(secs_left(&hub), None);
    }

    fn press(rt: &mut Runtime<HudView>, key: Key) {
        rt.key(KeyEvent {
            key,
            mods: Default::default(),
        });
        frame(rt, 0.1);
    }

    #[test]
    fn a_countdown_leaves_the_prompt_focused_and_escape_still_cancels() {
        let (hub, intents, mut rt) = hud();
        frame(&mut rt, 0.0);
        rt.click("prompt");
        frame(&mut rt, 0.1);
        start_countdown(&hub);
        frame(&mut rt, 0.1);
        press(&mut rt, Key::Text("a".into()));
        assert_eq!(lock(&hub.ui).hud.prompt, "a");
        press(&mut rt, Key::Escape);
        assert_eq!(intents.try_recv(), Ok(UserIntent::CancelCountdown));
    }
}
