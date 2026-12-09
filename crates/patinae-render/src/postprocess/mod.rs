//! Full-screen postprocess passes.
//!
//! `silhouette` runs after the composite for edge detect. All passes use the
//! standard fullscreen-triangle trick (`@builtin(vertex_index)` with no vertex
//! buffer).

pub mod fxaa;
pub mod marking;
pub(crate) mod raster_aa;
pub mod silhouette;
pub(crate) mod smaa;
pub mod ssao_compose;
