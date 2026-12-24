//! Typst source to a PNG.
//!
//! The source is written by the model, and members can talk the model into writing anything, so it
//! is untrusted. Typst itself keeps it from files, packages and the network (`world`), but a
//! compilation cannot be stopped from inside the process and may use any amount of time and
//! memory. So the drawing happens in a process of its own: the program calls [`child`] when it is
//! started with [`COMMAND`], and [`Renderer`] starts it, limits it and kills it.

mod child;
mod draw;
mod renderer;
mod world;

pub use child::{COMMAND, child};
pub use renderer::{Renderer, RendererSettings};
