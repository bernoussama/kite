//! AT-SPI over D-Bus: a time-bounded tree walk and Background-mode writes.

use async_io::Timer;
use futures_util::future::{Either, join, join_all, join3, select};
use kite_core::coords::GlobalRect;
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
const COORDS_WINDOW: u32 = 1;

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
                // An element already reached by another path is not visited twice.
                let Some((mut node, element, kids)) = found else {
                    continue;
                };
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

async fn actions(bus: &Connection, at: &Ref, limits: (Duration, Instant)) -> Result<Vec<String>> {
    let all: Vec<(String, String, String)> =
        call(bus, at, ACTION, "GetActions", &(), limits).await?;
    Ok(all.into_iter().map(|(name, _, _)| name).collect())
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

type Found = Option<(AxNode, Element, Vec<Ref>)>;

/// Read one element. `None` when it is not on screen.
async fn read_node(
    bus: &Connection,
    visit: &Visit,
    window: &WindowIdentity,
    deadline: Instant,
) -> Result<Found> {
    let (at, limits) = (&visit.at, (PER_CALL, deadline));
    let header = header(bus, at, limits).await?;
    if visit.parent.is_some() && !has_state(&header.states, STATE_SHOWING) {
        return Ok(None);
    }
    let secret = header.secret || visit.secret_parent;
    let has = |interface: &str| header.interfaces.iter().any(|i| i == interface);
    let place = async {
        if !has(COMPONENT) {
            return None;
        }
        let area = call(bus, at, COMPONENT, "GetExtents", &(COORDS_WINDOW), limits);
        let (x, y, w, h): (i32, i32, i32, i32) = area.await.ok()?;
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
    let role = call::<_, String>(bus, at, ACCESSIBLE, "GetRoleName", &(), limits);
    let ((bounds, verbs, text), (role, kids)) = join(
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
        bounds,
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
    Ok(Some((node, element, kids?)))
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
