//! AT-SPI over D-Bus: a time-bounded tree walk and Background-mode writes.

use async_io::Timer;
use futures_util::future::{Either, join, join_all, join3, select};
use kite_core::coords::{GlobalPt, GlobalRect};
use kite_core::os::{Accessibility, AxOp, PlatformError, Result};
use kite_core::safety::Permit;
use kite_core::screen_graph::{AxNode, AxTree, ProcessRef, WindowIdentity};
use serde::de::DeserializeOwned;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use std::collections::HashMap;
use std::pin::pin;
use std::time::{Duration, Instant};
use zbus::Connection;
use zbus::names::BusName;
use zbus::zvariant::{DynamicType, OwnedObjectPath, OwnedValue, Type, Value};

/// Budget for one whole walk, connection included.
const TOTAL: Duration = Duration::from_millis(400);
const PER_CALL: Duration = Duration::from_millis(150);
/// Writes may block while the app handles them.
const WRITE: Duration = Duration::from_secs(2);
const MAX_NODES: usize = 1500;
/// Elements queried at once.
const BATCH: usize = 32;
const MAX_TEXT: i32 = 500;
const MAX_ACTIONS: i32 = 16;

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const ACTION: &str = "org.a11y.atspi.Action";
const COMPONENT: &str = "org.a11y.atspi.Component";
const EDITABLE_TEXT: &str = "org.a11y.atspi.EditableText";
const TEXT: &str = "org.a11y.atspi.Text";
const VALUE: &str = "org.a11y.atspi.Value";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const ROOT: &str = "/org/a11y/atspi/accessible/root";

const ROLE_PASSWORD_TEXT: u32 = 40;
const STATE_ACTIVE: u32 = 1;
const STATE_EDITABLE: u32 = 7;
const STATE_FOCUSED: u32 = 12;
const STATE_SHOWING: u32 = 25;
const STATE_VISIBLE: u32 = 30;
const COORDS_WINDOW: u32 = 1;
/// How far a hit test goes down or up. Pages nest deeply, but not this deeply.
const MAX_DEPTH: usize = 128;
/// AT-SPI's way to say "no such element".
const NOTHING: &str = "/org/a11y/atspi/null";

/// Read a process's identity from `/proc`.
pub(super) fn process(pid: u32) -> Option<ProcessRef> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    Some(ProcessRef {
        pid,
        start_time: start_time(&stat)?,
    })
}

/// Field 22 of `/proc/<pid>/stat`. The name in field 2 may itself contain `) `.
fn start_time(stat: &str) -> Option<u64> {
    let (_, rest) = stat.rsplit_once(") ")?;
    rest.split(' ').nth(19)?.parse().ok()
}

/// Asks apps to describe their controls. Apps look at this when they start.
const STATUS: &str = "org.a11y.Status";

/// Puts the desktop's accessibility setting back when dropped, or when the process is asked
/// to end.
pub struct SharedControls(Option<signal_hook::iterator::Handle>);

impl SharedControls {
    /// Turn the setting on. `None` if it already was, and then it is not Kite's to turn off.
    pub fn turn_on() -> Result<Option<Self>> {
        if set_shared(true)? {
            return Ok(None);
        }
        let signals = Signals::new([SIGINT, SIGTERM, SIGHUP]);
        let handle = signals.ok().map(|mut signals| {
            let handle = signals.handle();
            std::thread::spawn(move || {
                if let Some(signal) = signals.forever().next() {
                    let _ = set_shared(false);
                    let _ = signal_hook::low_level::emulate_default_handler(signal);
                }
            });
            handle
        });
        Ok(Some(Self(handle)))
    }
}

impl Drop for SharedControls {
    fn drop(&mut self) {
        if let Some(signals) = &self.0 {
            signals.close();
        }
        if let Err(e) = set_shared(false) {
            eprintln!("kite: accessibility stays on: {e}");
        }
    }
}

/// Returns what the setting was before.
fn set_shared(on: bool) -> Result<bool> {
    zbus::block_on(bounded(WRITE, Instant::now() + WRITE, async {
        let session = Connection::session().await?;
        let bus = zbus::Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", STATUS).await?;
        let was: bool = bus.get_property("IsEnabled").await?;
        if was != on {
            bus.set_property("IsEnabled", on).await?;
        }
        Ok(was)
    }))
}

