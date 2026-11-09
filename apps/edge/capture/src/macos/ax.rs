//! A small safe wrapper around AXUIElement: copy attributes as Core
//! Foundation values and convert the common ones (strings, URLs, elements,
//! ranges, text markers).

use std::ffi::c_void;
use std::ptr;

use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFRange, CFType, CFTypeRef, TCFType, kCFAllocatorDefault};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::CFString;
use core_foundation::url::CFURL;

use super::ffi::*;

/// An owned accessibility element. Cloning retains the same element;
/// equality is `CFEqual`, the same UI element.
#[derive(Clone, PartialEq)]
pub struct Element(CFType);

/// Wraps a +1 (create/copy rule) reference, or `None` for null.
fn owned(r: CFTypeRef) -> Option<CFType> {
    if r.is_null() {
        None
    } else {
        // SAFETY: `r` is a non-null CF object we own (create/copy rule).
        Some(unsafe { CFType::wrap_under_create_rule(r) })
    }
}

impl Element {
    pub fn system_wide() -> Self {
        // SAFETY: returns a new, non-null element (create rule).
        Self(owned(unsafe { AXUIElementCreateSystemWide() }).expect("system-wide element"))
    }

    pub fn application(pid: Pid) -> Self {
        // SAFETY: returns a new, non-null element (create rule).
        Self(owned(unsafe { AXUIElementCreateApplication(pid) }).expect("application element"))
    }

    fn from_value(v: CFType) -> Option<Self> {
        // SAFETY: plain type id lookup.
        (v.type_of() == unsafe { AXUIElementGetTypeID() }).then_some(Self(v))
    }

    fn raw(&self) -> AXUIElementRef {
        self.0.as_CFTypeRef()
    }

    /// Caps how long one call may block on an unresponsive app.
    pub fn set_timeout(&self, seconds: f32) {
        // SAFETY: valid element.
        unsafe { AXUIElementSetMessagingTimeout(self.raw(), seconds) };
    }

    pub fn pid(&self) -> Option<Pid> {
        let mut pid = 0;
        // SAFETY: valid element, `pid` is a valid out pointer.
        let err = unsafe { AXUIElementGetPid(self.raw(), &mut pid) };
        (err == AX_SUCCESS).then_some(pid)
    }

    pub fn attr(&self, name: &str) -> Result<CFType, AXError> {
        let name = CFString::new(name);
        let mut out: CFTypeRef = ptr::null();
        // SAFETY: valid element and attribute name; `out` receives a +1 value.
        let err = unsafe {
            AXUIElementCopyAttributeValue(self.raw(), name.as_concrete_TypeRef(), &mut out)
        };
        if err != AX_SUCCESS {
            return Err(err);
        }
        owned(out).ok_or(err)
    }

    pub fn param(&self, name: &str, param: &CFType) -> Result<CFType, AXError> {
        let name = CFString::new(name);
        let mut out: CFTypeRef = ptr::null();
        // SAFETY: valid element, name and parameter; `out` receives a +1 value.
        let err = unsafe {
            AXUIElementCopyParameterizedAttributeValue(
                self.raw(),
                name.as_concrete_TypeRef(),
                param.as_CFTypeRef(),
                &mut out,
            )
        };
        if err != AX_SUCCESS {
            return Err(err);
        }
        owned(out).ok_or(err)
    }

    pub fn set_bool(&self, name: &str, value: bool) -> AXError {
        let name = CFString::new(name);
        let value = if value {
            CFBoolean::true_value()
        } else {
            CFBoolean::false_value()
        };
        // SAFETY: valid element, name and value.
        unsafe {
            AXUIElementSetAttributeValue(
                self.raw(),
                name.as_concrete_TypeRef(),
                value.as_CFTypeRef(),
            )
        }
    }

    pub fn string(&self, name: &str) -> Option<String> {
        self.attr(name).ok().and_then(|v| to_string(&v))
    }

    pub fn element(&self, name: &str) -> Option<Element> {
        self.attr(name).ok().and_then(Element::from_value)
    }

    /// A `CFRange` attribute (e.g. `AXSelectedTextRange`) as UTF-16 offsets.
    pub fn range(&self, name: &str) -> Option<(usize, usize)> {
        self.attr(name).ok().and_then(|v| range_of(&v))
    }

    /// A parameterized attribute that returns an element, such as
    /// `AXUIElementForTextMarker`.
    pub fn element_for(&self, name: &str, param: &CFType) -> Option<Element> {
        self.param(name, param).ok().and_then(Element::from_value)
    }

    pub fn children(&self) -> Vec<Element> {
        let Ok(v) = self.attr("AXChildren") else {
            return Vec::new();
        };
        if v.type_of() != CFArray::<CFType>::type_id() {
            return Vec::new();
        }
        // SAFETY: checked to be a CFArray; the get rule retains it while `v`
        // keeps its own reference.
        let array: CFArray<CFType> =
            unsafe { CFArray::wrap_under_get_rule(v.as_CFTypeRef() as CFArrayRef) };
        array
            .iter()
            .filter_map(|v| Element::from_value((*v).clone()))
            .collect()
    }

