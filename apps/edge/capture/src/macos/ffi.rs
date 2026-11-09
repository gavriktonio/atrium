//! The few HIServices (Accessibility) functions we call, declared by hand.
//! Signatures follow `AXUIElement.h`, `AXValue.h` and `AXTextMarker.h`.

use std::ffi::c_void;

use core_foundation::base::{CFAllocatorRef, CFTypeID, CFTypeRef};
use core_foundation::dictionary::CFDictionaryRef;
use core_foundation::string::CFStringRef;

pub type AXUIElementRef = CFTypeRef;
pub type AXValueRef = CFTypeRef;
pub type AXTextMarkerRef = CFTypeRef;
pub type AXTextMarkerRangeRef = CFTypeRef;
pub type AXError = i32;
pub type Pid = i32;

pub const AX_SUCCESS: AXError = 0;
/// `kAXValueCFRangeType`.
pub const AX_VALUE_CF_RANGE: u32 = 4;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    pub static kAXTrustedCheckOptionPrompt: CFStringRef;

    pub fn AXIsProcessTrusted() -> u8;
    pub fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> u8;

    pub fn AXUIElementGetTypeID() -> CFTypeID;
    pub fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    pub fn AXUIElementCreateApplication(pid: Pid) -> AXUIElementRef;
    pub fn AXUIElementGetPid(element: AXUIElementRef, pid: *mut Pid) -> AXError;
    pub fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, seconds: f32) -> AXError;
    pub fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    pub fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> AXError;
    pub fn AXUIElementCopyAttributeNames(element: AXUIElementRef, names: *mut CFTypeRef)
    -> AXError;
    pub fn AXUIElementCopyParameterizedAttributeNames(
        element: AXUIElementRef,
        names: *mut CFTypeRef,
    ) -> AXError;
    pub fn AXUIElementCopyParameterizedAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        parameter: CFTypeRef,
        result: *mut CFTypeRef,
    ) -> AXError;

    pub fn AXValueGetTypeID() -> CFTypeID;
    pub fn AXValueGetType(value: AXValueRef) -> u32;
    pub fn AXValueGetValue(value: AXValueRef, kind: u32, out: *mut c_void) -> u8;
    pub fn AXValueCreate(kind: u32, value: *const c_void) -> AXValueRef;

    pub fn AXTextMarkerRangeGetTypeID() -> CFTypeID;
    pub fn AXTextMarkerRangeCreate(
        allocator: CFAllocatorRef,
        start: AXTextMarkerRef,
        end: AXTextMarkerRef,
    ) -> AXTextMarkerRangeRef;
    pub fn AXTextMarkerRangeCopyStartMarker(range: AXTextMarkerRangeRef) -> AXTextMarkerRef;
    pub fn AXTextMarkerRangeCopyEndMarker(range: AXTextMarkerRangeRef) -> AXTextMarkerRef;
}