/// The accessibility bus address, if the bus answers.
pub(super) fn probe() -> Result<String> {
    zbus::block_on(async {
        let deadline = Instant::now() + TOTAL;
        let bus = connect(deadline).await?;
        let apps = children(&bus, &registry(), deadline).await?.len();
        Ok(format!("{apps} accessible apps"))
    })
}

type Ref = (String, OwnedObjectPath);

fn registry() -> Ref {
    let path = OwnedObjectPath::try_from(ROOT).expect("a valid path");
    ("org.a11y.atspi.Registry".into(), path)
}

/// Run `work` until the deadline or the per-call limit, whichever is sooner.
async fn bounded<T>(
    limit: Duration,
    deadline: Instant,
    work: impl Future<Output = zbus::Result<T>>,
) -> Result<T> {
    let limit = limit.min(deadline.saturating_duration_since(Instant::now()));
    match select(pin!(work), Timer::after(limit)).await {
        Either::Left((result, _)) => {
            result.map_err(|e| PlatformError::Unavailable(format!("AT-SPI: {e}")))
        }
        Either::Right(_) => Err(PlatformError::Timeout("AT-SPI".into())),
    }
}

async fn connect(deadline: Instant) -> Result<Connection> {
    bounded(TOTAL, deadline, async {
        let session = Connection::session().await?;
        let reply = session
            .call_method(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                Some("org.a11y.Bus"),
                "GetAddress",
                &(),
            )
            .await?;
        let address: String = reply.body().deserialize()?;
        zbus::connection::Builder::address(address.as_str())?
            .build()
            .await
    })
    .await
}

async fn call<B, R>(
    bus: &Connection,
    at: &Ref,
    interface: &str,
    method: &str,
    body: &B,
    (limit, deadline): (Duration, Instant),
) -> Result<R>
where
    B: serde::Serialize + DynamicType,
    R: DeserializeOwned + Type,
{
    bounded(limit, deadline, async {
        let destination = BusName::try_from(at.0.as_str())?;
        let reply = bus
            .call_method(Some(destination), &at.1, Some(interface), method, body)
            .await?;
        reply.body().deserialize()
    })
    .await
}

async fn children(bus: &Connection, at: &Ref, deadline: Instant) -> Result<Vec<Ref>> {
    call(
        bus,
        at,
        ACCESSIBLE,
        "GetChildren",
        &(),
        (PER_CALL, deadline),
    )
    .await
}

async fn property(
    bus: &Connection,
    at: &Ref,
    interface: &str,
    name: &str,
    limits: (Duration, Instant),
) -> Result<OwnedValue> {
    call(bus, at, PROPERTIES, "Get", &(interface, name), limits).await
}

async fn name_of(bus: &Connection, at: &Ref, limits: (Duration, Instant)) -> Result<String> {
    let name = property(bus, at, ACCESSIBLE, "Name", limits).await?;
    String::try_from(name).map_err(|e| PlatformError::Unavailable(format!("AT-SPI: {e}")))
}

fn has_state(states: &[u32], bit: u32) -> bool {
    states
        .get(bit as usize / 32)
        .is_some_and(|word| word >> (bit % 32) & 1 == 1)
}

/// What every node needs before deciding whether to read any further.
struct Header {
    role: u32,
    name: String,
    states: Vec<u32>,
    interfaces: Vec<String>,
    secret: bool,
}

async fn header(bus: &Connection, at: &Ref, limits: (Duration, Instant)) -> Result<Header> {
    let identity = join(
        call::<_, u32>(bus, at, ACCESSIBLE, "GetRole", &(), limits),
        name_of(bus, at, limits),
    );
    let traits = join3(
        call::<_, Vec<u32>>(bus, at, ACCESSIBLE, "GetState", &(), limits),
        call::<_, Vec<String>>(bus, at, ACCESSIBLE, "GetInterfaces", &(), limits),
        call::<_, HashMap<String, String>>(bus, at, ACCESSIBLE, "GetAttributes", &(), limits),
    );
    let ((role, name), (states, interfaces, attributes)) = join(identity, traits).await;
    let role = role?;
    // Browsers report password inputs through this attribute as well as the role.
    let input_type = attributes
        .ok()
        .and_then(|mut a| a.remove("text-input-type"));
    Ok(Header {
        role,
        name: name.unwrap_or_default(),
        states: states?,
        interfaces: interfaces.unwrap_or_default(),
        secret: role == ROLE_PASSWORD_TEXT || input_type.as_deref() == Some("password"),
    })
}

