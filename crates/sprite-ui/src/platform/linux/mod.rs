//! Native Linux platform backend.

mod keyboard;
mod text;
mod wayland;

use keyboard::typed_key;
pub use keyboard::{KeyOutput, Keyboard};
pub use text::CosmicTextBackend;
pub use wayland::WaylandPlatform;
