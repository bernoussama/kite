//! What an action would really touch, worked out once, right before it runs. The gate, the
//! history and the trace all use this one value.

use crate::action::{AgentAction, Target};
use crate::coords::GlobalPt;
use crate::safety::{locate, risky_word};
use crate::screen_graph::{AxNode, AxTree, ScreenSnapshot};
use serde::Serialize;

/// How often to ask what is on top before giving up on two equal answers.
const ASKS: usize = 6;
/// Longer than this, a text is something to read, not the label of something to press.
const LABEL_WORDS: usize = 6;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Landing {
    On(Spot),
    /// Why Kite cannot tell.
    Unknown(String),
}

/// Something with a name the user could read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Spot {
    /// In the snapshot the decision rests on, when it is listed there.
    pub id: Option<String>,
    pub kind: Kind,
    pub role: String,
    /// Its own name, or the words in it when it has none.
    pub name: String,
    /// It sits in a dialog.
    pub dialog: bool,
    pub secret: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Button,
    /// Any other control: a menu item, a link, a tab.
    Control,
    /// Takes text.
    Field,
    Text,
}

impl std::fmt::Display for Landing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::On(spot) => spot.fmt(f),
            Self::Unknown(why) => write!(f, "something unknown ({why})"),
        }
    }
}

impl std::fmt::Display for Spot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const SHOWN: usize = 60;
        let mut name: String = self.name.chars().take(SHOWN).collect();
        if name.len() < self.name.len() {
            name.push('…');
        }
        if name.is_empty() {
            write!(f, "an unnamed {}", self.role)
        } else {
            write!(f, "{} {name:?}", self.role)
        }
    }
}

impl Spot {
    /// Short enough to say what pressing it does.
    pub(crate) fn is_label(&self) -> bool {
        self.name.split_whitespace().count() <= LABEL_WORDS
    }
}

fn kind(node: &AxNode) -> Option<Kind> {
    let role = node.role.to_lowercase();
    Some(match role.as_str() {
        "button" | "push button" | "toggle button" | "push button menu" | "split button" => {
            Kind::Button
        }
        "menu item"
        | "check menu item"
        | "radio menu item"
        | "tearoff menu item"
        | "check box"
        | "radio button"
        | "switch"
        | "page tab"
        | "link"
        | "combo box"
        | "slider"
        | "spin button"
        | "icon"
        | "list item"
        | "tree item"
        | "table cell"
        | "table column header"
        | "table row header"
        | "column header"
        | "row header" => {
            // An editable combo box is an address or search bar.
            if node.editable {
                Kind::Field
            } else {
                Kind::Control
            }
        }
        "entry" | "password text" | "textbox" | "editbar" | "terminal" => Kind::Field,
        _ if node.editable => Kind::Field,
        _ => return None,
    })
}

/// These hold other things too, so they describe a press on themselves only.
fn holds_others(node: &AxNode) -> bool {
    ["list item", "tree item", "table cell"].contains(&node.role.to_lowercase().as_str())
}

fn is_text(node: &AxNode) -> bool {
    matches!(
        node.role.to_lowercase().as_str(),
        "static"
            | "label"
            | "paragraph"
            | "heading"
            | "text"
            | "caption"
            | "image"
            | "block quote"
            | "footnote"
            | "content insertion"
            | "content deletion"
            | "description term"
            | "description value"
            | "mark"
            | "tool tip"
    )
}

/// Known terminal emulators, which expose no focused text-field node over AT-SPI.
fn is_terminal_class(class: &str) -> bool {
    matches!(
        class.to_lowercase().as_str(),
        "alacritty"
            | "foot"
            | "footclient"
            | "kitty"
            | "ghostty"
            | "com.mitchellh.ghostty"
            | "wezterm"
            | "org.wezfurlong.wezterm"
            | "org.gnome.terminal"
            | "gnome-terminal"
            | "konsole"
            | "org.kde.konsole"
            | "xterm"
            | "uxterm"
            | "urxvt"
            | "st"
            | "rio"
            | "tilix"
            | "terminator"
            | "xfce4-terminal"
    )
}