struct Element {
    at: Ref,
    role: u32,
    /// Empty for a secret element.
    name: String,
    secret: bool,
}

struct Visit {
    at: Ref,
    parent: Option<String>,
    secret_parent: bool,
}

#[derive(Default)]
pub struct AtSpi {
    bus: Option<Connection>,
    /// Elements in the latest snapshot. An element keeps its id for as long as it
    /// stays in view, and no id is ever reused.
    elements: HashMap<String, Element>,
    ids: HashMap<Ref, String>,
    issued: u64,
}

impl AtSpi {
    async fn bus(&mut self, deadline: Instant) -> Result<Connection> {
        if self.bus.is_none() {
            self.bus = Some(connect(deadline).await?);
        }
        Ok(self.bus.clone().expect("just connected"))
    }

    /// Nodes, and whether the walk was cut short.
    async fn walk(
        &mut self,
        window: &WindowIdentity,
        deadline: Instant,
    ) -> Result<(Vec<AxNode>, bool)> {
        let bus = self.bus(deadline).await?;
        let mut queue: Vec<Visit> = window_roots(&bus, window, deadline)
            .await?
            .into_iter()
            .map(|at| Visit {
                at,
                parent: None,
                secret_parent: false,
            })
            .collect();
        let known = std::mem::take(&mut self.ids);
        self.elements.clear();
        let mut nodes = Vec::new();
        let mut truncated = false;
        // Breadth first: when time runs out, what is missing is the deepest detail.
        while !queue.is_empty() {
            if nodes.len() >= MAX_NODES || Instant::now() >= deadline {
                truncated = true;
                break;
            }
            let rest = queue.split_off(queue.len().min(BATCH));
            let batch = std::mem::replace(&mut queue, rest);
            let read = batch.iter().map(|v| read_node(&bus, v, window, deadline));
            for (visit, result) in batch.iter().zip(join_all(read).await) {
                let Ok(found) = result else {
                    truncated = true;
                    continue;
                };
                let (mut node, element, kids) = match found {
                    Found::Node(found) => *found,
                    Found::Passed { kids, secret } => {
                        queue.extend(kids.into_iter().map(|at| Visit {
                            at,
                            parent: visit.parent.clone(),
                            secret_parent: secret,
                        }));
                        continue;
                    }
                    Found::Hidden => continue,
                };
                // An element already reached by another path is not visited twice.
                if self.ids.contains_key(&visit.at) {
                    continue;
                }
                node.id = known.get(&visit.at).cloned().unwrap_or_else(|| {
                    self.issued += 1;
                    format!("a{}", self.issued)
                });
                self.ids.insert(visit.at.clone(), node.id.clone());
                queue.extend(kids.into_iter().map(|at| Visit {
                    at,
                    parent: Some(node.id.clone()),
                    secret_parent: node.sensitive,
                }));
                self.elements.insert(node.id.clone(), element);
                nodes.push(node);
            }
        }
        Ok((nodes, truncated))
    }

