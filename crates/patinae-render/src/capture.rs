//! Headless PNG capture via the live `RenderState`.
//!
//! PNG uses offscreen targets and the viewport's scene, lighting and postprocessing.
//! Raw viewport capture also runs the interactive passes for callers that inspect picking.
//!
//! The function is synchronous: it submits the encoder, blocks on
//! `device.poll(Wait)` until the readback buffer is mapped. Callers can either
//! receive RGBA bytes directly or encode them as PNG.

use std::path::Path;

use crate::render_input::RenderInput;
use crate::render_state::RenderState;
use crate::uniforms::FrameUniforms;

/// Render `input` into independent offscreen targets and write a straight-alpha PNG.
///
/// `frame_uniforms` should already carry view / proj / fog / clip for the
/// requested capture aspect (the caller builds these via the host bridges).
pub fn capture_png(
    state: &mut RenderState,
    path: &Path,
    width: u32,
    height: u32,
    frame_uniforms: &FrameUniforms,
    input: &RenderInput,
) -> Result<(), CaptureError> {
    capture_image(state, width, height, frame_uniforms, input)?
        .save_with_format(path, image::ImageFormat::Png)
        .map_err(|e| CaptureError::Image(format!("PNG encode failed: {e}")))
}

/// Render and read back a straight-alpha image without opening an output file.
pub fn capture_image(
    state: &mut RenderState,
    width: u32,
    height: u32,
    frame_uniforms: &FrameUniforms,
    input: &RenderInput,
) -> Result<image::RgbaImage, CaptureError> {
    let width = width.max(1);
    let height = height.max(1);
    state
        .sync(input)
        .map_err(|err| CaptureError::Gpu(err.to_string()))?;
    let readback = state.submit_capture((width, height), *frame_uniforms, state.clear_color())?;
    readback.map_blocking(&state.ctx.device)?;
    let tightly_packed = readback.take_mapped_straight_rgba()?;
    image::RgbaImage::from_raw(width, height, tightly_packed).ok_or(CaptureError::Image(
        "RgbaImage::from_raw size mismatch".into(),
    ))
}

/// Render `input` headlessly and return tightly packed premultiplied RGBA8 bytes.
///
/// The output is row-major, top-to-bottom, and has exactly
/// `width.max(1) * height.max(1) * 4` bytes.
pub fn capture_rgba(
    state: &mut RenderState,
    width: u32,
    height: u32,
    frame_uniforms: &FrameUniforms,
    input: &RenderInput,
) -> Result<Vec<u8>, CaptureError> {
    let width = width.max(1);
    let height = height.max(1);

    state.uniforms = *frame_uniforms;
    state.uniforms.set_viewport(width, height);
    // Use the normal resize path so all target-dependent bind groups
    // (WBOIT composite, SSAO, FXAA, overlay resources) point at the capture
    // targets instead of stale live-viewport targets.
    state.resize((width, height));
    state
        .sync(input)
        .map_err(|error| CaptureError::Gpu(error.to_string()))?;

    capture_synced_rgba(state)
}

/// Draw the current viewport and read its pixels without synchronizing the scene again.
pub(crate) fn capture_synced_rgba(state: &mut RenderState) -> Result<Vec<u8>, CaptureError> {
    let (width, height) = (state.targets.width, state.targets.height);
    let format = state.ctx.color_format;
    let color_texture = state.ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("patinae.capture.color"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let color_view = color_texture.create_view(&wgpu::TextureViewDescriptor::default());

    // Render into an offscreen texture, then reuse the shared RGBA readback
    // helper so capture and viewport GPU images stay byte-for-byte aligned.
    let mut encoder = state
        .ctx
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("patinae.capture.encoder"),
        });
    state.render(&color_view, &mut encoder);
    let readback = TextureReadback::record(
        &state.ctx.device,
        &mut encoder,
        &color_texture,
        width,
        height,
        "patinae.capture",
    )?;
    state.ctx.queue.submit([encoder.finish()]);
    readback.map_blocking(&state.ctx.device)?;
    readback.take_mapped_rgba(ReadbackAlpha::Preserve)
}