/// Dialogs and alerts, matching AT-SPI's dialog/alert/chooser roles.
fn is_dialog(node: &AxNode) -> bool {
    matches!(
        node.role.to_lowercase().as_str(),
        "dialog" | "alert" | "file chooser" | "color chooser" | "font chooser"
    )
}

/// The name, or the text of something that is not a field: what a field holds is the user's.
fn words(node: &AxNode) -> String {
    let text = if node.name.trim().is_empty() && !node.editable {
        node.value.as_deref().unwrap_or_default()
    } else {
        &node.name
    };
    // Stands for an embedded element.
    text.replace('\u{fffc}', " ").trim().to_owned()
}

/// Read one spot from the element on top of it and everything around that, innermost first.
/// `listed` is the tree the element may also be in.
fn read(chain: &[&AxNode], listed: &AxTree) -> Landing {
    let Some(top) = chain.first() else {
        return Landing::Unknown("nothing is there".into());
    };
    let dialog = chain.iter().any(|n| is_dialog(n));
    let secret = chain.iter().any(|n| n.sensitive);
    let id = |n: &AxNode| listed.get(&n.id).map(|n| n.id.clone());
    let on = |n: &AxNode, kind, name| {
        Landing::On(Spot {
            id: id(n),
            kind,
            role: n.role.clone(),
            name,
            dialog,
            secret,
        })
    };
    if secret {
        return on(top, Kind::Field, words(top));
    }
    let control = chain.iter().enumerate().find_map(|(depth, n)| {
        let kind = kind(n)?;
        (depth == 0 || !holds_others(n)).then_some((depth, *n, kind))
    });
    if let Some((depth, control, kind)) = control {
        let mut name = words(control);
        if name.is_empty() && kind != Kind::Field {
            // What it shows instead, whether the tree lists that or only the hit test found it.
            let inside = listed
                .children(&control.id)
                .chain(chain[..depth].iter().copied());
            let mut found: Vec<String> = inside.map(words).filter(|w| !w.is_empty()).collect();
            found.dedup();
            name = found.join(" ");
        }
        return if name.is_empty() && kind != Kind::Field {
            Landing::Unknown(format!("an unnamed {}", control.role))
        } else {
            on(control, kind, name)
        };
    }
    let text = words(top);
    if text.is_empty() {
        return Landing::Unknown(format!("an unnamed {}", top.role));
    }
    let spot = on(top, Kind::Text, text);
    match &spot {
        // Some pages make a button out of a plain box, and only its words give it away.
        Landing::On(s)
            if is_text(top)
                || (s.is_label()
                    && (risky_word(&s.name).is_some()
                        || (s.dialog && !crate::safety::backs_out(&s.name)))) =>
        {
            spot
        }
        _ => Landing::Unknown(format!("only a {}", top.role)),
    }
}

/// A node and everything around it, innermost first.
fn chain<'a>(tree: &'a AxTree, id: &str) -> Vec<&'a AxNode> {
    let mut found: Vec<&AxNode> = Vec::new();
    let mut at = tree.get(id);
    // Bounded by the node count, so a cyclic tree still ends.
    while let Some(node) = at.filter(|_| found.len() < tree.nodes().len()) {
        found.push(node);
        at = node.parent.as_deref().and_then(|p| tree.get(p));
    }
    found
}

/// The element `id` of `tree`, if it is a menu with a name, as in a menu bar.
fn named_menu(tree: &AxTree, id: &str) -> Option<Landing> {
    let chain = chain(tree, id);
    let menu = chain
        .first()
        .filter(|n| n.role.eq_ignore_ascii_case("menu"))?;
    let name = words(menu);
    (!name.is_empty() && !menu.sensitive).then(|| {
        Landing::On(Spot {
            id: Some(menu.id.clone()),
            kind: Kind::Control,
            role: menu.role.clone(),
            name,
            dialog: chain.iter().any(|n| is_dialog(n)),
            secret: false,
        })
    })
}

/// Read a spot from an element of `tree`.
fn element(tree: &AxTree, id: &str) -> Landing {
    read(&chain(tree, id), tree)
}

