//! Native Linux platform backend.

mod keyboard;
mod text;
mod wayland;

pub use keyboard::{KeyOutput, Keyboard};
pub use text::CosmicTextBackend;
pub use wayland::WaylandPlatform;