    /// The element on top at a point of the window, and each one around it. An element the
    /// snapshot lists keeps its id.
    async fn top(&mut self, window: &WindowIdentity, at: GlobalPt) -> Result<Vec<AxNode>> {
        let deadline = Instant::now() + TOTAL;
        let limits = (PER_CALL, deadline);
        let bus = self.bus(deadline).await?;
        let point = (
            (at.x - window.bounds.x) as i32,
            (at.y - window.bounds.y) as i32,
            COORDS_WINDOW,
        );
        let roots = window_roots(&bus, window, deadline).await?;
        let [root] = roots.as_slice() else {
            let why = "the app does not say which of its windows this is";
            return Err(PlatformError::Unavailable(why.into()));
        };
        let mut top = root.clone();
        // Some toolkits answer with the innermost element, others one level at a time.
        for _ in 0..MAX_DEPTH {
            let ask = call::<_, Ref>(
                &bus,
                &top,
                COMPONENT,
                "GetAccessibleAtPoint",
                &point,
                limits,
            );
            match ask.await {
                Ok(next) if next != top && next.1.as_str() != NOTHING => top = next,
                Ok(_) => break,
                // An element without a place of its own has nothing further to say.
                Err(_) if top != *root && Instant::now() < deadline => break,
                Err(e) => return Err(e),
            }
        }
        let mut nodes = Vec::new();
        let mut next = top;
        for _ in 0..MAX_DEPTH {
            let visit = Visit {
                at: next.clone(),
                parent: None,
                secret_parent: false,
            };
            let (mut node, ..) = match read_node(&bus, &visit, window, deadline).await? {
                Found::Node(node) => *node,
                Found::Passed { .. } | Found::Hidden => unreachable!("a visit without a parent"),
            };
            node.id = self.ids.get(&next).cloned().unwrap_or_else(|| {
                self.issued += 1;
                format!("a{}", self.issued)
            });
            nodes.push(node);
            if next == *root {
                // Now each is known to be in the next.
                let around: Vec<_> = nodes.iter().skip(1).map(|n| n.id.clone()).collect();
                for (node, around) in nodes.iter_mut().zip(around) {
                    node.parent = Some(around);
                }
                return Ok(nodes);
            }
            let parent = property(&bus, &next, ACCESSIBLE, "Parent", limits).await?;
            next = Ref::try_from(parent)
                .map_err(|e| PlatformError::Unavailable(format!("AT-SPI: {e}")))?;
        }
        let why = "what is there is not part of the window";
        Err(PlatformError::Unavailable(why.into()))
    }

    async fn write(&mut self, op: AxOp, process: ProcessRef) -> Result<()> {
        let deadline = Instant::now() + WRITE;
        let limits = (WRITE, deadline);
        let bus = self.bus(deadline).await?;
        let id = match &op {
            AxOp::Invoke { id, .. } | AxOp::SetValue { id, .. } => id,
        };
        let element = self
            .elements
            .get(id)
            .ok_or_else(|| PlatformError::Refused(format!("{id} is not in the latest snapshot")))?;
        let at = &element.at;
        // Toolkits recycle object paths, so check that this is still the same element
        // of the same process.
        let owner = pid_of(&bus, &at.0, deadline).await?;
        let now = header(&bus, at, limits).await?;
        let renamed = !element.secret && now.name != element.name;
        if owner != process.pid || self::process(owner) != Some(process) {
            return Err(PlatformError::Refused(format!(
                "{id} belongs to another process"
            )));
        }
        if now.role != element.role || (now.secret && !element.secret) || renamed {
            return Err(PlatformError::Refused(format!(
                "{id} changed since it was read"
            )));
        }
        let accepted: bool = match &op {
            AxOp::Invoke { action, .. } => {
                let offered = actions(&bus, at, limits).await?;
                let index = offered.iter().position(|a| a == action).ok_or_else(|| {
                    PlatformError::Refused(format!("{id} no longer offers {action:?}"))
                })?;
                call(&bus, at, ACTION, "DoAction", &(index as i32), limits).await?
            }
            AxOp::SetValue { value, .. } if now.interfaces.iter().any(|i| i == EDITABLE_TEXT) => {
                call(
                    &bus,
                    at,
                    EDITABLE_TEXT,
                    "SetTextContents",
                    &(value.as_str()),
                    limits,
                )
                .await?
            }
            AxOp::SetValue { value, .. } if now.interfaces.iter().any(|i| i == VALUE) => {
                let number: f64 = value
                    .parse()
                    .map_err(|_| PlatformError::Refused(format!("{id} only takes a number")))?;
                let body = (VALUE, "CurrentValue", Value::from(number));
                call::<_, ()>(&bus, at, PROPERTIES, "Set", &body, limits).await?;
                true
            }
            AxOp::SetValue { .. } => false,
        };
        if accepted {
            Ok(())
        } else {
            Err(PlatformError::Unavailable(format!(
                "{id} did not accept the change"
            )))
        }
    }
}