    pub fn role(&self) -> Option<String> {
        self.string("AXRole")
    }

    pub fn attribute_names(&self) -> Vec<String> {
        let mut out: CFTypeRef = ptr::null();
        // SAFETY: valid element; `out` receives a +1 CFArray of CFStrings.
        let err = unsafe { AXUIElementCopyAttributeNames(self.raw(), &mut out) };
        names(err, out)
    }

    pub fn parameterized_attribute_names(&self) -> Vec<String> {
        let mut out: CFTypeRef = ptr::null();
        // SAFETY: as above.
        let err = unsafe { AXUIElementCopyParameterizedAttributeNames(self.raw(), &mut out) };
        names(err, out)
    }

    /// This element and its ancestors, nearest first, at most `max`.
    pub fn ancestors(self, max: usize) -> Vec<Element> {
        let mut out = vec![self];
        while out.len() < max {
            match out.last().and_then(|e| e.element("AXParent")) {
                Some(parent) => out.push(parent),
                None => break,
            }
        }
        out
    }
}

fn names(err: AXError, out: CFTypeRef) -> Vec<String> {
    if err != AX_SUCCESS || out.is_null() {
        return Vec::new();
    }
    // SAFETY: on success `out` is a +1 CFArray.
    let array: CFArray<CFType> = unsafe { CFArray::wrap_under_create_rule(out as CFArrayRef) };
    array.iter().filter_map(|v| to_string(&v)).collect()
}

/// A CFString or CFURL as a Rust string.
pub fn to_string(v: &CFType) -> Option<String> {
    if let Some(s) = v.downcast::<CFString>() {
        return Some(s.to_string());
    }
    v.downcast::<CFURL>().map(|u| u.get_string().to_string())
}

fn range_of(v: &CFType) -> Option<(usize, usize)> {
    // SAFETY: type checks before reading the value into a CFRange.
    unsafe {
        if v.type_of() != AXValueGetTypeID()
            || AXValueGetType(v.as_CFTypeRef()) != AX_VALUE_CF_RANGE
        {
            return None;
        }
        let mut r = CFRange {
            location: 0,
            length: 0,
        };
        let ok = AXValueGetValue(
            v.as_CFTypeRef(),
            AX_VALUE_CF_RANGE,
            (&mut r as *mut CFRange).cast::<c_void>(),
        );
        (ok != 0 && r.location >= 0 && r.length >= 0)
            .then_some((r.location as usize, r.length as usize))
    }
}

/// An AXValue holding a UTF-16 range, for parameterized attributes such as
/// `AXStringForRange`.
pub fn range_value(location: usize, length: usize) -> Option<CFType> {
    let r = CFRange {
        location: location as isize,
        length: length as isize,
    };
    // SAFETY: `r` is a valid CFRange for kAXValueCFRangeType.
    owned(unsafe { AXValueCreate(AX_VALUE_CF_RANGE, (&r as *const CFRange).cast::<c_void>()) })
}

/// Text markers (WebKit and Chromium web content).
pub mod markers {
    use super::*;

    pub fn is_range(v: &CFType) -> bool {
        // SAFETY: plain type id lookup.
        v.type_of() == unsafe { AXTextMarkerRangeGetTypeID() }
    }

    pub fn start(range: &CFType) -> Option<CFType> {
        // SAFETY: `range` is a text marker range (checked by callers); copy rule.
        is_range(range)
            .then(|| owned(unsafe { AXTextMarkerRangeCopyStartMarker(range.as_CFTypeRef()) }))
            .flatten()
    }

    pub fn end(range: &CFType) -> Option<CFType> {
        // SAFETY: as above.
        is_range(range)
            .then(|| owned(unsafe { AXTextMarkerRangeCopyEndMarker(range.as_CFTypeRef()) }))
            .flatten()
    }

    pub fn range(start: &CFType, end: &CFType) -> Option<CFType> {
        // SAFETY: both are text markers from the same element tree; create rule.
        owned(unsafe {
            AXTextMarkerRangeCreate(
                kCFAllocatorDefault,
                start.as_CFTypeRef(),
                end.as_CFTypeRef(),
            )
        })
    }
}

/// Whether this process may use the Accessibility API. With `prompt`, macOS
/// shows its "allow in System Settings" dialog if not.
pub fn is_trusted(prompt: bool) -> bool {
    if !prompt {
        // SAFETY: no arguments.
        return unsafe { AXIsProcessTrusted() } != 0;
    }
    // SAFETY: the key is a valid CFString constant from HIServices.
    let key = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
    let options = CFDictionary::from_CFType_pairs(&[(key, CFBoolean::true_value())]);
    // SAFETY: valid dictionary.
    unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) != 0 }
}
