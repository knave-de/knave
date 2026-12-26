//! `zwp_virtual_keyboard_v1` input: keymap activation and modifier requests.
//!
//! A virtual keyboard's keycodes and modifier masks only mean something under
//! the keymap its client uploaded (wtype, for example, maps `v` to keycode 1).
//! The seat switches to that keymap while the device sends input and switches
//! back on the next physical key or when the device goes away.

use std::{collections::HashMap, io, os::fd::BorrowedFd, os::unix::fs::FileExt};

use smithay::{
    backend::input::{Event, InputEvent, KeyboardKeyEvent},
    input::keyboard::{KeymapFile, xkb},
    wayland::virtual_keyboard::{
        VirtualKeyboardBackend, VirtualKeyboardDevice, VirtualKeyboardSpecialEvent,
    },
};

use crate::state::Villain;

/// Unused key appended by [`pad_keymap`]; X11 key names have at most four characters.
const PAD_KEY_NAME: &str = "KNPD";
/// The pad key has no modifier map, so its compat entry sets no modifiers.
const PAD_KEYSYM: &str = "Shift_L";
/// Highest keycode XWayland can represent.
const MAX_X11_KEYCODE: u32 = 255;

#[derive(Default)]
pub(crate) struct VirtualKeymapState {
    /// Device whose keymap the seat uses, with the seat keymap to restore.
    active: Option<(VirtualKeyboardDevice, KeymapFile)>,
    /// Depressed/latched bits set by `no_keymap` devices, which share the
    /// seat's xkb state and are not reset when they disappear.
    shared_masks: HashMap<VirtualKeyboardDevice, (u32, u32)>,
}

pub(crate) fn process_event(state: &mut Villain, event: InputEvent<VirtualKeyboardBackend>) {
    match event {
        InputEvent::Keyboard { event } => {
            let device = event.device();
            activate(state, &device);
            let bypass_ime_grab = {
                use smithay::wayland::input_method::InputMethodSeat;
                let grab_client = state.seat.input_method().keyboard_grab_client();
                grab_client.is_some() && device.client() == grab_client
            };
            crate::keybinds::handle_keyboard_key_from_source_ex(
                state,
                device.source(),
                event.key_code(),
                event.state(),
                event.time().millis(),
                bypass_ime_grab,
            );
        }
        InputEvent::Special(VirtualKeyboardSpecialEvent::Modifiers {
            device,
            mods_depressed,
            mods_latched,
            mods_locked,
            group,
        }) => {
            activate(state, &device);
            if device.keymap().is_none() {
                state
                    .virtual_keymap
                    .shared_masks
                    .insert(device, (mods_depressed, mods_latched));
            }
            let keyboard = state.keyboard.clone();
            keyboard.with_xkb_state(state, |mut context| {
                context.set_modifier_mask(mods_depressed, mods_latched, mods_locked, group)
            });
        }
        InputEvent::Special(VirtualKeyboardSpecialEvent::KeymapChanged { device }) => {
            // Inactive devices pick up their new keymap on their next input.
            if is_active(state, &device) {
                restore_seat_keymap(state);
                activate(state, &device);
            }
        }
        InputEvent::DeviceRemoved { device } => {
            if is_active(state, &device) {
                // Rebuilding the seat xkb state drops the device's modifiers.
                restore_seat_keymap(state);
            }
            if let Some(masks) = state.virtual_keymap.shared_masks.remove(&device) {
                clear_shared_mask(state, masks);
            }
        }
        _ => {}
    }
}

/// Restore the seat keymap before handling physical keyboard input.
pub(crate) fn restore_seat_keymap(state: &mut Villain) {
    let Some((_, seat_keymap)) = state.virtual_keymap.active.take() else {
        return;
    };
    let keyboard = state.keyboard.clone();
    if let Err(error) = keyboard.set_keymap_from_keymap_file(state, seat_keymap) {
        tracing::error!(
            ?error,
            "could not restore the seat keymap after virtual keyboard input"
        );
    }
}

