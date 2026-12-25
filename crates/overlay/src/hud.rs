//! The floating command bar, its folded orb, and the destructive-action countdown.

use crate::state::{
    CountdownBanner, HudForm, HudState, LogEntry, PromptKind, Reply, Tone, UiMsg, UiState, Voice,
};
use crate::theme::{self, ACCENT, DANGER, FIELD, LINE, MUTED, PANEL, TEXT, Weight};
use crate::{Hub, lock};
use kite_brain::config::Position;
use kite_core::action::RunMode;
use kite_core::safety::TOO_SOON;
use rune::{
    Color, Cx, El, FileDialogOptions, Icon, LiveRegion, ScrollSpec, TextEdit, Tx, col, el, icon,
    row, text, text_input,
};
use std::time::Duration;

/// The HUD's fixed transparent surface. Only its panel takes clicks.
pub const SURFACE: (f32, f32) = (720.0, 480.0);
const WIDTH: f32 = 680.0;
/// How long recognised words stay over the folded orb.
const HEARD_SECS: f64 = 8.0;
/// How much of a reply one can read in a second.
const READ_CHARS: f64 = 15.0;
const REPLY_HEIGHT: f32 = 240.0;
/// A reply that may not fit takes the pointer, to scroll. Shorter ones let it through.
const LONG_REPLY: usize = 900;

const MODES: [(RunMode, &str, &str); 4] = [
    (RunMode::DryRun, "mode-dry-run", "Dry run"),
    (RunMode::Guide, "mode-guide", "Guide"),
    (RunMode::Background, "mode-background", "Background"),
    (RunMode::Drive, "mode-drive", "Drive"),
];

pub struct HudView {
    hub: Hub,
    prompt: TextEdit,
    /// The countdown or approval prompt on screen: its id, when it appeared and how long it runs.
    countdown: Option<(u64, f64, u64)>,
    approve_ready: bool,
    heard: Timed,
    reply: Timed,
}

/// Something beside the folded orb that goes away by itself.
#[derive(Clone, Copy, Default, PartialEq)]
struct Timed {
    /// Its id, and when it appeared.
    shown: Option<(u64, f64)>,
    up: bool,
}

impl Timed {
    /// Start the clock of a new `id`, and take it down after `secs`. Whether that changed it.
    fn follow(&mut self, id: Option<u64>, secs: f64, clock: f64, tx: &mut Tx) -> bool {
        let before = *self;
        if self.shown.map(|(shown, _)| shown) != id {
            self.shown = id.map(|id| (id, clock));
        }
        let left = self.shown.map_or(0.0, |(_, since)| since + secs - clock);
        self.up = left > 0.0;
        if self.up {
            tx.wake_after(Duration::from_secs_f64(left));
        }
        before != *self
    }
}

/// Long enough to notice a reply and read it.
fn reading_secs(text: &str) -> f64 {
    HEARD_SECS + text.chars().count() as f64 / READ_CHARS
}

impl HudView {
    pub fn new(hub: Hub) -> Self {
        let prompt = TextEdit::new(lock(&hub.ui).hud.prompt.clone());
        Self {
            hub,
            prompt,
            countdown: None,
            approve_ready: false,
            heard: Timed::default(),
            reply: Timed::default(),
        }
    }

    fn send(&mut self, msg: UiMsg) {
        self.hub.dispatch(msg);
    }
}