pub(crate) fn read_texture_rgba(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
    label_prefix: &str,
) -> Result<Vec<u8>, CaptureError> {
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some(label_prefix),
    });
    let readback =
        TextureReadback::record(device, &mut encoder, texture, width, height, label_prefix)?;
    queue.submit([encoder.finish()]);

    readback.map_blocking(device)?;
    // External viewport images already contain the producer's RGBA bytes.
    readback.take_mapped_rgba(ReadbackAlpha::Preserve)
}

/// A four-byte-per-pixel texture copy with WebGPU-aligned rows.
#[derive(Debug)]
pub struct TextureReadback {
    buffer: std::sync::Arc<wgpu::Buffer>,
    width: u32,
    height: u32,
    stride: u32,
    bgra: bool,
}

impl TextureReadback {
    /// Compute the padded row stride and staging allocation size.
    ///
    /// # Errors
    /// Returns an error for empty dimensions or an unrepresentable buffer.
    pub fn layout(width: u32, height: u32) -> Result<(u32, u64), CaptureError> {
        if width == 0 || height == 0 {
            return Err(CaptureError::Gpu("Empty texture readback".into()));
        }
        let alignment = u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let stride = (u64::from(width) * 4).div_ceil(alignment) * alignment;
        let stride = u32::try_from(stride)
            .map_err(|_| CaptureError::Gpu("Readback row exceeds u32".into()))?;
        let size = u64::from(stride) * u64::from(height);
        if size > isize::MAX as u64 {
            return Err(CaptureError::Gpu(
                "Readback exceeds addressable memory".into(),
            ));
        }
        Ok((stride, size))
    }

    /// Record a copy into a new staging buffer.
    ///
    /// # Errors
    /// Returns an error when the dimensions exceed host or device limits.
    pub fn record(
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
        width: u32,
        height: u32,
        label: &str,
    ) -> Result<Self, CaptureError> {
        let bgra = match texture.format() {
            wgpu::TextureFormat::Bgra8Unorm => true,
            wgpu::TextureFormat::Rgba8Unorm => false,
            format => {
                return Err(CaptureError::Gpu(format!(
                    "Unsupported readback format {format:?}"
                )))
            }
        };
        let (stride, size) = Self::layout(width, height)?;

        if size > device.limits().max_buffer_size {
            return Err(CaptureError::Gpu(format!(
                "{width}x{height} needs {size} readback bytes, exceeding the {} byte device buffer limit",
                device.limits().max_buffer_size
            )));
        }
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        Ok(Self {
            buffer: std::sync::Arc::new(buffer),
            width,
            height,
            stride,
            bgra,
        })
    }

    /// Return the staging buffer for host-specific asynchronous mapping.
    pub fn buffer(&self) -> &wgpu::Buffer {
        &self.buffer
    }

    pub(crate) fn weak_buffer(&self) -> std::sync::Weak<wgpu::Buffer> {
        std::sync::Arc::downgrade(&self.buffer)
    }

    fn map_blocking(&self, device: &wgpu::Device) -> Result<(), CaptureError> {
        // Block until the staging buffer is mapped.
        let slice = self.buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .map_err(|e| CaptureError::Gpu(format!("device poll failed: {e:?}")))?;
        rx.recv()
            .map_err(|_| CaptureError::Gpu("staging buffer map channel closed".into()))?
            .map_err(|e| CaptureError::Gpu(format!("buffer map failed: {e:?}")))
    }

    /// Unpack a premultiplied render target into straight RGBA8 for PNG encoding.
    ///
    /// # Errors
    /// Returns an error if mapping has not completed or allocation fails.
    pub fn take_mapped_straight_rgba(self) -> Result<Vec<u8>, CaptureError> {
        self.take_mapped_rgba(ReadbackAlpha::Straight)
    }