fn is_active(state: &Villain, device: &VirtualKeyboardDevice) -> bool {
    state
        .virtual_keymap
        .active
        .as_ref()
        .is_some_and(|(owner, _)| owner == device)
}

fn activate(state: &mut Villain, device: &VirtualKeyboardDevice) {
    let Some(keymap) = device.keymap() else {
        // `no_keymap` devices send keycodes for the seat keymap.
        restore_seat_keymap(state);
        return;
    };
    if is_active(state, device) {
        return;
    }
    let keymap = match pad_keymap(&keymap) {
        Ok(Some(padded)) => padded,
        Ok(None) => keymap,
        Err(error) => {
            tracing::warn!(
                %error,
                "could not pad a virtual keyboard keymap; GTK3 and XWayland may miss its last key"
            );
            keymap
        }
    };
    let keyboard = state.keyboard.clone();
    let seat_keymap = match state.virtual_keymap.active.take() {
        Some((_, seat_keymap)) => seat_keymap,
        None => keyboard.keymap_file(),
    };
    match keyboard.set_keymap_from_keymap_file(state, keymap) {
        Ok(()) => state.virtual_keymap.active = Some((device.clone(), seat_keymap)),
        Err(error) => {
            tracing::warn!(?error, "could not activate a virtual keyboard keymap");
            // A previous virtual keymap may still be loaded; return to the seat's.
            state.virtual_keymap.active = Some((device.clone(), seat_keymap));
            restore_seat_keymap(state);
        }
    }
}

#[derive(Debug)]
enum PadError {
    Read(io::Error),
    Compile,
    MissingSection(&'static str),
}

impl std::fmt::Display for PadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(error) => write!(f, "could not read the keymap: {error}"),
            Self::Compile => f.write_str("the keymap does not compile"),
            Self::MissingSection(section) => write!(f, "the keymap has no {section} section"),
        }
    }
}

impl std::error::Error for PadError {}

impl From<io::Error> for PadError {
    fn from(error: io::Error) -> Self {
        Self::Read(error)
    }
}