/// Read a spot from a hit test: `hit` lists the element on top first, then what it is in.
/// `aimed` is the element the model named, which something else may cover.
fn point(hit: Result<AxTree, String>, aimed: Option<&str>, now: &AxTree) -> Landing {
    let hit = match hit {
        Ok(hit) => hit,
        Err(why) => return Landing::Unknown(why),
    };
    let chain: Vec<&AxNode> = hit.nodes().iter().collect();
    let found = read(&chain, now);
    let Some(aimed) = aimed.filter(|id| chain.iter().all(|n| n.id != **id)) else {
        return found;
    };
    match (&found, element(now, aimed)) {
        // The same control, reached through another part of it.
        (Landing::On(a), Landing::On(b)) if (&a.role, &a.name) == (&b.role, &b.name) => found,
        // Whatever covers it, this stays the risk to ask about.
        (Landing::On(_), _)
            if matches!(crate::safety::press(&found), crate::safety::Risk::Risky(_)) =>
        {
            found
        }
        (Landing::On(a), _) => Landing::Unknown(format!("{a} is on top of {aimed}")),
        (Landing::Unknown(_), _) => found,
    }
}

/// Ask until two answers in a row agree. The first is not trusted: Chromium answers from what
/// it last drew, and only then looks. `pause` says whether to go on.
fn settle(mut ask: impl FnMut() -> Landing, mut pause: impl FnMut() -> bool) -> Landing {
    ask();
    let mut last = None;
    for _ in 1..ASKS {
        if !pause() {
            break;
        }
        let answer = ask();
        if last.as_ref() == Some(&answer) {
            return answer;
        }
        last = Some(answer);
    }
    Landing::Unknown("it keeps changing".into())
}

