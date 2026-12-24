//! Protocol probing and input injection over Wayland.

use super::keyboard;
use kite_core::action::MouseButton;
use kite_core::coords::{DisplayRect, GlobalPt, GlobalRect};
use kite_core::os::{InputInjector, InputOp, PlatformError, Result, StopMonitor};
use kite_core::safety::Permit;
use rustix::time::{ClockId, clock_gettime};
use std::collections::BTreeMap;
use std::thread::sleep;
use std::time::Duration;
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_pointer::{Axis, AxisSource, ButtonState};
use wayland_client::protocol::{wl_output, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1 as pointer_manager, zwlr_virtual_pointer_v1 as pointer,
};

/// Protocols reported by `kite doctor`.
pub const PROTOCOLS: [&str; 6] = [
    "zwlr_layer_shell_v1",
    "zwlr_virtual_pointer_manager_v1",
    "zwp_virtual_keyboard_manager_v1",
    "ext_image_copy_capture_manager_v1",
    "zwlr_screencopy_manager_v1",
    "xx_hotkey_manager_v1",
];

pub(super) const SETTLE: Duration = Duration::from_millis(20);
const DRAG_STEPS: u32 = 24;
/// What one wheel notch is worth in most toolkits.
const NOTCH: f64 = 15.0;

pub(super) fn failed(e: impl std::fmt::Display) -> PlatformError {
    PlatformError::Unavailable(format!("wayland: {e}"))
}

#[derive(Default)]
struct Output {
    name: String,
    mode_width: i32,
    mode_height: i32,
    quarter_turn: bool,
    rect: Option<GlobalRect>,
}

#[derive(Default)]
pub(super) struct State {
    outputs: Vec<(wl_output::WlOutput, Output)>,
}

impl State {
    fn output(&mut self, proxy: &wl_output::WlOutput) -> Option<&mut Output> {
        self.outputs
            .iter_mut()
            .find(|(o, _)| o == proxy)
            .map(|(_, info)| info)
    }

    fn displays(&self) -> Vec<DisplayRect> {
        self.outputs
            .iter()
            .filter_map(|(_, o)| {
                let rect = o.rect?;
                let width = if o.quarter_turn {
                    o.mode_height
                } else {
                    o.mode_width
                };
                Some(DisplayRect {
                    name: o.name.clone(),
                    rect,
                    scale: f64::from(width) / rect.w,
                    focused: false, // Wayland does not say.
                })
            })
            .collect()
    }
}

pub(super) struct Session {
    pub(super) queue: EventQueue<State>,
    state: State,
    pub(super) globals: GlobalList,
}

impl Session {
    /// Wait until the compositor has handled everything sent so far.
    pub(super) fn sync(&mut self) -> Result<()> {
        self.queue
            .roundtrip(&mut self.state)
            .map(drop)
            .map_err(failed)
    }
}

pub(super) fn connect() -> Result<Session> {
    let connection = Connection::connect_to_env().map_err(failed)?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection).map_err(failed)?;
    let handle = queue.handle();
    let mut state = State::default();
    let layout = globals
        .bind::<zxdg_output_manager_v1::ZxdgOutputManagerV1, _, _>(&handle, 2..=3, ())
        .ok();
    for global in globals.contents().clone_list() {
        if global.interface == wl_output::WlOutput::interface().name && global.version >= 4 {
            let output: wl_output::WlOutput = globals.registry().bind(global.name, 4, &handle, ());
            if let Some(layout) = &layout {
                layout.get_xdg_output(&output, &handle, output.clone());
            }
            state.outputs.push((output, Output::default()));
        }
    }
    queue.roundtrip(&mut state).map_err(failed)?;
    Ok(Session {
        queue,
        state,
        globals,
    })
}

/// Advertised globals with their versions, and the display layout.
pub fn probe() -> Result<(BTreeMap<String, u32>, Vec<DisplayRect>)> {
    let session = connect()?;
    let globals = session.globals.contents().clone_list();
    let versions = globals
        .into_iter()
        .map(|g| (g.interface, g.version))
        .collect();
    Ok((versions, session.state.displays()))
}

/// Milliseconds on the clock that real devices use. One that restarts with each connection makes
/// two clicks far apart look like a double click.
pub(super) fn timestamp() -> u32 {
    let now = clock_gettime(ClockId::Monotonic);
    (now.tv_sec * 1000 + now.tv_nsec / 1_000_000) as u32
}

/// A virtual pointer bound to the output under the first target, so coordinates are
/// relative to that monitor and its global origin may be negative.
struct Pointer {
    session: Session,
    device: pointer::ZwlrVirtualPointerV1,
    rect: GlobalRect,
}

impl Pointer {
    fn on(at: GlobalPt) -> Result<Self> {
        let session = connect()?;
        let (output, rect) = session
            .state
            .outputs
            .iter()
            .find_map(|(o, info)| Some((o, info.rect.filter(|r| r.contains(at))?)))
            .ok_or_else(|| failed("target is not on any output"))?;
        let handle = session.queue.handle();
        let manager: pointer_manager::ZwlrVirtualPointerManagerV1 =
            session.globals.bind(&handle, 2..=2, ()).map_err(failed)?;
        let seat: wl_seat::WlSeat = session.globals.bind(&handle, 1..=1, ()).map_err(failed)?;
        let device =
            manager.create_virtual_pointer_with_output(Some(&seat), Some(output), &handle, ());
        Ok(Self {
            device,
            rect,
            session,
        })
    }

