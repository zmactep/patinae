//! Async picking readback. One staging buffer, small neighborhood per pick.
//!
//! On `submit`, we issue a `copy_texture_to_buffer` for a small region around
//! the cursor, then `mapAsync`. The host calls `try_collect` next frame; if
//! ready, the nearest non-empty pixel supplies the hit. A background miss and a discarded readback are distinct outcomes.

use std::sync::{
    atomic::{AtomicU8, Ordering},
    Arc,
};

use crate::picking::{decode_pixel, PickHit, PickOutcome, RepKind};
use crate::{memory::buffer_usage, GpuMemoryUsage};

/// 256-byte aligned bytes_per_row for `Rg32Uint` (8 B / pixel). 256 is the
/// `COPY_BYTES_PER_ROW_ALIGNMENT` constant.
const READBACK_BYTES_PER_ROW: u32 = 256;
const BYTES_PER_PICKING_PIXEL: usize = 8;
const PICK_READBACK_RADIUS: i32 = 3;
const PICK_READBACK_DIAMETER: u32 = (PICK_READBACK_RADIUS as u32) * 2 + 1;
pub(crate) const PICKING_READBACK_BUFFER_BYTES: u64 =
    (READBACK_BYTES_PER_ROW * PICK_READBACK_DIAMETER) as u64;
const READBACK_IDLE: u8 = 0;
const READBACK_PENDING: u8 = 1;
const READBACK_READY: u8 = 2;
const READBACK_FAILED: u8 = 3;

/// Snapshot of renderer state that determines whether a picking target or
/// in-flight readback is still valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickingStateKey {
    generation: u64,
    view_proj_hash: u64,
    viewport: (u32, u32),
}

impl PickingStateKey {
    pub(crate) const fn new(generation: u64, view_proj_hash: u64, viewport: (u32, u32)) -> Self {
        Self {
            generation,
            view_proj_hash,
            viewport,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickReadbackTarget {
    Hover,
    Click,
}

/// Both staging buffers have the same lifetime. A busy hover never delays a click.
pub(crate) struct PickReadbacks {
    pub(crate) click: PickingReadback,
    pub(crate) hover: PickingReadback,
}

impl PickReadbacks {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        Self {
            click: PickingReadback::new(device),
            hover: PickingReadback::new(device),
        }
    }

    pub(crate) fn get(&self, target: PickReadbackTarget) -> &PickingReadback {
        match target {
            PickReadbackTarget::Click => &self.click,
            PickReadbackTarget::Hover => &self.hover,
        }
    }
}

/// Exact ID texel rectangle copied by a cursor query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PickRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl PickRegion {
    pub(crate) fn around(x: u32, y: u32, width: u32, height: u32) -> Self {
        let x = x.min(width.saturating_sub(1));
        let y = y.min(height.saturating_sub(1));
        let x0 = x.saturating_sub(PICK_READBACK_RADIUS as u32);
        let y0 = y.saturating_sub(PICK_READBACK_RADIUS as u32);
        Self {
            x: x0,
            y: y0,
            width: (x + PICK_READBACK_RADIUS as u32).min(width.saturating_sub(1)) - x0 + 1,
            height: (y + PICK_READBACK_RADIUS as u32).min(height.saturating_sub(1)) - y0 + 1,
        }
    }

    pub(crate) fn contains(self, other: Self) -> bool {
        self.x <= other.x
            && self.y <= other.y
            && self.x + self.width >= other.x + other.width
            && self.y + self.height >= other.y + other.height
    }
}

pub struct PickingReadback {
    buffer: wgpu::Buffer,
    origin: std::cell::Cell<(u32, u32)>,
    center: std::cell::Cell<(u32, u32)>,
    dims: std::cell::Cell<(u32, u32)>,
    state: Arc<AtomicU8>,
}

impl PickingReadback {
    pub fn new(device: &wgpu::Device) -> Self {
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("patinae.picking.readback"),
            size: PICKING_READBACK_BUFFER_BYTES,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Self {
            buffer,
            origin: std::cell::Cell::new((0, 0)),
            center: std::cell::Cell::new((0, 0)),
            dims: std::cell::Cell::new((1, 1)),
            state: Arc::new(AtomicU8::new(READBACK_IDLE)),
        }
    }

    pub(crate) fn is_idle(&self) -> bool {
        self.state.load(Ordering::Acquire) == READBACK_IDLE
    }

