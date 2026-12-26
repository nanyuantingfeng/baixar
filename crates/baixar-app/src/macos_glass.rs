//! Native macOS Liquid Glass backdrop integration (`NSVisualEffectView` + transparent titlebar).
//!
//! Inserts an `NSVisualEffectView` (`UnderWindowBackground` + `BehindWindow` + `Active`) beneath
//! winit/CPUI's transparent `contentView` so desktop wallpaper and behind-window blur shine
//! through CPUI's translucent gradient layers.

use cpui::Ui;

/// Apply real-time behind-window backdrop blur and unified seamless titlebar styling on macOS.
///
/// Returns `true` once attached (or immediately on non-macOS platforms) so callers invoke it once
/// per native window lifecycle.
pub fn attach_native_glass(ui: &Ui<'_>, dark: bool) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::attach(ui, dark)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (ui, dark);
        true
    }
}

/// Returns `true` when the main window is currently visible, un-minimized, on the active Space,
/// and frontmost (focused). When another app/window is in front, this returns `false` so tray
/// toggle switches back to Baixar instead of hiding it.
pub fn is_main_window_frontmost(fallback_visible: bool) -> bool {
    #[cfg(target_os = "macos")]
    {
        let _ = fallback_visible;
        macos::is_main_window_frontmost()
    }
    #[cfg(not(target_os = "macos"))]
    {
        fallback_visible
    }
}

/// Activate the application and bring its existing main window to the foreground (switching Space
/// and deminiaturizing if needed). Safe to call from `App::update` on the main thread.
pub fn bring_main_window_to_front() {
    #[cfg(target_os = "macos")]
    {
        macos::bring_main_window_to_front();
    }
}

/// Activate the application and bring the specific `ui` window to the foreground.
pub fn bring_window_to_front(ui: &Ui<'_>) {
    #[cfg(target_os = "macos")]
    {
        macos::bring_window_to_front(ui);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = ui;
    }
}

/// Returns `true` when the user has enabled macOS System Settings -> Accessibility -> Display ->
/// Reduce Transparency (`accessibilityDisplayShouldReduceTransparency`).
pub fn should_reduce_transparency() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::should_reduce_transparency()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Synchronize the macOS window's `NSAppearance` when the user switches Light / Dark / System mode
/// so `NSVisualEffectView`'s vibrancy tint always matches the active UI theme.
pub fn sync_native_appearance(ui: &Ui<'_>, mode: baixar_core::ThemeMode) {
    #[cfg(target_os = "macos")]
    {
        macos::sync_appearance(ui, mode);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (ui, mode);
    }
}