    fn take_mapped_rgba(self, alpha: ReadbackAlpha) -> Result<Vec<u8>, CaptureError> {
        let row_bytes = self.width as usize * 4;
        let size = row_bytes * self.height as usize;
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(size).map_err(|error| {
            CaptureError::Gpu(format!("Cannot allocate {size} readback bytes: {error}"))
        })?;
        // The browser backend copies each mapped view into WASM memory on
        // dereference. Limit that temporary copy to about 1 MiB per block.
        let stride = self.stride as usize;
        let rows_per_block = ((1024 * 1024) / stride).max(1);
        let height = self.height as usize;
        for first in (0..height).step_by(rows_per_block) {
            let last = (first + rows_per_block).min(height);
            let range = (first * stride) as u64..(last * stride) as u64;
            let mapped = self
                .buffer
                .slice(range)
                .get_mapped_range()
                .map_err(|error| {
                    CaptureError::Gpu(format!("Readback mapping unavailable: {error}"))
                })?;
            for row in mapped.chunks_exact(stride) {
                append_rgba_row(&mut pixels, &row[..row_bytes], self.bgra, alpha);
            }
        }
        self.buffer.unmap();
        Ok(pixels)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadbackAlpha {
    Preserve,
    Straight,
}

/// Convert channel order and alpha while copying the unpadded row.
fn append_rgba_row(output: &mut Vec<u8>, row: &[u8], bgra: bool, alpha: ReadbackAlpha) {
    let start = output.len();
    output.extend_from_slice(row);
    if !bgra && alpha == ReadbackAlpha::Preserve {
        return;
    }
    for pixel in output[start..].as_chunks_mut::<4>().0 {
        if bgra {
            pixel.swap(0, 2);
        }
        if alpha == ReadbackAlpha::Straight {
            match pixel[3] {
                0 => pixel[..3].fill(0),
                255 => {}
                a => {
                    let a = u32::from(a);
                    for channel in &mut pixel[..3] {
                        *channel = ((u32::from(*channel) * 255 + a / 2) / a).min(255) as u8;
                    }
                }
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("GPU error during capture: {0}")]
    Gpu(String),
    #[error("Image encode error: {0}")]
    Image(String),
}

#[test]
#[ignore = "requires a real GPU"]
fn gpu_png_preserves_straight_colors_and_composites_antialiased_edges() {
    use crate::{
        ObjectId, RenderMapInput, RenderMapMode, RenderStrokeInput, SceneLod, StrokeSegment,
        IDENTITY_TRANSFORM,
    };
    use patinae_algos::surface::Grid3D;
    use patinae_settings::{ResolvedSettings, Settings};

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits: crate::required_device_limits(&adapter.limits()).unwrap(),
        ..Default::default()
    }))
    .unwrap();
    // An odd width exercises padded rows. BGRA checks the native encoder
    // against the same channel ordering as a common browser surface.
    let size = (97, 81);
    let mut state = RenderState::new(
        device.into(),
        queue.into(),
        wgpu::TextureFormat::Bgra8Unorm,
        size,
    );
    let grid = Grid3D::from_dims(
        [-0.5, -0.5, -0.75],
        [1.0, 1.0, 0.5],
        [1; 3],
        vec![-1.0, -1.0, -1.0, -1.0, 1.0, 1.0, 1.0, 1.0],
    );
    let settings = ResolvedSettings::resolve(&Settings::default(), None);
    let segments = [StrokeSegment::new(
        [-0.8, 0.68, -0.1],
        [0.8, 0.81, -0.1],
        [0.0, 0.0, 0.0, 1.0],
        5.0,
        true,
    )];
    let strokes = [RenderStrokeInput {
        object_id: ObjectId(2),
        segments: &segments,
        bounds: None,
        geometry_revision: 1,
        material_revision: 1,
    }];
    let path = std::env::temp_dir().join(format!(
        "patinae-render-png-test-{}.png",
        std::process::id()
    ));
    let background = [189u8, 111, 223];
    let frame = FrameUniforms::default()
        .with_test_camera(0.0, 1.0, false, (0.0, 1.0))
        .with_flat_lighting();

    for mode in [
        crate::RasterAntialias::Off,
        crate::RasterAntialias::Fxaa,
        crate::RasterAntialias::Smaa,
    ] {
        state.set_raster_antialias(mode);
        let mut export = |alpha, opaque| {
            let maps = [RenderMapInput {
                object_id: ObjectId(1),
                grid: &grid,
                mode: RenderMapMode::Isosurface,
                level: 0.0,
                color: [0.13, 0.72, 0.32, alpha],
                transform: IDENTITY_TRANSFORM,
                geometry_revision: 1,
                material_revision: 1,
                dirty: false,
            }];
            let input = RenderInput {
                objects: &[],
                maps: &maps,
                strokes: &strokes,
                settings: &settings,
                lod: SceneLod::Auto,
            };
            state.set_clear_color(background.map(|c| f32::from(c) / 255.0), opaque);
            capture_png(&mut state, &path, size.0, size.1, &frame, &input).unwrap();
            let png = image::open(&path).unwrap().into_rgba8();
            assert_eq!(png.dimensions(), size);
            png
        };
        let solid = export(1.0, false);
        let transparent = export(0.5, false);
        let matte = export(0.5, true);

        let center = transparent.get_pixel(size.0 / 2, size.1 / 2);
        let solid_center = solid.get_pixel(size.0 / 2, size.1 / 2);
        assert!(
            (126..=129).contains(&center[3]),
            "half-opacity surface: {center:?}"
        );
        assert!(
            solid_center[1] > solid_center[0] && solid_center[1] > 20,
            "{solid_center:?}"
        );
        for channel in 0..3 {
            assert!(
                center[channel].abs_diff(solid_center[channel]) <= 2,
                "straight PNG color: {center:?}, solid {solid_center:?}"
            );
        }
        assert_eq!(transparent.get_pixel(0, 0).0, [0; 4]);
        assert!(
            transparent.pixels().any(|p| (1..125).contains(&p[3])),
            "missing partial edge coverage"
        );
        // Interior material opacity uses the same source-over rule in every mode.
        // On edges SMAA filters the visible colors in linear light.
        for (x, y, foreground) in transparent.enumerate_pixels() {
            let output = matte.get_pixel(x, y);
            assert_eq!(output[3], 255);
            if mode == crate::RasterAntialias::Smaa
                && (x.abs_diff(size.0 / 2) > 4 || y.abs_diff(size.1 / 2) > 4)
            {
                continue;
            }
            let alpha = u32::from(foreground[3]);
            for channel in 0..3 {
                let expected = (u32::from(foreground[channel]) * alpha
                    + u32::from(background[channel]) * (255 - alpha)
                    + 127)
                    / 255;
                assert!(u32::from(output[channel]).abs_diff(expected) <= 2, "mode={mode:?}, foreground {foreground:?}, matte {output:?}, channel {channel}, expected {expected}");
            }
        }
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn converts_premultiplied_rows_to_straight_rgba() {
    let rgba = [100, 20, 10, 128, 3, 2, 1, 255, 30, 20, 10, 0];
    let bgra = [10, 20, 100, 128, 1, 2, 3, 255, 10, 20, 30, 0];
    for (row, swizzle) in [(&rgba, false), (&bgra, true)] {
        let mut pixels = Vec::new();
        append_rgba_row(&mut pixels, row, swizzle, ReadbackAlpha::Straight);
        assert_eq!(pixels, [199, 40, 20, 128, 3, 2, 1, 255, 0, 0, 0, 0]);
        pixels.clear();
        append_rgba_row(&mut pixels, row, swizzle, ReadbackAlpha::Preserve);
        assert_eq!(pixels, rgba);
    }
}