    /// Encode a small neighborhood copy from the picking texture into the staging buffer.
    /// `(x, y)` is in **picking-texture** coordinates (already scaled by
    /// `PICKING_SCALE`).
    pub fn issue_copy(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        picking_texture: &wgpu::Texture,
        x: u32,
        y: u32,
        target: PickReadbackTarget,
        state_key: PickingStateKey,
    ) -> Option<PendingPick> {
        if self
            .state
            .compare_exchange(
                READBACK_IDLE,
                READBACK_PENDING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return None;
        }
        let extent = picking_texture.size();
        let x = x.min(extent.width.saturating_sub(1));
        let y = y.min(extent.height.saturating_sub(1));
        let region = PickRegion::around(x, y, extent.width, extent.height);
        let (x0, y0, width, height) = (region.x, region.y, region.width, region.height);
        self.origin.set((x0, y0));
        self.center.set((x, y));
        self.dims.set((width, height));
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: picking_texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x: x0, y: y0, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(READBACK_BYTES_PER_ROW),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        Some(PendingPick {
            state: Arc::clone(&self.state),
            collected: std::cell::Cell::new(false),
            target,
            state_key: Some(state_key),
        })
    }

    /// Map the staging buffer asynchronously. The pending handle flips to
    /// ready once the GPU copy can be read, or to failed if mapping fails.
    pub fn map_async(&self, pending: &PendingPick) {
        let state_for_cb = Arc::clone(&pending.state);
        self.buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |res| {
                if res.is_ok() {
                    state_for_cb.store(READBACK_READY, Ordering::Release);
                } else {
                    state_for_cb.store(READBACK_FAILED, Ordering::Release);
                }
            });
    }

    /// Estimated GPU bytes allocated by this readback staging buffer.
    pub fn memory_usage(&self) -> GpuMemoryUsage {
        buffer_usage(&self.buffer)
    }

    /// Collect the mapped pixel and unmap.
    ///
    /// Returns `None` while the readback is still in flight, or
    /// `Some(PickOutcome)` once resolved (`Hit`, genuine background `Miss`, or
    /// `Discarded` for a failed, cancelled, or mismatched request).
    pub fn try_collect(&self, pending: &PendingPick) -> Option<PickOutcome> {
        if !Arc::ptr_eq(&pending.state, &self.state) || pending.collected.get() {
            return Some(PickOutcome::Discarded);
        }
        let outcome = match pending.status() {
            READBACK_PENDING => return None,
            READBACK_READY => {
                let outcome = if pending.state_key.is_some() {
                    self.mapped_hit()
                        .map_or(PickOutcome::Miss, PickOutcome::Hit)
                } else {
                    PickOutcome::Discarded
                };
                self.buffer.unmap();
                outcome
            }
            _ => PickOutcome::Discarded,
        };
        pending.collected.set(true);
        self.state.store(READBACK_IDLE, Ordering::Release);
        Some(outcome)
    }

    fn mapped_hit(&self) -> Option<PickHit> {
        let slice = self.buffer.slice(..);
        let data = slice
            .get_mapped_range()
            .expect("readback range is mapped and has no overlapping views");
        let (origin_x, origin_y) = self.origin.get();
        let (center_x, center_y) = self.center.get();
        let (width, height) = self.dims.get();

        let mut best: Option<RankedHit> = None;
        for row in 0..height {
            let row_base = row as usize * READBACK_BYTES_PER_ROW as usize;
            for col in 0..width {
                let off = row_base + col as usize * BYTES_PER_PICKING_PIXEL;
                let r =
                    u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]);
                let g = u32::from_le_bytes([
                    data[off + 4],
                    data[off + 5],
                    data[off + 6],
                    data[off + 7],
                ]);
                let Some(hit) = decode_pixel(r, g) else {
                    continue;
                };
                let px = origin_x + col;
                let py = origin_y + row;
                let dx = px as i32 - center_x as i32;
                let dy = py as i32 - center_y as i32;
                let candidate = RankedHit::new((dx * dx + dy * dy) as u32, hit);
                if best.map(|b| candidate < b).unwrap_or(true) {
                    best = Some(candidate);
                }
            }
        }
        best.map(|ranked| ranked.hit)
    }
}

#[derive(Clone, Copy, Debug)]
struct RankedHit {
    priority: u32,
    dist2: u32,
    hit: PickHit,
}

impl RankedHit {
    fn new(dist2: u32, hit: PickHit) -> Self {
        Self {
            priority: rep_pick_priority(hit.rep_kind),
            dist2,
            hit,
        }
    }
}

impl PartialEq for RankedHit {
    fn eq(&self, other: &Self) -> bool {
        (self.priority, self.dist2) == (other.priority, other.dist2)
    }
}

impl Eq for RankedHit {}

impl PartialOrd for RankedHit {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RankedHit {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.priority, self.dist2).cmp(&(other.priority, other.dist2))
    }
}

fn rep_pick_priority(kind: RepKind) -> u32 {
    match kind {
        RepKind::Sphere => 0,
        RepKind::Stick | RepKind::Ellipsoid => 1,
        RepKind::Cartoon | RepKind::Ribbon => 2,
        RepKind::Surface | RepKind::Mesh => 3,
        RepKind::Line => 4,
        RepKind::Dot => 5,
        RepKind::None => 6,
    }
}