/// Everything `action` would touch: both ends of a drag, one spot for a press, the focused
/// element for a key that presses it, and nothing for the rest.
pub(crate) fn resolve(
    action: &AgentAction,
    seen: &ScreenSnapshot,
    now: &ScreenSnapshot,
    mut hit: impl FnMut(GlobalPt) -> Result<AxTree, String>,
    mut pause: impl FnMut() -> bool,
) -> Vec<Landing> {
    let mut at = |target: &Target| {
        let p = match locate(target, seen) {
            Ok(p) => p,
            Err(why) => return Landing::Unknown(why.to_string()),
        };
        if !now.window.as_ref().is_some_and(|w| w.bounds.contains(p)) {
            return Landing::Unknown("it is outside the window".into());
        }
        let aimed = match target {
            Target::AxId(id) => Some(id.as_str()),
            _ => None,
        };
        settle(|| point(hit(p), aimed, &now.tree), &mut pause)
    };
    let focused = || match now.tree.focused() {
        Some(node) => element(&now.tree, &node.id),
        None if now.tree.nodes().is_empty()
            && now
                .window
                .as_ref()
                .is_some_and(|w| is_terminal_class(&w.class)) =>
        {
            let class = now.window.as_ref().map_or("", |w| w.class.as_str());
            Landing::On(Spot {
                id: None,
                kind: Kind::Field,
                role: "terminal".into(),
                name: class.to_owned(),
                dialog: false,
                secret: false,
            })
        }
        None => Landing::Unknown("no control has the keyboard".into()),
    };
    match action {
        AgentAction::Click { target, .. } => vec![at(target)],
        AgentAction::Drag { from, to } => vec![at(from), at(to)],
        // Invoking a menu by its id opens that menu. A click at a point of one stays
        // unknown, as it may land on an item the menu does not tell of.
        AgentAction::AxInvoke { id, .. } => {
            let found = element(&now.tree, id);
            let menu = (found == Landing::Unknown("only a menu".into()))
                .then(|| named_menu(&now.tree, id));
            vec![menu.flatten().unwrap_or(found)]
        }
        AgentAction::AxSetValue { id, .. } => vec![element(&now.tree, id)],
        AgentAction::KeyChord { .. } | AgentAction::TypeText { .. } => vec![focused()],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::MouseButton;
    use crate::screen_graph::TileGrid;

    fn node(id: &str, parent: Option<&str>, role: &str, name: &str) -> AxNode {
        AxNode {
            id: id.into(),
            parent: parent.map(Into::into),
            role: role.into(),
            name: name.into(),
            ..AxNode::default()
        }
    }

    fn hit(chain: &[(&str, &str)]) -> Landing {
        let nodes = chain.iter().enumerate();
        let nodes = nodes.map(|(i, (role, name))| node(&format!("h{i}"), None, role, name));
        point(
            Ok(AxTree::new(nodes.collect(), false)),
            None,
            &AxTree::default(),
        )
    }

    fn name(landing: &Landing) -> Option<(Kind, &str)> {
        match landing {
            Landing::On(spot) => Some((spot.kind, &spot.name)),
            Landing::Unknown(_) => None,
        }
    }

    #[test]
    fn a_spot_is_the_control_around_it_or_text_and_never_a_container() {
        let button = hit(&[("image", ""), ("static", "Post"), ("button", "")]);
        assert_eq!(name(&button), Some((Kind::Button, "Post")));
        let text = hit(&[("static", "A long story"), ("article", "")]);
        assert_eq!(name(&text), Some((Kind::Text, "A long story")));
        // A box that only its words make a button.
        let boxed = hit(&[("section", "Delete"), ("document web", "Mail")]);
        assert_eq!(name(&boxed), Some((Kind::Text, "Delete")));
        for unknown in [
            &[("document web", "Mail")][..],
            &[("section", "Your inbox"), ("document web", "Mail")],
            &[("button", ""), ("document web", "Mail")],
            // An icon without a name is not described by the row it is in.
            &[("section", ""), ("list item", "Invoice 3")],
            &[],
        ] {
            assert_eq!(name(&hit(unknown)), None, "{unknown:?}");
        }
    }

    #[test]
    fn what_covers_the_aimed_element_is_not_taken_for_it() {
        let now = AxTree::new(
            vec![
                node("a1", None, "frame", "Mail"),
                node("a2", Some("a1"), "button", "Next"),
                node("a3", Some("a2"), "static", "Next"),
            ],
            false,
        );
        let over = |nodes: Vec<AxNode>| point(Ok(AxTree::new(nodes, false)), Some("a2"), &now);
        let inside = over(vec![
            node("a3", None, "static", "Next"),
            node("a2", None, "button", "Next"),
        ]);
        assert_eq!(name(&inside), Some((Kind::Button, "Next")));
        assert_eq!(name(&over(vec![node("h1", None, "button", "Later")])), None);
        let risky = over(vec![node("h1", None, "menu item", "Delete")]);
        assert_eq!(name(&risky), Some((Kind::Control, "Delete")));
    }

    #[test]
    fn invoking_a_named_menu_by_its_id_is_known_and_still_judged_by_its_name() {
        let menu = |name: &str| {
            let mut node = node("a1", None, "menu", name);
            node.bounds = Some(crate::fakes::window().bounds);
            let mut seen = crate::fakes::snapshot(&mut TileGrid::default());
            seen.tree = AxTree::new(vec![node.clone()], false);
            let on = |action: AgentAction| {
                let hit = |_| Ok(AxTree::new(vec![node.clone()], false));
                resolve(&action, &seen, &seen, hit, || true).remove(0)
            };
            let invoked = on(AgentAction::AxInvoke {
                id: "a1".into(),
                action: None,
            });
            let clicked = on(AgentAction::Click {
                target: Target::AxId("a1".into()),
                button: MouseButton::Left,
                count: 1,
            });
            (invoked, clicked)
        };
        let (invoked, clicked) = menu("Filters");
        assert_eq!(name(&invoked), Some((Kind::Control, "Filters")));
        assert_eq!(name(&clicked), None);
        assert_eq!(name(&menu("").0), None);
        let risk = crate::safety::press(&menu("Delete everything in this folder now").0);
        assert!(matches!(risk, crate::safety::Risk::Risky(_)), "{risk:?}");
    }

    #[test]
    fn two_answers_after_the_first_must_agree() {
        let ask = |answers: &[&str]| {
            let mut answers = answers.iter();
            settle(|| hit(&[("button", answers.next().unwrap())]), || true)
        };
        let settled = ask(&["Like", "Delete", "Delete"]);
        assert_eq!(name(&settled), Some((Kind::Button, "Delete")));
        // The stale first answer never counts as one of the two.
        let settled = ask(&["Like", "Like", "Delete", "Delete"]);
        assert_eq!(name(&settled), Some((Kind::Button, "Delete")));
        assert_eq!(name(&ask(&["a", "b", "c", "d", "e", "f"])), None);
    }
}
