//! The general pasteboard (save and restore every item in every format) and
//! a synthetic ⌘C, for the clipboard fallback.

use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardTypeString, NSPasteboardWriting};
use objc2_foundation::{NSArray, NSData, NSString};

use crate::clipboard::{Keys, Pasteboard};
use crate::{Error, Result};

/// `kVK_ANSI_C`.
const KEY_C: u16 = 8;

pub struct GeneralPasteboard;

/// Every item on the pasteboard as `(type, data)` pairs.
pub type SavedItems = Vec<Vec<(Retained<NSString>, Retained<NSData>)>>;

fn general() -> Retained<NSPasteboard> {
    NSPasteboard::generalPasteboard()
}

impl Pasteboard for GeneralPasteboard {
    type Saved = SavedItems;

    fn change_count(&self) -> i64 {
        general().changeCount() as i64
    }

    fn save(&self) -> SavedItems {
        let Some(items) = general().pasteboardItems() else {
            return Vec::new();
        };
        items
            .iter()
            .map(|item| {
                item.types()
                    .iter()
                    .filter_map(|t| item.dataForType(&t).map(|d| (t.clone(), d)))
                    .collect()
            })
            .collect()
    }

    fn restore(&self, saved: SavedItems) {
        let pb = general();
        pb.clearContents();
        if saved.is_empty() {
            return;
        }
        let items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = saved
            .iter()
            .map(|pairs| {
                let item = NSPasteboardItem::new();
                for (t, d) in pairs {
                    item.setData_forType(d, t);
                }
                ProtocolObject::from_retained(item)
            })
            .collect();
        pb.writeObjects(&NSArray::from_retained_slice(&items));
    }

    fn read_text(&self) -> Option<String> {
        // SAFETY: reading an AppKit-provided constant.
        let string_type = unsafe { NSPasteboardTypeString };
        general().stringForType(string_type).map(|s| s.to_string())
    }
}

pub struct KeyboardCopy;

impl Keys for KeyboardCopy {
    fn send_copy(&self) -> Result<()> {
        let fail = |what: &str| Error::Platform(format!("cannot {what} for ⌘C"));
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
            .map_err(|()| fail("create an event source"))?;
        for down in [true, false] {
            let event = CGEvent::new_keyboard_event(source.clone(), KEY_C, down)
                .map_err(|()| fail("create a key event"))?;
            // Only ⌘, even if the user still holds the hotkey's modifiers.
            event.set_flags(CGEventFlags::CGEventFlagCommand);
            event.post(CGEventTapLocation::HID);
        }
        Ok(())
    }
}
