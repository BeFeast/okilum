use super::*;
use std::{
    cell::Cell,
    ffi::{c_ulong, c_void},
    ptr,
    sync::OnceLock,
};

static OPEN: OnceLock<async_channel::Sender<Option<String>>> = OnceLock::new();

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

#[derive(Clone, Copy)]
struct Registration {
    listening: bool,
    key: Option<(Shortcut, HotKeyRef, u32)>,
}

thread_local! {
    static REGISTRATION: Cell<Registration> = const {
        Cell::new(Registration { listening: false, key: None })
    };
}

extern "C" fn pressed(_: *mut c_void, event: EventRef, _: *mut c_void) -> i32 {
    let mut id = HotKeyId {
        signature: 0,
        id: 0,
    };
    // Carbon invokes this handler on AppKit's event thread with a live event.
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
    if status != 0 || id.signature != SIGNATURE {
        return NOT_HANDLED;
    }
    if let Some(sender) = OPEN.get() {
        let _ = sender.try_send(None);
    }
    0
}

gpui::actions!(okilum, [NewDraftWindow]);

pub(super) fn install(
    sender: async_channel::Sender<Option<String>>,
    session: Option<PathBuf>,
    cx: &mut App,
) {
    let _ = OPEN.set(sender);
    cx.on_action(move |_: &NewDraftWindow, cx| {
        super::open(session.clone(), None, cx);
    });
    cx.set_dock_menu(vec![gpui::MenuItem::action("New draft", NewDraftWindow)]);
}

pub(super) fn set(key: Option<Shortcut>) -> anyhow::Result<()> {
    REGISTRATION.with(|slot| {
        let mut registration = slot.get();
        let result = update(&mut registration, key);
        slot.set(registration);
        result
    })
}

fn update(registration: &mut Registration, key: Option<Shortcut>) -> anyhow::Result<()> {
    let previous = registration.key;
    if previous.map(|(key, _, _)| key) == key {
        return Ok(());
    }
    // Carbon hotkeys and their application event handler are main-thread owned.
    unsafe {
        let Some(key) = key else {
            if let Some((_, handle, _)) = previous {
                check(UnregisterEventHotKey(handle))?;
                registration.key = None;
            }
            return Ok(());
        };
        let target = GetApplicationEventTarget();
        if !registration.listening {
            let event = EventType {
                class: u32::from_be_bytes(*b"keyb"),
                kind: 5,
            };
            check(InstallEventHandler(
                target,
                pressed,
                1,
                &event,
                ptr::null_mut(),
                ptr::null_mut(),
            ))?;
            registration.listening = true;
        }
        let id = previous.map_or(1, |(_, _, id)| 3 - id);
        let (code, modifiers) = native_key(key);
        let mut handle = ptr::null_mut();
        // Reserve the replacement before dropping the previous binding.
        check(RegisterEventHotKey(
            code,
            modifiers,
            HotKeyId {
                signature: SIGNATURE,
                id,
            },
            target,
            1,
            &mut handle,
        ))?;
        if let Some((_, old_handle, _)) = previous {
            let status = UnregisterEventHotKey(old_handle);
            if status != 0 {
                let _ = UnregisterEventHotKey(handle);
                return check(status);
            }
        }
        registration.key = Some((key, handle, id));
    }
    Ok(())
}

fn native_key(key: Shortcut) -> (u32, u32) {
    // Carbon ANSI virtual key positions A–Z and 0–9.
    const LETTERS: [u32; 26] = [
        0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16,
        6,
    ];
    const DIGITS: [u32; 10] = [29, 18, 19, 20, 21, 23, 22, 26, 28, 25];
    let code = if key.key.is_ascii_digit() {
        DIGITS[usize::from(key.key - b'0')]
    } else {
        LETTERS[usize::from(key.key - b'A')]
    };
    let modifiers = (u32::from(key.control) << 12)
        | (u32::from(key.alt) << 11)
        | (u32::from(key.shift) << 9)
        | (u32::from(key.super_key) << 8);
    (code, modifiers)
}

fn check(status: i32) -> anyhow::Result<()> {
    anyhow::ensure!(
        status == 0,
        "macOS rejected the shortcut (error {status}). It may already be in use."
    );
    Ok(())
}