async fn pid_of(bus: &Connection, name: &str, deadline: Instant) -> Result<u32> {
    let path = OwnedObjectPath::try_from("/org/freedesktop/DBus").expect("a valid path");
    let daemon = ("org.freedesktop.DBus".to_owned(), path);
    let method = "GetConnectionUnixProcessID";
    call(
        bus,
        &daemon,
        "org.freedesktop.DBus",
        method,
        &(name),
        (PER_CALL, deadline),
    )
    .await
}

/// The accessible roots of one window: the app's top-level with its title, else its
/// active one, else all of them. Empty when the app exposes no tree.
async fn window_roots(
    bus: &Connection,
    window: &WindowIdentity,
    deadline: Instant,
) -> Result<Vec<Ref>> {
    let apps = children(bus, &registry(), deadline).await?;
    let pids = join_all(apps.iter().map(|(name, _)| pid_of(bus, name, deadline))).await;
    let ours = apps
        .iter()
        .zip(pids)
        .filter(|(_, pid)| pid.as_ref().is_ok_and(|p| *p == window.process.pid))
        .map(|(app, _)| children(bus, app, deadline));
    let tops: Vec<Ref> = join_all(ours)
        .await
        .into_iter()
        .flatten()
        .flatten()
        .collect();
    let limits = (PER_CALL, deadline);
    let headers = join_all(tops.iter().map(|t| header(bus, t, limits))).await;
    let pick = |test: &dyn Fn(&Header) -> bool| -> Vec<Ref> {
        let matching = tops
            .iter()
            .zip(&headers)
            .filter(|(_, h)| h.as_ref().is_ok_and(test));
        matching.map(|(t, _)| t.clone()).collect()
    };
    let titled = pick(&|h| !h.name.is_empty() && h.name == window.title);
    if !titled.is_empty() {
        return Ok(titled);
    }
    let active = pick(&|h| has_state(&h.states, STATE_ACTIVE));
    Ok(if active.is_empty() { tops } else { active })
}

/// One at a time: browsers leave the names out of `GetActions`. An action keeps its place in
/// the list, which is what it is called by, even without a name.
async fn actions(bus: &Connection, at: &Ref, limits: (Duration, Instant)) -> Result<Vec<String>> {
    let count = property(bus, at, ACTION, "NActions", limits).await?;
    let count = i32::try_from(count).unwrap_or_default().min(MAX_ACTIONS);
    let names = (0..count).map(|i| async move {
        call(bus, at, ACTION, "GetName", &(i), limits)
            .await
            .unwrap_or_default()
    });
    Ok(join_all(names).await)
}

async fn value(
    bus: &Connection,
    at: &Ref,
    header: &Header,
    limits: (Duration, Instant),
) -> Option<String> {
    let has = |interface: &str| header.interfaces.iter().any(|i| i == interface);
    if has(TEXT) {
        call(bus, at, TEXT, "GetText", &(0_i32, MAX_TEXT), limits)
            .await
            .ok()
    } else if has(VALUE) {
        let current = property(bus, at, VALUE, "CurrentValue", limits)
            .await
            .ok()?;
        f64::try_from(current).ok().map(|v| v.to_string())
    } else {
        None
    }
}

enum Found {
    Node(Box<(AxNode, Element, Vec<Ref>)>),
    /// A box without a size of its own, which can hold things that are on the screen.
    Passed {
        kids: Vec<Ref>,
        secret: bool,
    },
    Hidden,
}

/// Documents that are not showing are other tabs, and must stay out.
fn is_document(role: u32) -> bool {
    role == 82 || (92..=96).contains(&role)
}

/// Dialogs and alerts. What is in one depends on it, whatever size it says it has.
fn is_dialog(role: u32) -> bool {
    [2, 9, 16, 19, 22].contains(&role)
}

/// Position in the window, and size.
async fn extents(
    bus: &Connection,
    at: &Ref,
    limits: (Duration, Instant),
) -> Option<(i32, i32, i32, i32)> {
    let area = call(bus, at, COMPONENT, "GetExtents", &(COORDS_WINDOW), limits);
    area.await.ok()
}