#[cfg(test)]
mod tests {
    use crate::picking::{ObjectId, PickHit, RepKind};

    use super::RankedHit;

    #[test]
    fn pick_regions_clip_to_targets_and_cover_only_their_neighborhood() {
        use super::PickRegion;
        for (width, height) in [(1, 1), (15, 511), (256, 256)] {
            for (x, y) in [
                (0, 0),
                (width / 2, height / 2),
                (width - 1, height - 1),
                (u32::MAX, u32::MAX),
            ] {
                let r = PickRegion::around(x, y, width, height);
                assert!(r.x + r.width <= width && r.y + r.height <= height);
                assert!((1..=7).contains(&r.width) && (1..=7).contains(&r.height));
                assert!(r.contains(r));
            }
        }
        assert!(
            !PickRegion::around(10, 10, 256, 256).contains(PickRegion::around(11, 10, 256, 256))
        );
    }

    fn hit(rep_kind: RepKind) -> PickHit {
        PickHit {
            instance: None,
            rep_kind,
            object_id: ObjectId(1),
            atom_id: 7,
        }
    }

    #[test]
    fn sphere_wins_local_neighborhood_over_broad_cartoon() {
        let center_cartoon = RankedHit::new(0, hit(RepKind::Cartoon));
        let nearby_sphere = RankedHit::new(1, hit(RepKind::Sphere));

        assert!(nearby_sphere < center_cartoon);
    }

    #[test]
    fn equal_rep_uses_nearest_pixel() {
        let near = RankedHit::new(1, hit(RepKind::Sphere));
        let far = RankedHit::new(4, hit(RepKind::Sphere));

        assert!(near < far);
    }
}

/// Unique handle to one submitted copy, including its cancellation and completion.
pub struct PendingPick {
    state: Arc<AtomicU8>,
    collected: std::cell::Cell<bool>,
    target: PickReadbackTarget,
    state_key: Option<PickingStateKey>,
}

impl PendingPick {
    pub fn is_ready(&self) -> bool {
        self.collected.get()
            || matches!(
                self.state.load(Ordering::Acquire),
                READBACK_READY | READBACK_FAILED
            )
    }

    pub fn target(&self) -> PickReadbackTarget {
        self.target
    }

    /// Discard this request's result. Keep polling it until the staging buffer is released.
    pub fn cancel(&mut self) {
        self.state_key = None;
    }

    pub(crate) fn matches_state(&self, key: PickingStateKey) -> bool {
        self.state_key.is_some_and(|submitted| {
            submitted.generation == key.generation
                && submitted.viewport == key.viewport
                // A click belongs to the displayed frame at pointer-down. Hover follows the camera.
                && (self.target == PickReadbackTarget::Click
                    || submitted.view_proj_hash == key.view_proj_hash)
        })
    }

    fn status(&self) -> u8 {
        self.state.load(Ordering::Acquire)
    }
}

#[test]
#[ignore = "requires a GPU for the picking readback buffer"]
fn readback_discards_failed_cancelled_and_mismatched_requests() {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
        .expect("GPU adapter required for readback test");
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))
        .expect("GPU device required for readback test");

    let readback = PickingReadback::new(&device);
    let key = PickingStateKey::new(1, 7, (64, 64));

    // Simulate map_async failure (`READBACK_FAILED`): must return Discarded (never Miss)
    // and reset the readback slot back to idle.
    readback.state.store(READBACK_FAILED, Ordering::Release);
    let failed = PendingPick {
        state: Arc::clone(&readback.state),
        collected: std::cell::Cell::new(false),
        target: PickReadbackTarget::Click,
        state_key: Some(key),
    };
    assert!(failed.is_ready());
    assert_eq!(readback.try_collect(&failed), Some(PickOutcome::Discarded));
    assert!(readback.is_idle());

    // Mismatched readback token (e.g. after renderer/readback replacement) -> Discarded.
    let foreign = PendingPick {
        state: Arc::new(AtomicU8::new(READBACK_READY)),
        collected: std::cell::Cell::new(false),
        target: PickReadbackTarget::Click,
        state_key: Some(key),
    };
    assert_eq!(readback.try_collect(&foreign), Some(PickOutcome::Discarded));

    // Cancel a real background copy, drain it, then use the same slot again.
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: crate::frame::PICKING_FORMAT,
        usage: wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    for expected in [PickOutcome::Discarded, PickOutcome::Miss] {
        let mut encoder = device.create_command_encoder(&Default::default());
        let mut request = readback
            .issue_copy(&mut encoder, &texture, 0, 0, PickReadbackTarget::Click, key)
            .unwrap();
        queue.submit([encoder.finish()]);
        readback.map_async(&request);
        if expected == PickOutcome::Discarded {
            request.cancel();
        }
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        assert_eq!(readback.try_collect(&request), Some(expected));
        assert!(readback.is_idle());
    }
}