/// Resolve a LaunchServices-registered macOS bundle identifier for `notify-rust` /
/// `mac-notification-sys` without invoking AppleScript.
///
/// Without an explicit `notify_rust::set_application(...)` call, `mac-notification-sys` falls back
/// to an AppleScript lookup (`get id of application "use_default"`), which causes macOS to pop up
/// a modal `"Choose Application"` dialog (`Where is use_default?`) when a download finishes.
#[cfg(target_os = "macos")]
pub fn resolve_notification_bundle_id() -> String {
    macos::resolve_notification_bundle_id()
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::CString;

    use cpui::Ui;
    use cpui::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use baixar_core::ThemeMode;
    use objc2::encode::{Encode, Encoding};
    use objc2::rc::autoreleasepool;
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};

    /// `NSVisualEffectMaterialUnderWindowBackground` (macOS 10.14+).
    const MATERIAL_UNDER_WINDOW_BACKGROUND: isize = 21;
    /// `NSVisualEffectBlendingModeBehindWindow`.
    const BLENDING_BEHIND_WINDOW: isize = 0;
    /// `NSVisualEffectStateActive` (keeps glass vibrant even when unfocused).
    const STATE_ACTIVE: isize = 1;
    /// `NSViewWidthSizable | NSViewHeightSizable`.
    const AUTORESIZE_WIDTH_HEIGHT: usize = (1 << 1) | (1 << 4);
    /// `NSWindowBelow` (`NSWindowOrderingMode`).
    const ORDER_BELOW: isize = -1;
    /// `NSTitlebarSeparatorStyleNone` (macOS 11+).
    const TITLEBAR_SEPARATOR_NONE: isize = 1;
    /// `NSNormalWindowLevel` (excludes `NSStatusBarWindow` and floating system panels).
    const NORMAL_WINDOW_LEVEL: isize = 0;

    unsafe fn find_primary_ns_window(ns_app: &AnyObject) -> Option<&AnyObject> {
        unsafe {
            let windows: *mut AnyObject = msg_send![ns_app, windows];
            let windows = windows.as_ref()?;
            let count: usize = msg_send![windows, count];
            for i in 0..count {
                let win_ptr: *mut AnyObject = msg_send![windows, objectAtIndex: i];
                let Some(win) = win_ptr.as_ref() else {
                    continue;
                };
                let can_main: Bool = msg_send![win, canBecomeMainWindow];
                let level: isize = msg_send![win, level];
                if can_main.as_bool() && level == NORMAL_WINDOW_LEVEL {
                    return Some(win);
                }
            }
            None
        }
    }

    pub fn is_main_window_frontmost() -> bool {
        // SAFETY: Called on the main UI thread where `NSApplication` and its windows live.
        unsafe {
            let ns_app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let Some(ns_app) = ns_app.as_ref() else {
                return false;
            };
            let is_active: Bool = msg_send![ns_app, isActive];
            if !is_active.as_bool() {
                return false;
            }
            let Some(win) = find_primary_ns_window(ns_app) else {
                return false;
            };
            let visible: Bool = msg_send![win, isVisible];
            let miniaturized: Bool = msg_send![win, isMiniaturized];
            let on_active_space: Bool = msg_send![win, isOnActiveSpace];
            let is_key: Bool = msg_send![win, isKeyWindow];
            let is_main: Bool = msg_send![win, isMainWindow];
            visible.as_bool()
                && !miniaturized.as_bool()
                && on_active_space.as_bool()
                && (is_key.as_bool() || is_main.as_bool())
        }
    }

    unsafe fn activate_and_raise(ns_app: &AnyObject, win: &AnyObject) {
        unsafe {
            let miniaturized: Bool = msg_send![win, isMiniaturized];
            if miniaturized.as_bool() {
                let _: () = msg_send![win, deminiaturize: std::ptr::null::<AnyObject>()];
            }
            // `Accessory` apps must explicitly activate ignoring other apps to come to foreground.
            let _: () = msg_send![ns_app, activateIgnoringOtherApps: Bool::YES];
            let _: () = msg_send![win, makeKeyAndOrderFront: std::ptr::null::<AnyObject>()];
            let _: () = msg_send![win, orderFrontRegardless];
        }
    }

    pub fn bring_main_window_to_front() {
        // SAFETY: Called on the main UI thread.
        unsafe {
            let ns_app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let Some(ns_app) = ns_app.as_ref() else {
                return;
            };
            if let Some(win) = find_primary_ns_window(ns_app) {
                activate_and_raise(ns_app, win);
            } else {
                let _: () = msg_send![ns_app, activateIgnoringOtherApps: Bool::YES];
            }
        }
    }

    pub fn bring_window_to_front(ui: &Ui<'_>) {
        let Ok(handle) = ui.window_handle() else {
            return;
        };
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return;
        };
        // SAFETY: Main-thread access to the live NSWindow obtained from the active winit view.
        unsafe {
            let ns_app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let ns_view: &AnyObject = appkit.ns_view.cast().as_ref();
            let ns_window: *mut AnyObject = msg_send![ns_view, window];
            if let (Some(ns_app), Some(ns_window)) = (ns_app.as_ref(), ns_window.as_ref()) {
                activate_and_raise(ns_app, ns_window);
            }
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NSRect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    }

    // SAFETY: Matches AppKit's 64-bit `NSRect` (`CGRect`) layout on macOS.
    unsafe impl Encode for NSRect {
        const ENCODING: Encoding = Encoding::Struct(
            "CGRect",
            &[
                Encoding::Struct("CGPoint", &[Encoding::Double, Encoding::Double]),
                Encoding::Struct("CGSize", &[Encoding::Double, Encoding::Double]),
            ],
        );
    }

    pub fn should_reduce_transparency() -> bool {
        // SAFETY: Reading an immutable BOOL property on `NSWorkspace.sharedWorkspace` on the main thread.
        unsafe {
            let ws: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
            let Some(ws) = ws.as_ref() else {
                return false;
            };
            let reduced: Bool = msg_send![ws, accessibilityDisplayShouldReduceTransparency];
            reduced.as_bool()
        }
    }

    pub fn attach(ui: &Ui<'_>, dark: bool) -> bool {
        let Ok(handle) = ui.window_handle() else {
            return false;
        };
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return true;
        };

        // SAFETY: `ns_view` is a live `NSView` owned by the active winit window on the main thread.
        autoreleasepool(|_| unsafe {
            let ns_view: &AnyObject = appkit.ns_view.cast().as_ref();
            let ns_window: *mut AnyObject = msg_send![ns_view, window];
            let Some(ns_window) = ns_window.as_ref() else {
                return false;
            };

            // Keep the window non-opaque with near-zero alpha (`0.0001` instead of `clearColor`)
            // so macOS preserves the crisp native window drop shadow while NSVisualEffectView shines through.
            let _: () = msg_send![ns_window, setOpaque: Bool::NO];
            let near_clear: *mut AnyObject = msg_send![
                class!(NSColor),
                colorWithWhite: 0.0_f64,
                alpha: 0.0001_f64
            ];
            if !near_clear.is_null() {
                let _: () = msg_send![ns_window, setBackgroundColor: near_clear];
            }
            let _: () = msg_send![ns_window, setHasShadow: Bool::YES];
            let _: () = msg_send![ns_window, setTitlebarAppearsTransparent: Bool::YES];
            let _: () = msg_send![ns_window, setTitlebarSeparatorStyle: TITLEBAR_SEPARATOR_NONE];

            // Attach NSVisualEffectView inside the window's theme frame behind winit's contentView,
            // guarding against duplicate attachment if `attach` is ever invoked more than once.
            let superview: *mut AnyObject = msg_send![ns_view, superview];
            if let Some(superview) = superview.as_ref()
                && !has_visual_effect_subview(superview)
            {
                let frame: NSRect = msg_send![ns_view, frame];
                let alloc: *mut AnyObject = msg_send![class!(NSVisualEffectView), alloc];
                if !alloc.is_null() {
                    let effect: *mut AnyObject = msg_send![alloc, initWithFrame: frame];
                    if let Some(effect_ref) = effect.as_ref() {
                        let _: () = msg_send![effect_ref, setMaterial: MATERIAL_UNDER_WINDOW_BACKGROUND];
                        let _: () = msg_send![effect_ref, setBlendingMode: BLENDING_BEHIND_WINDOW];
                        let _: () = msg_send![effect_ref, setState: STATE_ACTIVE];
                        let _: () = msg_send![effect_ref, setAutoresizingMask: AUTORESIZE_WIDTH_HEIGHT];
                        let _: () = msg_send![
                            superview,
                            addSubview: effect_ref,
                            positioned: ORDER_BELOW,
                            relativeTo: ns_view
                        ];
                        let _: () = msg_send![effect_ref, release];
                    }
                }
            }

            let initial_mode = if dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            };
            apply_ns_appearance(ns_window, initial_mode);
            true
        })
    }

    unsafe fn has_visual_effect_subview(superview: &AnyObject) -> bool {
        unsafe {
            let subviews: *mut AnyObject = msg_send![superview, subviews];
            let Some(subviews) = subviews.as_ref() else {
                return false;
            };
            let count: usize = msg_send![subviews, count];
            let effect_cls = class!(NSVisualEffectView);
            for i in 0..count {
                let view: *mut AnyObject = msg_send![subviews, objectAtIndex: i];
                if let Some(v) = view.as_ref() {
                    let is_kind: Bool = msg_send![v, isKindOfClass: effect_cls];
                    if is_kind.as_bool() {
                        return true;
                    }
                }
            }
            false
        }
    }

    pub fn sync_appearance(ui: &Ui<'_>, mode: ThemeMode) {
        let Ok(handle) = ui.window_handle() else {
            return;
        };
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return;
        };
        // SAFETY: Main-thread access to the live NSWindow obtained from the active winit view.
        autoreleasepool(|_| unsafe {
            let ns_view: &AnyObject = appkit.ns_view.cast().as_ref();
            let ns_window: *mut AnyObject = msg_send![ns_view, window];
            if let Some(ns_window) = ns_window.as_ref() {
                apply_ns_appearance(ns_window, mode);
            }
        });
    }

    unsafe fn apply_ns_appearance(ns_window: &AnyObject, mode: ThemeMode) {
        let name = match mode {
            ThemeMode::System => {
                let _: () = msg_send![ns_window, setAppearance: std::ptr::null::<AnyObject>()];
                return;
            }
            ThemeMode::Light => "NSAppearanceNameAqua",
            ThemeMode::Dark => "NSAppearanceNameDarkAqua",
        };
        let Ok(cstr) = CString::new(name) else {
            return;
        };
        let ns_str: *mut AnyObject =
            msg_send![class!(NSString), stringWithUTF8String: cstr.as_ptr()];
        if ns_str.is_null() {
            return;
        }
        let appearance: *mut AnyObject =
            msg_send![class!(NSAppearance), appearanceNamed: ns_str];
        if !appearance.is_null() {
            let _: () = msg_send![ns_window, setAppearance: appearance];
        }
    }

    const BAIXAR_BUNDLE_ID: &str = "app.baixar.Baixar";
    const FALLBACK_NOTIFICATION_BUNDLE_ID: &str = "com.apple.Finder";

    pub fn resolve_notification_bundle_id() -> String {
        // SAFETY: `NSBundle.mainBundle` and `-[NSWorkspace URLForApplicationWithBundleIdentifier:]`
        // are thread-safe LaunchServices queries; `autoreleasepool` drains temporary Obj-C objects
        // even when called from the background event-bridge thread.
        autoreleasepool(|_| unsafe {
            let ws: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
            let ws_ref = ws.as_ref();

            // 1. Prefer the running `.app` bundle's own CFBundleIdentifier when registered.
            let main_bundle: *mut AnyObject = msg_send![class!(NSBundle), mainBundle];
            if let Some(bundle) = main_bundle.as_ref() {
                let bid_ns: *mut AnyObject = msg_send![bundle, bundleIdentifier];
                if !bid_ns.is_null() {
                    let utf8: *const std::ffi::c_char = msg_send![bid_ns, UTF8String];
                    if !utf8.is_null() {
                        let bid = std::ffi::CStr::from_ptr(utf8).to_string_lossy();
                        let trimmed = bid.trim();
                        if !trimmed.is_empty()
                            && ws_ref.is_some_and(|w| is_bundle_id_registered(w, trimmed))
                        {
                            return trimmed.to_owned();
                        }
                    }
                }
            }

            // 2. If running as a standalone CLI binary while Baixar.app is installed on the host,
            //    attribute notifications to Baixar.app.
            if ws_ref.is_some_and(|w| is_bundle_id_registered(w, BAIXAR_BUNDLE_ID)) {
                return BAIXAR_BUNDLE_ID.to_owned();
            }

            // 3. Always-registered system bundle fallback for unbundled dev/CLI builds so
            //    `mac-notification-sys` never executes its `"use_default"` AppleScript prompt.
            FALLBACK_NOTIFICATION_BUNDLE_ID.to_owned()
        })
    }

    unsafe fn is_bundle_id_registered(ws: &AnyObject, bundle_id: &str) -> bool {
        let Ok(cstr) = CString::new(bundle_id) else {
            return false;
        };
        unsafe {
            let ns_str: *mut AnyObject =
                msg_send![class!(NSString), stringWithUTF8String: cstr.as_ptr()];
            if ns_str.is_null() {
                return false;
            }
            let url: *mut AnyObject =
                msg_send![ws, URLForApplicationWithBundleIdentifier: ns_str];
            !url.is_null()
        }
    }
}
