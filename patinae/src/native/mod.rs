pub(crate) mod gpu;
pub(crate) mod plugins;
pub(crate) mod renderer;

/// Logical size before a desktop frame supplies its viewport.
pub(crate) const DEFAULT_VIEWPORT: (u32, u32) = (1024, 768);
