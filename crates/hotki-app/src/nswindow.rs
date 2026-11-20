//! Minimal NSWindow helpers kept within the UI crate.
//!
//! These functions are used to tweak egui/eframe windows (HUD, notifications,
//! main window) after creation. They require the AppKit main thread and are
//! intentionally lightweight now that window operations have moved out of
//! process.

use std::{error::Error as StdError, fmt, result::Result as StdResult};

use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSApplication, NSColor, NSWindow, NSWindowCollectionBehavior};
use objc2_foundation::MainThreadMarker;

/// Errors that can occur while mutating NSWindow attributes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Operation requires the AppKit main thread.
    MainThread,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MainThread => write!(f, "operation requires AppKit main thread"),
        }
    }
}

impl StdError for Error {}

/// Convenient result alias for NSWindow helper operations.
pub type Result<T> = StdResult<T, Error>;

/// Return true if the window title matches the provided string.
fn window_title_matches(window: &NSWindow, title_match: &str) -> bool {
    let title = window.title();
    autoreleasepool(|pool| {
        // SAFETY: `title` is a retained `NSString` alive for the duration of
        // this autorelease pool, and the borrowed `&str` does not escape it.
        unsafe { title.to_str(pool) == title_match }
    })
}

/// Configure transparency, rounded corners, and optional all-spaces behavior
/// for every window matching `title_match`.
///
/// Returns `Ok(true)` if at least one matching window was found and configured.
pub fn configure_overlay_window(title_match: &str, radius: f64, all_spaces: bool) -> Result<bool> {
    let Some(mtm) = MainThreadMarker::new() else {
        return Err(Error::MainThread);
    };
    let app = NSApplication::sharedApplication(mtm);
    let windows = app.windows();
    let mut configured = false;
    for w in windows.iter() {
        let window = &*w;
        if !window_title_matches(window, title_match) {
            continue;
        }
        window.setOpaque(false);
        window.setHasShadow(false);
        let clear = NSColor::clearColor();
        window.setBackgroundColor(Some(&clear));
        if let Some(view) = window.contentView() {
            view.setWantsLayer(true);
            if let Some(layer) = view.layer() {
                layer.setMasksToBounds(true);
                layer.setCornerRadius(radius);
            }
        }
        let current_alpha = window.alphaValue();
        if (current_alpha - 1.0).abs() > 0.0001 {
            window.setAlphaValue(1.0);
        }
        if all_spaces {
            window.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces);
        }
        configured = true;
    }
    Ok(configured)
}

/// Return the frame `(x, y, w, h)` for the window matching `title_match`.
/// Coordinates use the AppKit bottom-left origin. Returns `None` if not
/// found or when not running on the main thread.
#[must_use]
pub fn frame_by_title(title_match: &str) -> Option<(f32, f32, f32, f32)> {
    let mtm = MainThreadMarker::new()?;
    let app = NSApplication::sharedApplication(mtm);
    let windows = app.windows();
    for w in windows.iter() {
        let window = &*w;
        if window_title_matches(window, title_match) {
            let fr = window.frame();
            return Some((
                fr.origin.x as f32,
                fr.origin.y as f32,
                fr.size.width as f32,
                fr.size.height as f32,
            ));
        }
    }
    None
}
