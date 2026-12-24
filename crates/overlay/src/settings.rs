//! The Settings window: a form over [`SettingsDraft`].

use crate::draft::{Field, ProviderKind, SettingsDraft, SttKind};
use crate::state::UiMsg;
use crate::theme::{self, ACCENT, DANGER, FIELD, LINE, MUTED, PANEL, TEXT, Weight};
use crate::{Hub, lock};
use kite_brain::config::{CliTool, Microphone, Position, Thinking};
use rune::{Cx, El, ScrollSpec, TextEdit, col, el, row, text, text_input};

pub const WINDOW: (f32, f32) = (640.0, 640.0);
const LABEL_WIDTH: f32 = 150.0;
const MODELS_HEIGHT: f32 = 200.0;

pub struct SettingsView {
    hub: Hub,
    draft: SettingsDraft,
    edits: [TextEdit; Field::ALL.len()],
}

impl SettingsView {
    pub fn new(hub: Hub) -> Self {
        let draft = lock(&hub.ui).settings.clone();
        let mut view = Self {
            hub,
            draft,
            edits: Default::default(),
        };
        view.fill();
        view
    }

    /// Drop unsaved edits.
    pub fn reload(&mut self) {
        self.draft = lock(&self.hub.ui).settings.clone();
        self.fill();
    }

    fn fill(&mut self) {
        self.edits = Field::ALL.map(|f| TextEdit::new(self.draft.get(f)));
    }

    pub fn close(&mut self) {
        self.hub.dispatch(UiMsg::CloseSettings);
    }

    fn save(&mut self) {
        if self.draft.is_valid() {
            self.hub
                .dispatch(UiMsg::SaveSettings(Box::new(self.draft.clone())));
            self.close();
        }
    }
}

pub fn view(s: &SettingsView, _: &mut Cx<SettingsView>) -> El {
    let form = col()
        .key("form")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(24.0)
        .gap(24.0)
        .scroll(ScrollSpec::default())
        .child(section("Model").children(model(s)))
        .child(section("Speech").children(speech(s)))
        .child(section("Overlay").child(labelled("Position", position(s))))
        .child(
            section("Limits")
                .child(field(s, Field::MaxTurns, "Maximum turns"))
                .child(field(s, Field::ImageMaxWidth, "Screenshot width")),
        )
        .child(
            section("Memory")
                .child(field(s, Field::MemoryDir, "Folder"))
                .child(labelled("Traces", traces(s))),
        );
    let footer = row()
        .w_full()
        .px(24.0)
        .py(14.0)
        .gap(8.0)
        .items_center()
        // On the right with the others: a tiled window's left corner is under the command bar.
        .child(el().grow(1.0))
        .child(
            theme::button("quit", "Quit Kite", Weight::Plain, true)
                .on_press(|s: &mut SettingsView| s.hub.dispatch(UiMsg::Quit)),
        )
        .child(el().w(16.0))
        .child(
            theme::button("cancel", "Cancel", Weight::Plain, true)
                .on_press(|s: &mut SettingsView| s.close()),
        )
        .child(
            theme::button("save", "Save", Weight::Primary, s.draft.is_valid())
                .on_press(|s: &mut SettingsView| s.save()),
        );
    col()
        .key("settings")
        .on_escape(|s: &mut SettingsView, _| s.close())
        .w_full()
        .h_full()
        .fill(PANEL)
        .child(form)
        .child(el().w_full().h(1.0).fill(LINE))
        .child(footer)
}

fn section(title: &'static str) -> El {
    col()
        .w_full()
        .gap(12.0)
        .child(text(title).font(theme::HEADING).color(TEXT))
}

fn model(s: &SettingsView) -> Vec<El> {
    let providers = ProviderKind::ALL.map(|kind| {
        let (key, label) = match kind {
            ProviderKind::OpenAiCompat => ("provider-openai", "OpenAI-compatible"),
            ProviderKind::Anthropic => ("provider-anthropic", "Anthropic"),
            ProviderKind::Cli(CliTool::Claude) => ("provider-claude", "Claude Code"),
            ProviderKind::Cli(CliTool::Codex) => ("provider-codex", "Codex"),
            ProviderKind::Cli(CliTool::OpenCode) => ("provider-opencode", "OpenCode"),
        };
        theme::choice(key, label, kind == s.draft.provider(), true).on_press(
            move |s: &mut SettingsView| {
                s.draft.set_provider(kind);
                s.fill();
                if let Some(tool) = kind.cli() {
                    s.hub.dispatch(UiMsg::ShowModels(tool));
                }
            },
        )
    });
    let mut rows = vec![
        labelled(
            "Provider",
            theme::choices("Provider", providers).shrink().flex_wrap(),
        ),
        field(s, Field::Model, "Model"),
    ];
    if let Some(tool) = s.draft.provider().cli() {
        rows.push(labelled("", models(s, tool)));
    }
    rows.push(labelled("Thinking", thinking(s)));
    if s.draft.shows(Field::BaseUrl) {
        rows.push(field(s, Field::BaseUrl, "Base URL"));
        rows.push(field(s, Field::KeyEnv, "API key variable"));
    }
    rows
}

