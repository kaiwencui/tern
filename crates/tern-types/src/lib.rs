//! Plain data shared by the terminal core, the renderer, the input encoder,
//! the layout and the app. Nothing here depends on the operating system.

mod frame;
mod geometry;
mod keys;
mod modes;
mod theme;

pub use frame::{Cell, CursorDraw, CursorShape, ExtraRef, Frame, flags};
pub use geometry::{Point, Rect};
pub use keys::{Key, KeypadKey, Mods, OptionAsAlt};
pub use modes::{Modes, MouseEncoding, MouseTracking};
pub use theme::{Theme, xterm_256_palette};

/// A color as 0x00RRGGBB.
pub type Rgb = u32;

/// Identifies one pane (one terminal session) for the life of the process.
pub type PaneId = u64;
