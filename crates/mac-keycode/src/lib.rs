//! mac-keycode: Virtual keycodes and specs for macOS.
//!
//! - `Key`: Enum of all macOS virtual keycodes (generated at build time).
//! - `Modifier`: Enum of modifier keys with conversions to/from `Key`.
//! - Spec helpers: `Key::from_spec`, `Key::to_spec`, and `Modifier::from_spec`,
//!   `Modifier::to_spec`.
//! - Scancode conversion through `TryFrom<Scancode> for Key` and `From<Key> for
//!   Scancode`.
//! - Canonical chord formatting through `Chord`'s `Display` implementation.
//!
//! The `Key` enum is generated from the macOS SDK HIToolbox header and
//! assigned the exact hardware codes. Variant names are normalized (ANSI_
//! stripped; digits prefixed with `Digit`). Values are hex and the enum is
//! `repr(u16)`.
/// Hardware key definitions.
mod key;
pub use key::Key;

/// Key specification parsing and formatting.
mod spec;

/// Modifier key representations and flags.
mod modifiers;
pub use modifiers::{Modifier, modifiers_from_cg_flags};

/// Chord representation and canonical string formatting.
mod chord;
pub use chord::Chord;

/// Hardware scancode representation and conversions.
mod scancode;
pub use scancode::Scancode;