fn thinking(s: &SettingsView) -> El {
    let levels = std::iter::once(None).chain(Thinking::ALL.map(Some));
    let options = levels.map(|level| {
        let (key, label) = match level {
            None => ("thinking-default", "Default"),
            Some(Thinking::Low) => ("thinking-low", "Low"),
            Some(Thinking::Medium) => ("thinking-medium", "Medium"),
            Some(Thinking::High) => ("thinking-high", "High"),
            Some(Thinking::XHigh) => ("thinking-xhigh", "Extra high"),
            Some(Thinking::Max) => ("thinking-max", "Max"),
        };
        theme::choice(key, label, level == s.draft.thinking, true)
            .on_press(move |s: &mut SettingsView| s.draft.thinking = level)
    });
    theme::choices("Thinking", options).shrink().flex_wrap()
}

/// The CLI's models that match what is typed in the field above. Choosing one fills it in.
fn models(s: &SettingsView, tool: CliTool) -> El {
    let typed = s.draft.get(Field::Model).trim();
    let note = |note: String, color| text(note).font(theme::SMALL).color(color);
    let found = match lock(&s.hub.ui).models.get(&tool) {
        None => return note("Looking for models".into(), MUTED),
        Some(Err(why)) => return note(why.clone(), DANGER),
        Some(Ok(found)) => found.clone(),
    };
    let matching = matching(&found, typed);
    if matching.is_empty() {
        let unlisted = format!("{} does not list this model", tool.program());
        return note(unlisted, MUTED);
    }
    let options = matching.into_iter().map(|name| {
        let chosen = name.clone();
        theme::choice(format!("model-{name}"), name, name == typed, true).on_press(
            move |s: &mut SettingsView| {
                s.draft.set(Field::Model, chosen.clone());
                s.fill();
            },
        )
    });
    theme::choice_list("Models", options)
        .max_h(MODELS_HEIGHT)
        .scroll(ScrollSpec::default())
}

/// Everything while the field is empty or names a model, so another one can be picked.
fn matching<'a>(models: &'a [String], typed: &str) -> Vec<&'a String> {
    let typed = typed.to_lowercase();
    let all = models.iter().any(|m| m.to_lowercase() == typed);
    let has_words = |m: &str| typed.split_whitespace().all(|word| m.contains(word));
    models
        .iter()
        .filter(|m| all || has_words(&m.to_lowercase()))
        .collect()
}

fn speech(s: &SettingsView) -> Vec<El> {
    let engines = SttKind::ALL.map(|kind| {
        let (key, label) = match kind {
            SttKind::HexCli => ("stt-hex", "Hex"),
            SttKind::OpenAiCompat => ("stt-openai", "OpenAI-compatible"),
            SttKind::Disabled => ("stt-off", "Off"),
        };
        theme::choice(key, label, kind == s.draft.stt(), true).on_press(
            move |s: &mut SettingsView| {
                s.draft.set_stt(kind);
                s.fill();
            },
        )
    });
    let mut rows = vec![labelled(
        "Transcription",
        theme::choices("Transcription", engines),
    )];
    if s.draft.shows(Field::SttModel) {
        rows.push(field(s, Field::SttModel, "Model"));
        rows.push(field(s, Field::SttBaseUrl, "Base URL"));
        rows.push(field(s, Field::SttKeyEnv, "API key variable"));
    }
    if s.draft.stt() != SttKind::Disabled {
        rows.push(labelled("Listen", listen(s)));
        rows.push(labelled("Microphone", microphone(s)));
    }
    rows
}

fn listen(s: &SettingsView) -> El {
    let options = [
        ("listen-held", "When asked", false),
        ("listen-always", "Always", true),
    ];
    let options = options.map(|(key, label, on)| {
        theme::choice(key, label, on == s.draft.hands_free, true)
            .on_press(move |s: &mut SettingsView| s.draft.hands_free = on)
    });
    let about = if s.draft.hands_free {
        "Everything said near the microphone runs. Say stop to end a run"
    } else {
        "Hold the hotkey, or press the microphone button"
    };
    explained(theme::choices("Listen", options), about)
}

fn position(s: &SettingsView) -> El {
    let options = [
        ("position-bottom", "Bottom", Position::Bottom),
        ("position-top", "Top", Position::Top),
    ];
    let options = options.map(|(key, label, at)| {
        theme::choice(key, label, at == s.draft.position, true)
            .on_press(move |s: &mut SettingsView| s.draft.position = at)
    });
    theme::choices("Position", options)
}

