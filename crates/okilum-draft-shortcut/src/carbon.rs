use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    ffi::{c_ulong, c_void},
    ptr,
};

type EventRef = *mut c_void;
type HotKeyRef = *mut c_void;

#[repr(C)]
struct EventType {
    class: u32,
    kind: u32,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct HotKeyId {
    signature: u32,
    id: u32,
}

const SIGNATURE: u32 = u32::from_be_bytes(*b"OkDr");
const NOT_HANDLED: i32 = -9874;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn RemoveEventHandler(handler: *mut c_void) -> i32;
    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: extern "C" fn(*mut c_void, EventRef, *mut c_void) -> i32,
        count: c_ulong,
        types: *const EventType,
        context: *mut c_void,
        installed: *mut *mut c_void,
    ) -> i32;
    fn GetEventParameter(
        event: EventRef,
        name: u32,
        kind: u32,
        actual_type: *mut u32,
        capacity: c_ulong,
        actual_size: *mut c_ulong,
        data: *mut c_void,
    ) -> i32;
    fn RegisterEventHotKey(
        code: u32,
        modifiers: u32,
        id: HotKeyId,
        target: *mut c_void,
        options: u32,
        registration: *mut HotKeyRef,
    ) -> i32;
    fn UnregisterEventHotKey(registration: HotKeyRef) -> i32;
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Key {
    code: u32,
    modifiers: u32,
}

type Binding = (Key, HotKeyRef, u32);

pub struct HotKey {
    handler: *mut c_void,
}

thread_local! {
    static BINDING: Cell<Option<Binding>> = const { Cell::new(None) };
    static CALLBACK: Cell<Option<fn()>> = const { Cell::new(None) };
}

extern "C" fn released(_: *mut c_void, event: EventRef, _: *mut c_void) -> i32 {
    let mut id = HotKeyId {
        signature: 0,
        id: 0,
    };
    // Carbon invokes this on AppKit's event thread with a live event.
    let status = unsafe {
        GetEventParameter(
            event,
            u32::from_be_bytes(*b"----"),
            u32::from_be_bytes(*b"hkid"),
            ptr::null_mut(),
            size_of::<HotKeyId>() as c_ulong,
            ptr::null_mut(),
            (&raw mut id).cast(),
        )
    };
    if status != 0
        || id.signature != SIGNATURE
        || !BINDING
            .get()
            .is_some_and(|(_, _, current)| current == id.id)
    {
        return NOT_HANDLED;
    }
    if let Some(callback) = CALLBACK.get() {
        callback();
    }
    0
}

impl HotKey {
    pub fn install(_: objc2::MainThreadMarker, callback: fn()) -> anyhow::Result<Self> {
        anyhow::ensure!(
            CALLBACK.get().is_none(),
            "Shortcut event handler already installed"
        );
        let event = EventType {
            class: u32::from_be_bytes(*b"keyb"),
            // Release fires once even when the chord is held through key repeat.
            kind: 6,
        };
        let mut handler = ptr::null_mut();
        // The caller has a main-thread marker and owns the matching handler.
        unsafe {
            check(InstallEventHandler(
                GetApplicationEventTarget(),
                released,
                1,
                &event,
                ptr::null_mut(),
                &mut handler,
            ))?;
        }
        CALLBACK.set(Some(callback));
        Ok(Self { handler })
    }

    pub fn key(&self) -> Option<Key> {
        BINDING.get().map(|(key, _, _)| key)
    }

    pub fn set(&self, key: Option<Key>) -> anyhow::Result<()> {
        let previous = BINDING.get();
        if self.key() == key {
            return Ok(());
        }
        // Both the handler and registrations are main-thread owned.
        unsafe {
            let Some(key) = key else {
                if let Some((_, handle, _)) = previous {
                    check(UnregisterEventHotKey(handle))?;
                    BINDING.set(None);
                }
                return Ok(());
            };
            let id = previous.map_or(1, |(_, _, id)| 3 - id);
            let mut handle = ptr::null_mut();
            // Reserve the replacement before dropping the previous binding.
            check(RegisterEventHotKey(
                key.code,
                key.modifiers,
                HotKeyId {
                    signature: SIGNATURE,
                    id,
                },
                GetApplicationEventTarget(),
                1, // kEventHotKeyExclusive
                &mut handle,
            ))?;
            if let Some((_, old_handle, _)) = previous {
                let status = UnregisterEventHotKey(old_handle);
                if status != 0 {
                    let _ = UnregisterEventHotKey(handle);
                    return check(status);
                }
            }
            BINDING.set(Some((key, handle, id)));
        }
        Ok(())
    }
}

impl Drop for HotKey {
    fn drop(&mut self) {
        let _ = self.set(None);
        unsafe { RemoveEventHandler(self.handler) };
        CALLBACK.set(None);
    }
}

pub fn native_key(key: u8, control: bool, alt: bool, shift: bool, super_key: bool) -> Key {
    // Carbon ANSI virtual key positions A–Z and 0–9.
    const LETTERS: [u32; 26] = [
        0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16,
        6,
    ];
    const DIGITS: [u32; 10] = [29, 18, 19, 20, 21, 23, 22, 26, 28, 25];
    let code = if key.is_ascii_digit() {
        DIGITS[usize::from(key - b'0')]
    } else {
        LETTERS[usize::from(key - b'A')]
    };
    let modifiers = (u32::from(control) << 12)
        | (u32::from(alt) << 11)
        | (u32::from(shift) << 9)
        | (u32::from(super_key) << 8);
    Key { code, modifiers }
}

fn check(status: i32) -> anyhow::Result<()> {
    anyhow::ensure!(
        status == 0,
        "macOS rejected the shortcut (error {status}). It may already be in use."
    );
    Ok(())
}