/// Follow prompt changes made elsewhere (a transcript, a submit) and count down.
pub fn poll(s: &mut HudView, clock: f64, tx: &mut Tx) -> bool {
    let (prompt, banner, heard, reply) = {
        let ui = lock(&s.hub.ui);
        let stale = (ui.hud.prompt != s.prompt.text).then(|| ui.hud.prompt.clone());
        let banner = ui
            .hud
            .countdown
            .as_ref()
            .map(|b| (b.id, b.kind, b.secs_left));
        let heard = Some(ui.hud.heard.id).filter(|id| *id > 0);
        let reply = ui.hud.reply.as_ref();
        let reply = reply.map(|r| (r.id, reading_secs(&r.text)));
        (stale, banner, heard, reply)
    };
    let (reply, reading) = reply.unzip();
    let mut changed = prompt.is_some()
        | s.heard.follow(heard, HEARD_SECS, clock, tx)
        | s.reply
            .follow(reply, reading.unwrap_or_default(), clock, tx);
    if let Some(prompt) = prompt {
        s.prompt = TextEdit::new(prompt);
    }
    let Some((id, kind, secs_left)) = banner else {
        s.countdown = None;
        if std::mem::replace(&mut s.approve_ready, false) {
            changed = true;
        }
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
    let too_soon = TOO_SOON.as_secs_f64();
    let ready = kind == PromptKind::Approval && elapsed >= too_soon;
    if s.approve_ready != ready {
        s.approve_ready = ready;
        changed = true;
    }
    let mut wake: Option<f64> = (left > 0).then(|| 1.0 - elapsed.fract());
    if kind == PromptKind::Approval && !ready {
        let unlock = (too_soon - elapsed).max(0.0);
        wake = Some(wake.map_or(unlock, |w| w.min(unlock)));
    }
    if let Some(wait) = wake
        && wait > 0.0
    {
        tx.wake_after(Duration::from_secs_f64(wait));
    }
    changed
}

pub fn view(s: &HudView, _: &mut Cx<HudView>) -> El {
    let ui = lock(&s.hub.ui);
    let top = ui.settings.position == Position::Top;
    let mut content = match ui.hud.form {
        HudForm::Orb => vec![orb(ui.hud.hands_free)],
        HudForm::Bar => vec![bar(s, &ui)],
    };
    if ui.hud.form == HudForm::Orb {
        content.extend(talk(s, &ui));
    }
    // From the edge of the screen inwards.
    if !top {
        content.reverse();
    }
    let surface = col().w_full().h_full().items_center().gap(10.0);
    let surface = if top {
        surface.pt(20.0)
    } else {
        surface.justify_end().pb(20.0)
    };
    surface
        .layer_opacity(theme::shown(&ui))
        .on_escape(|s: &mut HudView, _| s.send(UiMsg::Escape))
        .children(content)
}

/// What the bar would tell, beside the folded orb. Only its buttons take clicks: the app
/// beneath gets the rest.
fn talk(s: &HudView, ui: &UiState) -> Option<El> {
    let hud = &ui.hud;
    let words = (!hud.heard.words.is_empty() && (s.heard.up || s.reply.up || hud.running))
        .then(|| said(&hud.heard.words));
    let reply = hud.reply.as_ref().filter(|_| s.reply.up).map(reply);
    let now = match &hud.countdown {
        Some(banner) => Some(countdown(
            banner,
            ui.stop_keys.last(),
            ui.allow_key.as_ref(),
            s.approve_ready,
        )),
        None => hud.running.then(|| step(&hud.status)),
    };
    // During a run the reply is still the one to the request before.
    let rows = if hud.running {
        [reply, words, now]
    } else {
        [words, reply, now]
    };
    let mut rows = rows.into_iter().flatten();
    let mut panel = col()
        .key("talk")
        .role("group")
        .label("Kite")
        .max_w(WIDTH)
        .px(14.0)
        .py(12.0)
        .gap(10.0)
        .radius(14.0)
        .fill(PANEL)
        .border(1.0, LINE)
        .shadow(4.0, 16.0, theme::OUTLINE.alpha(0.45))
        .child(rows.next()?);
    // The reason to stop needs room beside the buttons, however short the words.
    if hud.countdown.is_some() {
        panel = panel.w(WIDTH);
    }
    for (row, key) in rows.zip(["talk-rule", "talk-rule-2"]) {
        panel = panel.child(rule(key)).child(row);
    }
    Some(panel)
}

/// Who is speaking, then what.
fn line(who: &'static str, i: &'static Icon, color: Color, content: El) -> El {
    row()
        .role("status")
        .label(who)
        .gap(10.0)
        .items_start()
        .child(
            row()
                .h(20.0)
                .items_center()
                .child(icon(i, 16.0).color(color)),
        )
        .child(content.shrink().min_w(0.0))
}

/// What Kite understood, so a misheard word is easy to notice.
fn said(words: &str) -> El {
    let words = text(format!("\u{201c}{words}\u{201d}"))
        .live_region(LiveRegion::Polite)
        .font(theme::BODY)
        .color(MUTED)
        .max_lines(3);
    line("You said", &theme::MIC, MUTED, words).key("heard")
}

fn reply(reply: &Reply) -> El {
    let (mark, color) = match reply.tone {
        Tone::Error => (DANGER, DANGER),
        Tone::Normal | Tone::You => (ACCENT, TEXT),
    };
    let words = text(reply.text.clone())
        .live_region(LiveRegion::Polite)
        .font(theme::BODY)
        .color(color)
        .wrap();
    let words = col()
        .key("reply-text")
        .max_h(REPLY_HEIGHT)
        .scroll(ScrollSpec::default())
        .child(words);
    let words = if reply.text.len() + 90 * reply.text.lines().count() > LONG_REPLY {
        words.hit()
    } else {
        words
    };
    line("Kite", &theme::KITE, mark, words)
        .key("reply")
        .w_full()
        .child(el().grow(1.0))
        .child(
            theme::icon_button("dismiss", "Dismiss", &theme::CLOSE, false)
                .size(24.0, 24.0)
                .hit()
                .on_press(|s: &mut HudView| s.send(UiMsg::DismissReply)),
        )
}

fn step(status: &LogEntry) -> El {
    let doing = text(status.text.clone())
        .live_region(LiveRegion::Polite)
        .font(theme::SMALL)
        .color(tone(status.tone))
        .truncate();
    line("Kite", &theme::KITE, ACCENT, doing).key("step")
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
    let top = ui.settings.position == Position::Top;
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
    let mut extras = Vec::new();
    if hud.log_open {
        extras.push((steps(hud), "steps-rule"));
    }
    if !hud.heard.words.is_empty() && !hud.log_open {
        extras.push((said(&hud.heard.words).w_full().px(4.0), "heard-rule"));
    }
    if let Some(banner) = &hud.countdown {
        extras.push((
            countdown(
                banner,
                ui.stop_keys.last(),
                ui.allow_key.as_ref(),
                s.approve_ready,
            ),
            "countdown-rule",
        ));
    }
    if hud.pen_active || strokes > 0 || (marks > 0 && !hud.running) {
        extras.push((ink_row(hud, strokes, marks).key("ink-row"), "ink-rule"));
    }
    // Keyed, so the prompt keeps its focus when a row beside it comes or goes.
    let prompt = prompt_row(s, hud, strokes).key("prompt-row");
    let modes = mode_row(hud, top).key("mode-row");
    // The prompt stays at the edge of the screen, and the rest grows inwards.
    if top {
        panel = panel.child(prompt).child(modes);
        for (extra, key) in extras {
            panel = panel.child(rule(key)).child(extra);
        }
        return panel;
    }
    for (extra, key) in extras {
        panel = panel.child(extra).child(rule(key));
    }
    panel.child(prompt).child(modes)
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

fn mode_row(hud: &HudState, top: bool) -> El {
    let modes = MODES.map(|(mode, key, label)| {
        theme::choice(key, label, mode == hud.mode, !hud.running)
            .on_press(move |s: &mut HudView| s.send(UiMsg::SetMode(mode)))
    });
    let steps_label = if hud.log_open {
        "Hide steps"
    } else {
        "Show steps"
    };
    let steps_icon = if hud.log_open == top {
        &theme::CHEVRON_UP
    } else {
        &theme::CHEVRON_DOWN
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

fn tone(tone: Tone) -> Color {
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

fn countdown(
    banner: &CountdownBanner,
    stop_key: Option<&String>,
    allow_key: Option<&String>,
    approve_ready: bool,
) -> El {
    let (title, hint, buttons) = match banner.kind {
        PromptKind::Countdown { input_stops } => {
            let cancel = stop_key.map_or("Cancel".into(), |key| format!("Cancel ({key})"));
            let title = match banner.secs_left {
                0 => "Running now".to_owned(),
                n => format!("Running in {n}"),
            };
            let hint = input_stops.then_some("Move the mouse or press any key to stop.");
            let buttons = row().gap(8.0).child(
                theme::button("countdown-cancel", cancel, Weight::Primary, true)
                    .hit()
                    .on_press(|s: &mut HudView| s.send(UiMsg::CancelCountdown)),
            );
            (title, hint, buttons)
        }
        PromptKind::Approval => {
            let allow = allow_key.map_or("Allow".into(), |key| format!("Allow ({key})"));
            let title = match banner.secs_left {
                0 => "Not approved".to_owned(),
                n => format!("Allow this? ({n}s)"),
            };
            let buttons = row()
                .gap(8.0)
                .child(
                    theme::button("approval-no", "Don't run", Weight::Primary, true)
                        .hit()
                        .on_press(|s: &mut HudView| s.send(UiMsg::DenyAction)),
                )
                .child(
                    theme::button(
                        "approval-yes",
                        allow,
                        Weight::Plain,
                        approve_ready && banner.secs_left > 0,
                    )
                    .hit()
                    .on_press(|s: &mut HudView| s.send(UiMsg::AllowAction)),
                );
            (title, Some("No answer cancels it."), buttons)
        }
    };
    let mut details = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .px(4.0)
        .child(text(title.clone()).font(theme::HEADING).color(DANGER))
        .child(
            text(banner.reason.clone())
                .font(theme::BODY)
                .color(TEXT)
                .max_lines(4),
        );
    if let Some(hint) = hint {
        details = details.child(text(hint).font(theme::SMALL).color(MUTED));
    }
    row()
        .key("countdown")
        .role("alertdialog")
        .label(title)
        .live_region(LiveRegion::Assertive)
        .w_full()
        .gap(12.0)
        .items_center()
        .child(details)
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

    fn start_countdown(hub: &Hub, input_stops: bool) {
        hub.change(|ui| {
            ui.apply_run_event(&RunEvent::CountdownStarted {
                secs: 5,
                reason: "Click".into(),
                input_stops,
            });
        });
    }

    fn start_approval(hub: &Hub) {
        hub.change(|ui| {
            ui.apply_run_event(&RunEvent::ApprovalAsked {
                secs: 60,
                reason: "Delete".into(),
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
    fn a_countdown_ticks_shows_input_hint_only_when_armed_and_cancels() {
        let (hub, intents, mut rt) = hud();
        start_countdown(&hub, false);
        frame(&mut rt, 0.0);
        assert_eq!(secs_left(&hub), Some(5));
        assert!(rt.find("countdown-run").is_none());
        let tree = rt.a11y_json();
        assert!(!tree.contains("Move the mouse or press any key to stop."));
        frame(&mut rt, 2.5);
        assert_eq!(secs_left(&hub), Some(3));

        // A second countdown starts its own clock and shows the hint when armed.
        start_countdown(&hub, true);
        frame(&mut rt, 0.0);
        assert_eq!(secs_left(&hub), Some(5));
        let tree = rt.a11y_json();
        assert!(tree.contains("Move the mouse or press any key to stop."));
        rt.click("countdown-cancel");
        frame(&mut rt, 0.1);
        assert_eq!(intents.try_recv(), Ok(UserIntent::CancelCountdown));
        assert_eq!(secs_left(&hub), None);
    }

    #[test]
    fn an_approval_prompt_waits_before_enabling_allow_and_lets_deny_work_immediately() {
        let (hub, intents, mut rt) = hud();
        start_approval(&hub);
        frame(&mut rt, 0.0);
        assert_eq!(secs_left(&hub), Some(60));
        rt.click("approval-yes");
        frame(&mut rt, 0.0);
        assert!(intents.try_recv().is_err());

        frame(&mut rt, 1.1);
        rt.click("approval-yes");
        frame(&mut rt, 0.1);
        assert_eq!(intents.try_recv(), Ok(UserIntent::AllowAction));
        assert_eq!(secs_left(&hub), None);

        start_approval(&hub);
        frame(&mut rt, 0.0);
        rt.click("approval-no");
        frame(&mut rt, 0.1);
        assert_eq!(intents.try_recv(), Ok(UserIntent::DenyAction));
        assert_eq!(secs_left(&hub), None);
    }

    #[test]
    fn a_reply_beside_the_orb_stays_long_enough_to_read_and_can_be_dismissed() {
        let (hub, _intents, mut rt) = hud();
        hub.dispatch(UiMsg::SetForm(HudForm::Orb));
        let finish = |rt: &mut Runtime<HudView>, words: &str| {
            hub.change(|ui| {
                ui.apply_run_event(&RunEvent::Done(words.into()));
                assert_eq!(ui.end_run(), None);
            });
            frame(rt, 0.0);
        };
        let up = |rt: &Runtime<HudView>| rt.find("reply").is_some();

        finish(&mut rt, "Done.");
        assert!(up(&rt));
        frame(&mut rt, 9.0);
        assert!(!up(&rt), "a short one is gone");

        finish(&mut rt, &"word ".repeat(100));
        frame(&mut rt, 30.0);
        assert!(up(&rt), "a long one is not");
        rt.click("dismiss");
        frame(&mut rt, 0.1);
        assert!(!up(&rt));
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
        start_countdown(&hub, false);
        frame(&mut rt, 0.1);
        press(&mut rt, Key::Text("a".into()));
        assert_eq!(lock(&hub.ui).hud.prompt, "a");
        press(&mut rt, Key::Escape);
        assert_eq!(intents.try_recv(), Ok(UserIntent::CancelCountdown));
    }
}