    /// Finish the event group, wait for the compositor to take it, and let it settle.
    fn flush(&mut self) -> Result<()> {
        self.device.frame();
        self.session
            .queue
            .roundtrip(&mut self.session.state)
            .map_err(failed)?;
        sleep(SETTLE);
        Ok(())
    }

    fn move_to(&mut self, p: GlobalPt) -> Result<()> {
        let axis =
            |v: f64, origin: f64, len: f64| (v - origin).round().clamp(0.0, len - 1.0) as u32;
        let r = self.rect;
        let (x, y) = (axis(p.x, r.x, r.w), axis(p.y, r.y, r.h));
        self.device
            .motion_absolute(timestamp(), x, y, r.w as u32, r.h as u32);
        self.flush()
    }

    fn button(&mut self, button: MouseButton, state: ButtonState) -> Result<()> {
        // Linux input codes BTN_LEFT, BTN_RIGHT and BTN_MIDDLE.
        let code = match button {
            MouseButton::Left => 0x110,
            MouseButton::Right => 0x111,
            MouseButton::Middle => 0x112,
        };
        self.device.button(timestamp(), code, state);
        self.flush()
    }

    fn drag(&mut self, from: GlobalPt, to: GlobalPt, stop: &mut dyn StopMonitor) -> Result<()> {
        self.button(MouseButton::Left, ButtonState::Pressed)?;
        let moved = (1..=DRAG_STEPS).try_for_each(|step| {
            check(stop)?;
            let t = f64::from(step) / f64::from(DRAG_STEPS);
            let mix = |a: f64, b: f64| a + (b - a) * t;
            self.move_to(GlobalPt {
                x: mix(from.x, to.x),
                y: mix(from.y, to.y),
            })
        });
        // Always let go, whatever happened on the way.
        self.button(MouseButton::Left, ButtonState::Released)
            .and(moved)
    }

    fn scroll(&mut self, axis: Axis, notches: i32) -> Result<()> {
        if notches == 0 {
            return Ok(());
        }
        let (time, value) = (timestamp(), f64::from(notches) * NOTCH);
        self.device.axis_source(AxisSource::Wheel);
        self.device.axis_discrete(time, axis, value, notches);
        self.flush()
    }
}

impl Drop for Pointer {
    fn drop(&mut self) {
        self.device.destroy();
        let _ = self.session.queue.flush();
    }
}

pub(super) fn check(stop: &mut dyn StopMonitor) -> Result<()> {
    stop.poll()
        .map_or(Ok(()), |channel| Err(PlatformError::Stopped(channel)))
}

/// Each operation opens its own connection, so a hotplugged monitor is never stale.
pub struct WaylandInput;

impl InputInjector for WaylandInput {
    fn inject(&mut self, permit: Permit<InputOp>, stop: &mut dyn StopMonitor) -> Result<()> {
        check(stop)?;
        match permit.into_op() {
            InputOp::Click { at, button, count } => {
                let mut pointer = Pointer::on(at)?;
                pointer.move_to(at)?;
                for _ in 0..count {
                    check(stop)?;
                    pointer.button(button, ButtonState::Pressed)?;
                    pointer.button(button, ButtonState::Released)?;
                }
            }
            InputOp::Drag { from, to } => {
                let mut pointer = Pointer::on(from)?;
                pointer.move_to(from)?;
                check(stop)?;
                pointer.drag(from, to, stop)?;
            }
            InputOp::Scroll { at, dx, dy } => {
                let mut pointer = Pointer::on(at)?;
                pointer.move_to(at)?;
                check(stop)?;
                pointer.scroll(Axis::VerticalScroll, dy)?;
                pointer.scroll(Axis::HorizontalScroll, dx)?;
            }
            InputOp::TypeText(text) => keyboard::type_text(&text, stop)?,
            InputOp::KeyChord { mods, key } => keyboard::chord(&mods, &key)?,
        }
        Ok(())
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(output) = state.output(proxy) else {
            return;
        };
        match event {
            wl_output::Event::Name { name } => output.name = name,
            wl_output::Event::Geometry {
                transform: WEnum::Value(t),
                ..
            } => {
                output.quarter_turn = t as u32 % 2 == 1;
            }
            wl_output::Event::Mode {
                flags: WEnum::Value(f),
                width,
                height,
                ..
            } if f.contains(wl_output::Mode::Current) => {
                (output.mode_width, output.mode_height) = (width, height);
            }
            _ => {}
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, wl_output::WlOutput> for State {
    fn event(
        state: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        proxy: &wl_output::WlOutput,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(output) = state.output(proxy) else {
            return;
        };
        let rect = output
            .rect
            .get_or_insert(GlobalRect::new(0.0, 0.0, 0.0, 0.0));
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                (rect.x, rect.y) = (x.into(), y.into());
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                (rect.w, rect.h) = (width.into(), height.into());
            }
            _ => {}
        }
    }
}

delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ignore zxdg_output_manager_v1::ZxdgOutputManagerV1);
delegate_noop!(State: ignore pointer_manager::ZwlrVirtualPointerManagerV1);
delegate_noop!(State: ignore pointer::ZwlrVirtualPointerV1);