/// Append an unused key above every key of a client keymap.
///
/// wtype's Ctrl+V keymap has one key, `v`, and two consumers mishandle it:
/// - GTK3 searches keycodes below the keymap maximum when matching shortcuts,
///   so it never finds the highest key;
/// - libxkbcommon serializes a keymap without unused compat entries, and
///   XWayland rejects one whose keys need no interpretation, falling back to
///   its default keymap.
///
/// The pad key's keysym keeps one compat entry; it is outside the client's
/// keymap, so the client never presses it. Returns `None` when the keymap has
/// no room below the X11 keycode limit.
fn pad_keymap(keymap: &KeymapFile) -> Result<Option<KeymapFile>, PadError> {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let compile = |source: String| {
        xkb::Keymap::new_from_string(
            &context,
            source,
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .ok_or(PadError::Compile)
    };
    let client = compile(keymap_text(keymap)?)?;
    let pad = client.max_keycode().raw() + 1;
    if pad > MAX_X11_KEYCODE || client.key_by_name(PAD_KEY_NAME).is_some() {
        return Ok(None);
    }
    // Insert into libxkbcommon's own serialization, not the client's text.
    let source = client.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
    let source = insert_into_section(
        &source,
        "xkb_keycodes",
        &format!("<{PAD_KEY_NAME}> = {pad};"),
    )?;
    let source = insert_into_section(
        &source,
        "xkb_compatibility",
        &format!(
            "interpret {PAD_KEYSYM}+AnyOfOrNone(all) {{ action= SetMods(modifiers=modMapMods); }};"
        ),
    )?;
    let source = insert_into_section(
        &source,
        "xkb_symbols",
        &format!("key <{PAD_KEY_NAME}> {{ [ {PAD_KEYSYM} ] }};"),
    )?;
    Ok(Some(KeymapFile::new(&compile(source)?)))
}

fn insert_into_section(
    source: &str,
    section: &'static str,
    line: &str,
) -> Result<String, PadError> {
    let start = source
        .find(section)
        .ok_or(PadError::MissingSection(section))?;
    let body = start
        + source[start..]
            .find('{')
            .ok_or(PadError::MissingSection(section))?
        + 1;
    Ok(format!("{}\n\t{line}{}", &source[..body], &source[body..]))
}

fn keymap_text(keymap: &KeymapFile) -> io::Result<String> {
    let mut text = Err(io::Error::other("the keymap file was not provided"));
    keymap.with_fd(true, |fd, size| text = read_keymap_fd(fd, size))?;
    text
}

fn read_keymap_fd(fd: BorrowedFd<'_>, size: usize) -> io::Result<String> {
    let file = std::fs::File::from(fd.try_clone_to_owned()?);
    let mut bytes = vec![0; size];
    // Positional reads leave the shared keymap file offset alone.
    file.read_exact_at(&mut bytes, 0)?;
    // The keymap size includes its terminating NUL.
    let end = bytes.iter().position(|byte| *byte == 0).unwrap_or(size);
    bytes.truncate(end);
    String::from_utf8(bytes).map_err(io::Error::other)
}

fn clear_shared_mask(state: &mut Villain, (depressed, latched): (u32, u32)) {
    if depressed == 0 && latched == 0 {
        return;
    }
    let keyboard = state.keyboard.clone();
    let current = keyboard.modifier_state().serialized;
    keyboard.with_xkb_state(state, |mut context| {
        context.set_modifier_mask(
            current.depressed & !depressed,
            current.latched & !latched,
            current.locked,
            current.layout_effective,
        )
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// wtype 0.4's keymap for `wtype -M ctrl -k v -m ctrl`.
    const WTYPE_KEYMAP: &str = "xkb_keymap {\nxkb_keycodes \"(unnamed)\" {\nminimum = 8;\nmaximum = 10;\n<K1> = 9;\n};\nxkb_types \"(unnamed)\" { include \"complete\" };\nxkb_compatibility \"(unnamed)\" { include \"complete\" };\nxkb_symbols \"(unnamed)\" {\nkey <K1> {[v]};\n};\n};\n";

    fn compile(source: &str) -> xkb::Keymap {
        xkb::Keymap::new_from_string(
            &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            source.to_owned(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .unwrap()
    }

    fn sent_to_clients(keymap: &KeymapFile) -> xkb::Keymap {
        compile(&keymap_text(keymap).unwrap())
    }

    #[test]
    fn pads_a_keymap_whose_last_key_is_the_shortcut_key() {
        let client = KeymapFile::new(&compile(WTYPE_KEYMAP));
        assert_eq!(sent_to_clients(&client).max_keycode().raw(), 9);

        let padded = pad_keymap(&client).unwrap().unwrap();
        // XWayland cannot load a keymap whose only compat entry is the
        // VoidSymbol placeholder libxkbcommon writes when none are used.
        let text = keymap_text(&padded).unwrap();
        let real_interpret = |text: &str| {
            text.lines().any(|line| {
                let line = line.trim_start();
                line.starts_with("interpret ") && !line.contains("VoidSymbol")
            })
        };
        assert!(!real_interpret(&keymap_text(&client).unwrap()));
        assert!(real_interpret(&text), "{text}");
        let padded = compile(&text);
        assert_eq!(padded.max_keycode().raw(), 10);
        assert_eq!(
            padded.key_by_name(PAD_KEY_NAME).map(|key| key.raw()),
            Some(10)
        );
        let v = padded.key_get_syms_by_level(xkb::Keycode::new(9), 0, 0);
        assert_eq!(v, [xkb::Keysym::from(xkb::keysyms::KEY_v)]);
    }

    #[test]
    fn leaves_a_keymap_at_the_x11_keycode_limit_unchanged() {
        let full = WTYPE_KEYMAP.replace("maximum = 10;\n<K1> = 9;", "maximum = 255;\n<K1> = 255;");
        let client = KeymapFile::new(&compile(&full));
        assert!(pad_keymap(&client).unwrap().is_none());
    }
}