fn traces(s: &SettingsView) -> El {
    let options = [("traces-on", "Keep", true), ("traces-off", "Off", false)];
    let options = options.map(|(key, label, on)| {
        theme::choice(key, label, on == s.draft.traces, true)
            .on_press(move |s: &mut SettingsView| s.draft.traces = on)
    });
    explained(
        theme::choices("Traces", options),
        "Every run's screenshots and steps, only on this computer",
    )
}

fn explained(control: El, about: &'static str) -> El {
    col()
        .grow(1.0)
        .min_w(0.0)
        .gap(6.0)
        .items_start()
        .child(control)
        .child(text(about).font(theme::SMALL).color(MUTED).wrap())
}

fn microphone(s: &SettingsView) -> El {
    let chosen = s.draft.microphone.as_ref();
    let option = |label: String, microphone: Option<Microphone>| {
        let key = microphone
            .as_ref()
            .map_or("mic-default".into(), |m| format!("mic-{}", m.id));
        let selected = microphone.as_ref().map(|m| &m.id) == chosen.map(|m| &m.id);
        theme::choice(key, label, selected, true).on_press(move |s: &mut SettingsView| {
            s.draft.microphone = microphone.clone();
        })
    };
    let found = lock(&s.hub.ui).microphones.clone();
    let mut options = vec![option("System default".into(), None)];
    let connected = found.iter().flatten().flatten();
    options.extend(connected.map(|m| option(m.label().into(), Some(m.clone()))));
    // Keep a choice that is not there now: it may only be unplugged.
    if let Some(chosen) = chosen
        && !found.iter().flatten().flatten().any(|m| m.id == chosen.id)
    {
        let label = match found {
            Some(Ok(_)) => format!("{} (not connected)", chosen.label()),
            _ => chosen.label().into(),
        };
        options.push(option(label, Some(chosen.clone())));
    }
    let note = match found {
        None => Some(("Looking for microphones".into(), MUTED)),
        Some(Ok(_)) => None,
        Some(Err(why)) => Some((why, DANGER)),
    };
    col()
        .grow(1.0)
        .min_w(0.0)
        .gap(6.0)
        .child(theme::choice_list("Microphone", options))
        .children(note.map(|(note, color)| text(note).font(theme::SMALL).color(color)))
}

fn labelled(label: &'static str, control: El) -> El {
    row()
        .w_full()
        .items_start()
        .child(
            row()
                .w(LABEL_WIDTH)
                .h(36.0)
                .items_center()
                .child(text(label).font(theme::BODY).color(MUTED)),
        )
        .child(control)
}

fn field(s: &SettingsView, id: Field, label: &'static str) -> El {
    let placeholder = match id {
        Field::Model => "CLI default",
        Field::KeyEnv | Field::SttKeyEnv => "None",
        _ => "",
    };
    let problem = s.draft.problem(id);
    let input = text_input(&s.edits[id as usize], theme::BODY)
        .key(key(id))
        .label(label)
        .invalid(problem.is_some())
        .placeholder(placeholder, MUTED)
        .color(TEXT)
        .caret_color(ACCENT)
        .w_full()
        .on_edit(move |s: &mut SettingsView| &mut s.edits[id as usize])
        .on_input_change(move |s: &mut SettingsView, _| {
            s.draft.set(id, s.edits[id as usize].text.clone());
        })
        .on_submit(|s: &mut SettingsView, _| s.save());
    let mut control = col().grow(1.0).min_w(0.0).gap(6.0).child(
        row()
            .w_full()
            .h(36.0)
            .px(12.0)
            .items_center()
            .radius(8.0)
            .fill(FIELD)
            .border(1.0, if problem.is_some() { DANGER } else { LINE })
            .child(input),
    );
    if let Some(problem) = problem {
        control = control.child(text(problem).font(theme::SMALL).color(DANGER));
    }
    labelled(label, control)
}

fn key(field: Field) -> &'static str {
    match field {
        Field::Model => "field-model",
        Field::BaseUrl => "field-base-url",
        Field::KeyEnv => "field-key-env",
        Field::SttModel => "field-stt-model",
        Field::SttBaseUrl => "field-stt-base-url",
        Field::SttKeyEnv => "field-stt-key-env",
        Field::MaxTurns => "field-max-turns",
        Field::ImageMaxWidth => "field-image-width",
        Field::MemoryDir => "field-memory-dir",
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn typing_narrows_the_models_and_a_chosen_one_shows_them_all() {
        let models = ["zai/glm-5.4", "openai/gpt-6-luna", "opencode-go/gpt-6-luna"];
        let models = models.map(String::from);
        let count = |typed| super::matching(&models, typed).len();
        assert_eq!(count(""), 3);
        assert_eq!(count("LUNA go"), 1);
        assert_eq!(count("zai/glm-5.4"), 3);
        assert_eq!(count("sonnet"), 0);
    }
}