/// Read one element, unless it is not on the screen.
async fn read_node(
    bus: &Connection,
    visit: &Visit,
    window: &WindowIdentity,
    deadline: Instant,
) -> Result<Found> {
    let (at, limits) = (&visit.at, (PER_CALL, deadline));
    let header = header(bus, at, limits).await?;
    let hidden = visit.parent.is_some() && !has_state(&header.states, STATE_SHOWING);
    // Pages hang menus and dialogs from boxes of no height, which then count as off screen.
    if hidden && (!has_state(&header.states, STATE_VISIBLE) || is_document(header.role)) {
        return Ok(Found::Hidden);
    }
    let secret = header.secret || visit.secret_parent;
    if hidden {
        let area = extents(bus, at, limits).await;
        if area.is_some_and(|(_, _, w, h)| w > 0 && h > 0) {
            return Ok(Found::Hidden);
        }
        if !is_dialog(header.role) {
            let kids = children(bus, at, deadline).await?;
            return Ok(Found::Passed { kids, secret });
        }
    }
    let has = |interface: &str| header.interfaces.iter().any(|i| i == interface);
    let bounds = |(x, y, w, h): (i32, i32, i32, i32)| {
        let origin = window.bounds;
        (w > 0 && h > 0).then(|| {
            GlobalRect::new(
                origin.x + f64::from(x),
                origin.y + f64::from(y),
                w.into(),
                h.into(),
            )
        })
    };
    let verbs = async {
        if has(ACTION) {
            actions(bus, at, limits).await.unwrap_or_default()
        } else {
            Vec::new()
        }
    };
    // A secret's text is never requested, not merely dropped.
    let text = async {
        if secret {
            None
        } else {
            value(bus, at, &header, limits).await
        }
    };
    let place = async {
        if has(COMPONENT) {
            extents(bus, at, limits).await
        } else {
            None
        }
    };
    let role = call::<_, String>(bus, at, ACCESSIBLE, "GetRoleName", &(), limits);
    let ((area, verbs, text), (role, kids)) = join(
        join3(place, verbs, text),
        join(role, children(bus, at, deadline)),
    )
    .await;
    let name = if secret {
        String::new()
    } else {
        header.name.clone()
    };
    let node = AxNode {
        id: String::new(), // Assigned by the walk.
        parent: visit.parent.clone(),
        role: role?,
        name: name.clone(),
        value: text.filter(|t| !t.is_empty()),
        bounds: area.and_then(bounds),
        actions: verbs.into_iter().filter(|a| !a.is_empty()).collect(),
        focused: has_state(&header.states, STATE_FOCUSED),
        editable: has_state(&header.states, STATE_EDITABLE),
        sensitive: secret,
    };
    let element = Element {
        at: at.clone(),
        role: header.role,
        name,
        secret,
    };
    Ok(Found::Node(Box::new((node, element, kids?))))
}

impl Accessibility for AtSpi {
    /// Never fails for want of accessibility: many apps expose nothing, and a missing
    /// bus is reported by `kite doctor`. `truncated` says the tree is incomplete.
    fn snapshot(&mut self, window: &WindowIdentity) -> Result<AxTree> {
        let deadline = Instant::now() + TOTAL;
        let walked = zbus::block_on(self.walk(window, deadline));
        if matches!(walked, Err(PlatformError::Unavailable(_))) {
            self.bus = None; // Reconnect next time.
        }
        let (nodes, truncated) = walked.unwrap_or((Vec::new(), true));
        Ok(AxTree::new(nodes, truncated))
    }

    fn hit(&mut self, window: &WindowIdentity, at: GlobalPt) -> Result<AxTree> {
        zbus::block_on(self.top(window, at)).map(|nodes| AxTree::new(nodes, false))
    }

    fn perform(&mut self, permit: Permit<AxOp>, process: ProcessRef) -> Result<()> {
        zbus::block_on(self.write(permit.into_op(), process))
    }

    fn process(&mut self, pid: u32) -> Option<ProcessRef> {
        process(pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_time_survives_hostile_process_names() {
        let tail = "S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 987654 20 21";
        assert_eq!(
            start_time(&format!("42 (evil) S 0 ) {tail}")),
            Some(987_654)
        );
        let me = std::process::id();
        assert_eq!(process(me), process(me));
        assert!(process(me).is_some());
    }

    #[test]
    fn state_bits_span_both_words() {
        assert!(has_state(&[1 << 25, 0], STATE_SHOWING));
        assert!(has_state(&[0, 1 << 3], 35));
        assert!(!has_state(&[], STATE_FOCUSED));
    }
}
