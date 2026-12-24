//! Global hotkeys through `xx_hotkey_manager_v1`, which Hyprland offers.

use super::wayland::failed;
use crate::hotkeys::{Chord, HotkeyEvent};
use kite_core::os::{PlatformError, Result};
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Mutex, PoisonError};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};

use protocol::xx_hotkey_manager_v1::{Modifiers, XxHotkeyManagerV1};
use protocol::xx_hotkey_v1::{Event, XxHotkeyV1};

#[allow(non_upper_case_globals, unused, clippy::all)]
mod protocol {
    use wayland_client;
    use wayland_client::protocol::*;

    /// What `wayland_scanner::generate_interfaces!` would write, minus the libwayland
    /// pointers: they need `unsafe`, and the Rust Wayland backend Kite uses ignores them.
    mod interfaces {
        use wayland_client::backend::protocol::{AllowNull, ArgumentType, Interface, MessageDesc};
        use wayland_client::protocol::__interfaces::WL_SEAT_INTERFACE;

        const PLAIN: MessageDesc = MessageDesc {
            name: "",
            signature: &[],
            since: 1,
            is_destructor: false,
            child_interface: None,
            arg_interfaces: &[],
        };
        const DESTROY: MessageDesc = MessageDesc {
            name: "destroy",
            is_destructor: true,
            ..PLAIN
        };
        const TEXT: ArgumentType = ArgumentType::Str(AllowNull::No);
        const UINTS: &[ArgumentType] = &[ArgumentType::Uint, ArgumentType::Uint];

        const fn message(name: &'static str, signature: &'static [ArgumentType]) -> MessageDesc {
            MessageDesc {
                name,
                signature,
                ..PLAIN
            }
        }

        pub static XX_HOTKEY_MANAGER_V1_INTERFACE: Interface = Interface {
            name: "xx_hotkey_manager_v1",
            version: 1,
            requests: &[
                DESTROY,
                message("set_app_id", &[TEXT]),
                MessageDesc {
                    child_interface: Some(&XX_HOTKEY_V1_INTERFACE),
                    ..message("create_hotkey", &[ArgumentType::NewId])
                },
            ],
            events: &[],
            c_ptr: None,
        };
        pub static XX_HOTKEY_V1_INTERFACE: Interface = Interface {
            name: "xx_hotkey_v1",
            version: 1,
            requests: &[
                DESTROY,
                message("set_description", &[TEXT]),
                MessageDesc {
                    arg_interfaces: &[&WL_SEAT_INTERFACE],
                    ..message("set_seat", &[ArgumentType::Object(AllowNull::Yes)])
                },
                message("set_key_trigger", UINTS),
                message("set_button_trigger", UINTS),
                message("commit", &[]),
            ],
            events: &[
                message("bound", &[]),
                message("denied", &[ArgumentType::Uint, TEXT]),
                message("revoked", &[TEXT]),
                message("triggered", UINTS),
                message("released", UINTS),
            ],
            c_ptr: None,
        };
    }
    use interfaces::*;

    wayland_scanner::generate_client_code!("protocols/xx-hotkey-v1.xml");
}

type Callback<K> = Box<dyn FnMut(K, HotkeyEvent) + Send>;

struct State<K>(Callback<K>);

/// A connection of its own, so hotkeys arrive whatever the overlay is doing.
pub struct Hotkeys<K: Send + Sync + 'static> {
    connection: Connection,
    queue: QueueHandle<State<K>>,
    manager: XxHotkeyManagerV1,
    bound: Mutex<HashMap<K, XxHotkeyV1>>,
}

impl<K: Copy + Eq + Hash + Send + Sync + 'static> Hotkeys<K> {
    /// Fails when the compositor lacks the protocol. `on_event` runs on its own thread.
    pub fn connect(on_event: impl FnMut(K, HotkeyEvent) + Send + 'static) -> Result<Self> {
        Self::on(
            Connection::connect_to_env().map_err(failed)?,
            Box::new(on_event),
        )
    }

    fn on(connection: Connection, on_event: Callback<K>) -> Result<Self> {
        let (globals, mut queue) = registry_queue_init::<State<K>>(&connection).map_err(failed)?;
        let handle = queue.handle();
        let manager: XxHotkeyManagerV1 = globals.bind(&handle, 1..=1, ()).map_err(|_| {
            PlatformError::Unavailable("this compositor has no xx_hotkey_manager_v1".into())
        })?;
        manager.set_app_id("kite".into());
        std::thread::spawn(move || {
            let mut state = State(on_event);
            // Ends with the connection, when the compositor goes away.
            while queue.blocking_dispatch(&mut state).is_ok() {}
        });
        Ok(Self {
            connection,
            queue: handle,
            manager,
            bound: Mutex::default(),
        })
    }

    /// Ask for `chord`. The answer arrives as an event.
    pub fn bind(&self, key: K, chord: Chord, description: &str) {
        self.unbind(key);
        let hotkey = self.manager.create_hotkey(&self.queue, key);
        hotkey.set_description(description.into());
        hotkey.set_key_trigger(chord.keysym, Modifiers::from_bits_truncate(chord.mods));
        hotkey.commit();
        self.bound().insert(key, hotkey);
        let _ = self.connection.flush();
    }

    pub fn unbind(&self, key: K) {
        if let Some(hotkey) = self.bound().remove(&key) {
            hotkey.destroy();
            let _ = self.connection.flush();
        }
    }

    fn bound(&self) -> std::sync::MutexGuard<'_, HashMap<K, XxHotkeyV1>> {
        self.bound.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<K: Copy + Send + Sync + 'static> Dispatch<XxHotkeyV1, K> for State<K> {
    fn event(
        state: &mut Self,
        _: &XxHotkeyV1,
        event: Event,
        key: &K,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let event = match event {
            Event::Bound => HotkeyEvent::Bound,
            Event::Denied { message, .. } => HotkeyEvent::Refused(message),
            Event::Revoked { message } => HotkeyEvent::Refused(message),
            Event::Triggered { .. } => HotkeyEvent::Pressed,
            Event::Released { .. } => HotkeyEvent::Released,
        };
        (state.0)(*key, event);
    }
}

impl<K: 'static> Dispatch<wl_registry::WlRegistry, GlobalListContents> for State<K> {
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

delegate_noop!(@<K: 'static> State<K>: XxHotkeyManagerV1);
