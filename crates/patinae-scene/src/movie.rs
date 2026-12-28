//! Movie system for frame-based animation
//!
//! Provides keyframe animation and playback control for scenes.
//! Supports view interpolation, object state changes, and command execution.

use ahash::AHashMap;
use lin_alg::f32::Vec3;
use serde::{Deserialize, Serialize};
use web_time::Duration;

use crate::camera::SceneView;
use crate::quat::{self, Quat};

/// Movie loop mode
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LoopMode {
    /// Play once and stop
    #[default]
    Once,
    /// Loop continuously
    Loop,
    /// Play forward then backward (ping-pong)
    Swing,
}

/// Playback direction
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PlayDirection {
    #[default]
    Forward,
    Backward,
}

/// Object-specific keyframe data
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObjectKeyframe {
    /// Object transform matrix
    #[serde(with = "crate::serde_helpers::opt_mat4_serde")]
    pub transform: Option<lin_alg::f32::Mat4>,
    /// Coordinate set state
    pub state: Option<usize>,
}

/// A single movie frame
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MovieFrame {
    /// Camera view for this frame (if stored)
    pub view: Option<SceneView>,
    /// Object states: object name -> coordinate state index
    pub object_states: AHashMap<String, usize>,
    /// Commands to execute when reaching this frame
    pub commands: Vec<String>,
    /// Message to display
    pub message: Option<String>,
    /// Scene keyframe reference (name of a stored scene)
    pub scene_name: Option<String>,
    /// Whether this frame is a camera keyframe
    pub is_camera_keyframe: bool,
    /// Per-object keyframes
    pub object_keyframes: AHashMap<String, ObjectKeyframe>,
    /// Global state index for this frame (from mset specification)
    pub state_index: usize,
}

impl MovieFrame {
    /// Create a new empty frame
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a frame with a view
    pub fn with_view(view: SceneView) -> Self {
        Self {
            view: Some(view),
            ..Default::default()
        }
    }

    /// Set the view for this frame
    pub fn set_view(&mut self, view: SceneView) {
        self.view = Some(view);
    }

    /// Set an object's state for this frame
    pub fn set_object_state(&mut self, object_name: &str, state: usize) {
        self.object_states.insert(object_name.to_string(), state);
    }

    /// Add a command to execute
    pub fn add_command(&mut self, command: &str) {
        self.commands.push(command.to_string());
    }

    /// Check if this frame has any data
    pub fn is_empty(&self) -> bool {
        self.view.is_none()
            && self.scene_name.is_none()
            && self.object_states.is_empty()
            && self.commands.is_empty()
    }
}

/// Movie playback state
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PlaybackState {
    /// Movie is stopped at a specific frame
    #[default]
    Stopped,
    /// Movie is playing
    Playing,
    /// Movie is paused
    Paused,
}

/// Movie player for frame-based animation
///
/// Manages a sequence of frames with views, object states, and commands.
/// Supports various playback modes including looping and swing (ping-pong).
#[derive(Debug, Serialize, Deserialize)]
pub struct Movie {
    /// Movie frames
    frames: Vec<MovieFrame>,
    /// Current frame index
    current_frame: usize,
    /// Playback state
    state: PlaybackState,
    /// Loop mode
    loop_mode: LoopMode,
    /// Playback direction (for swing mode)
    direction: PlayDirection,
    /// Frames per second
    fps: f32,
    /// Frame delay (derived from fps)
    #[serde(skip, default = "default_frame_delay")]
    frame_delay: Duration,
    /// Accumulated playback time since the last frame advance.
    #[serde(skip)]
    playback_accumulator: Duration,
    /// Whether to interpolate views between keyframes
    interpolate: bool,
    /// Interpolation progress within current frame (0.0 to 1.0)
    interpolation_t: f32,
    /// Cache for rock/wobble motion
    rock_angle: f32,
    /// Previous rock offset, used to produce incremental camera deltas.
    #[serde(skip)]
    rock_offset: f32,
    /// Whether rock mode is enabled
    rock_enabled: bool,
    /// Max state count across all objects (for effective frame count when no mset)
    #[serde(skip, default = "default_one")]
    n_object_states: usize,
    /// Precomputed interpolated views for all frames between keyframes
    #[serde(skip)]
    precomputed_views: Vec<Option<SceneView>>,
    /// Precomputed interpolated object transforms for all frames between keyframes
    #[serde(skip)]
    precomputed_object_transforms: ahash::AHashMap<String, Vec<Option<lin_alg::f32::Mat4>>>,
    /// Structural generation for host UI caches. Playback does not bump this.
    #[serde(default)]
    generation: u64,
}

fn default_frame_delay() -> Duration {
    Duration::from_secs_f32(1.0 / 30.0)
}

fn default_one() -> usize {
    1
}

impl Default for Movie {
    fn default() -> Self {
        Self::new()
    }
}

impl Movie {
    /// Create a new empty movie
    pub fn new() -> Self {
        Self {
            frames: Vec::new(),
            current_frame: 0,
            state: PlaybackState::Stopped,
            loop_mode: LoopMode::default(),
            direction: PlayDirection::Forward,
            fps: 30.0,
            frame_delay: Duration::from_secs_f32(1.0 / 30.0),
            playback_accumulator: Duration::ZERO,
            interpolate: true,
            interpolation_t: 0.0,
            rock_angle: 0.0,
            rock_offset: 0.0,
            rock_enabled: false,
            n_object_states: 1,
            precomputed_views: Vec::new(),
            precomputed_object_transforms: AHashMap::new(),
            generation: 0,
        }
    }

    /// Create a movie with a specific number of empty frames
    pub fn with_frames(count: usize) -> Self {
        let mut movie = Self::new();
        movie.frames = vec![MovieFrame::new(); count];
        movie
    }

    /// Get the number of frames
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Structural generation for timeline/UI caches.
    ///
    /// Incremented when the movie frame/keyframe structure changes. It is not
    /// incremented by playback or frame navigation.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    /// Check if the movie is empty (no explicit mset frames)
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Set the max state count across all objects.
    pub fn set_n_object_states(&mut self, n: usize) {
        self.n_object_states = n.max(1);
    }

    /// Effective frame count: movie frames if defined, otherwise max object states.
    /// Returns movie frame count if defined, else max object states.
    pub fn effective_frame_count(&self) -> usize {
        if self.frames.is_empty() {
            self.n_object_states
        } else {
            self.frames.len()
        }
    }

    /// Whether an explicit movie sequence exists (via mset).
    /// Whether an explicit movie sequence exists.
    pub fn has_movie(&self) -> bool {
        !self.frames.is_empty()
    }

    /// Convert frame index to 0-indexed state index.
    /// Uses mset mapping if defined, otherwise identity.
    /// Uses mset mapping if defined, otherwise identity.
    pub fn frame_to_state(&self, frame: usize) -> usize {
        if frame < self.frames.len() {
            self.frames[frame].state_index.saturating_sub(1) // 1-indexed → 0-indexed
        } else {
            frame // identity mapping
        }
    }

    /// Get the current frame index
    pub fn current_frame(&self) -> usize {
        self.current_frame
    }

    /// Get the current frame
    pub fn frame(&self) -> Option<&MovieFrame> {
        self.frames.get(self.current_frame)
    }

    /// Get a frame by index
    pub fn frame_at(&self, index: usize) -> Option<&MovieFrame> {
        self.frames.get(index)
    }

    /// Get mutable access to a frame
    pub fn frame_mut(&mut self, index: usize) -> Option<&mut MovieFrame> {
        self.frames.get_mut(index)
    }

    /// Add a frame to the end of the movie
    pub fn add_frame(&mut self, frame: MovieFrame) {
        self.frames.push(frame);
        self.precomputed_views.clear();
        self.precomputed_object_transforms.clear();
        self.bump_generation();
    }

    /// Insert a frame at a specific index
    pub fn insert_frame(&mut self, index: usize, frame: MovieFrame) {
        if index <= self.frames.len() {
            self.frames.insert(index, frame);
            self.precomputed_views.clear();
            self.precomputed_object_transforms.clear();
            self.bump_generation();
        }
    }

    /// Remove a frame
    pub fn remove_frame(&mut self, index: usize) -> Option<MovieFrame> {
        if index < self.frames.len() {
            let frame = self.frames.remove(index);
            // Adjust current frame if necessary
            if self.current_frame >= self.frames.len() && !self.frames.is_empty() {
                self.current_frame = self.frames.len() - 1;
            }
            self.precomputed_views.clear();
            self.precomputed_object_transforms.clear();
            self.bump_generation();
            Some(frame)
        } else {
            None
        }
    }

    /// Clear all frames
    pub fn clear(&mut self) {
        self.frames.clear();
        self.precomputed_views.clear();
        self.precomputed_object_transforms.clear();
        self.current_frame = 0;
        self.stop();
        self.bump_generation();
    }

    /// Set the number of frames (resizing the movie)
    pub fn set_frame_count(&mut self, count: usize) {
        self.frames.resize_with(count, MovieFrame::new);
        self.precomputed_views.clear();
        self.precomputed_object_transforms.clear();
        if self.current_frame >= count && count > 0 {
            self.current_frame = count - 1;
        }
        self.bump_generation();
    }

    /// Set frames from an mset specification (state index per frame).
    ///
    /// The `states` vec contains one state index per frame.
    pub fn set_from_spec(&mut self, states: Vec<usize>) {
        let count = states.len();
        self.frames.resize_with(count, MovieFrame::new);
        for (i, state) in states.into_iter().enumerate() {
            self.frames[i].state_index = state;
        }
        self.precomputed_views.clear();
        self.precomputed_object_transforms.clear();
        if self.current_frame >= count && count > 0 {
            self.current_frame = count - 1;
        }
        self.bump_generation();
    }

    /// Append frames from an mset specification onto the existing movie.
    pub fn append_from_spec(&mut self, states: Vec<usize>) {
        for state in states {
            let mut frame = MovieFrame::new();
            frame.state_index = state;
            self.frames.push(frame);
        }
        self.precomputed_views.clear();
        self.precomputed_object_transforms.clear();
        self.bump_generation();
    }

    /// Get the FPS
    pub fn fps(&self) -> f32 {
        self.fps
    }

    /// Set the FPS
    pub fn set_fps(&mut self, fps: f32) {
        self.fps = fps.max(0.1);
        self.frame_delay = Duration::from_secs_f32(1.0 / self.fps);
    }

    /// Get the loop mode
    pub fn loop_mode(&self) -> LoopMode {
        self.loop_mode
    }

    /// Set the loop mode
    pub fn set_loop_mode(&mut self, mode: LoopMode) {
        self.loop_mode = mode;
    }

    /// Check if interpolation is enabled
    pub fn interpolate(&self) -> bool {
        self.interpolate
    }

    /// Set whether to interpolate between frames
    pub fn set_interpolate(&mut self, interpolate: bool) {
        self.interpolate = interpolate;
    }

    /// Get the playback state
    pub fn playback_state(&self) -> PlaybackState {
        self.state
    }

    /// Check if playing
    pub fn is_playing(&self) -> bool {
        self.state == PlaybackState::Playing
    }

    /// Check if paused
    pub fn is_paused(&self) -> bool {
        self.state == PlaybackState::Paused
    }

    /// Check if stopped
    pub fn is_stopped(&self) -> bool {
        self.state == PlaybackState::Stopped
    }

    /// Start playing
    pub fn play(&mut self) {
        if self.effective_frame_count() > 0 {
            self.state = PlaybackState::Playing;
            self.playback_accumulator = Duration::ZERO;
        }
    }

    /// Pause playback
    pub fn pause(&mut self) {
        if self.state == PlaybackState::Playing {
            self.state = PlaybackState::Paused;
        }
    }

    /// Resume from pause
    pub fn resume(&mut self) {
        if self.state == PlaybackState::Paused {
            self.state = PlaybackState::Playing;
            self.playback_accumulator = Duration::ZERO;
        }
    }

    /// Stop playback and reset to first frame
    pub fn stop(&mut self) {
        self.state = PlaybackState::Stopped;
        self.current_frame = 0;
        self.direction = PlayDirection::Forward;
        self.interpolation_t = 0.0;
        self.playback_accumulator = Duration::ZERO;
    }

    /// Toggle play/pause
    pub fn toggle(&mut self) {
        match self.state {
            PlaybackState::Playing => self.pause(),
            PlaybackState::Paused => self.resume(),
            PlaybackState::Stopped => self.play(),
        }
    }

    /// Go to a specific frame
    pub fn goto_frame(&mut self, frame: usize) {
        if frame < self.effective_frame_count() {
            self.current_frame = frame;
            self.interpolation_t = 0.0;
        }
    }

    /// Go to the first frame
    pub fn rewind(&mut self) {
        self.goto_frame(0);
        self.direction = PlayDirection::Forward;
    }

    /// Go to the last frame
    pub fn fast_forward(&mut self) {
        let count = self.effective_frame_count();
        if count > 0 {
            self.goto_frame(count - 1);
        }
    }

    /// Advance to next frame (manual)
    pub fn next_frame(&mut self) {
        if self.current_frame + 1 < self.effective_frame_count() {
            self.current_frame += 1;
            self.interpolation_t = 0.0;
        }
    }

    /// Go to previous frame (manual)
    pub fn prev_frame(&mut self) {
        if self.current_frame > 0 {
            self.current_frame -= 1;
            self.interpolation_t = 0.0;
        }
    }

    /// Update the movie, advancing frames based on elapsed time.
    ///
    /// Returns true if the frame changed
    pub fn update(&mut self, dt: f32) -> bool {
        if self.state != PlaybackState::Playing || self.effective_frame_count() == 0 {
            return false;
        }

        if !dt.is_finite() || dt <= 0.0 {
            return false;
        }

        self.playback_accumulator += Duration::from_secs_f32(dt);
        let mut changed = false;

        while self.playback_accumulator >= self.frame_delay
            && self.state == PlaybackState::Playing
            && self.effective_frame_count() > 0
        {
            self.playback_accumulator -= self.frame_delay;
            self.interpolation_t = 0.0;

            let advanced = self.advance_frame();
            changed |= advanced;

            if !advanced && self.state != PlaybackState::Playing {
                self.playback_accumulator = Duration::ZERO;
                break;
            }
        }

        if self.state == PlaybackState::Playing && self.interpolate {
            self.interpolation_t =
                self.playback_accumulator.as_secs_f32() / self.frame_delay.as_secs_f32();
        }

        changed
    }

    /// Advance to the next frame based on direction and loop mode
    fn advance_frame(&mut self) -> bool {
        let old_frame = self.current_frame;
        let count = self.effective_frame_count();

        match self.direction {
            PlayDirection::Forward => {
                if self.current_frame + 1 < count {
                    self.current_frame += 1;
                } else {
                    // Reached end
                    match self.loop_mode {
                        LoopMode::Once => {
                            self.state = PlaybackState::Stopped;
                        }
                        LoopMode::Loop => {
                            self.current_frame = 0;
                        }
                        LoopMode::Swing => {
                            self.direction = PlayDirection::Backward;
                            if self.current_frame > 0 {
                                self.current_frame -= 1;
                            }
                        }
                    }
                }
            }
            PlayDirection::Backward => {
                if self.current_frame > 0 {
                    self.current_frame -= 1;
                } else {
                    // Reached beginning
                    match self.loop_mode {
                        LoopMode::Once => {
                            self.state = PlaybackState::Stopped;
                        }
                        LoopMode::Loop => {
                            self.current_frame = count.saturating_sub(1);
                        }
                        LoopMode::Swing => {
                            self.direction = PlayDirection::Forward;
                            if self.current_frame + 1 < count {
                                self.current_frame += 1;
                            }
                        }
                    }
                }
            }
        }

        self.current_frame != old_frame
    }

    /// Get the view for the current frame.
    ///
    /// Prefers precomputed views and falls back to the stored frame view.
    pub fn interpolated_view(&self) -> Option<SceneView> {
        if self.frames.is_empty() {
            return None;
        }

        // Use precomputed views if available
        if let Some(view) = self
            .precomputed_views
            .get(self.current_frame)
            .and_then(|v| v.clone())
        {
            return Some(view);
        }

        // Fall back to per-frame stored view
        self.frames
            .get(self.current_frame)
            .and_then(|f| f.view.clone())
    }

    // =========================================================================
    // Keyframe Management
    // =========================================================================

    /// Store a camera keyframe at the given frame index.
    pub fn store_camera_keyframe(&mut self, frame: usize, view: SceneView) {
        if frame < self.frames.len() {
            self.frames[frame].view = Some(view);
            self.frames[frame].is_camera_keyframe = true;
            self.precomputed_views.clear();
            self.bump_generation();
        }
    }

    /// Store a scene reference and its optional camera keyframe.
    ///
    /// A scene without a view leaves the camera track intact.
    pub fn store_scene_keyframe(
        &mut self,
        frame: usize,
        scene_name: &str,
        view: Option<SceneView>,
    ) {
        let Some(target) = self.frames.get_mut(frame) else {
            return;
        };
        target.scene_name = Some(scene_name.to_owned());
        if let Some(view) = view {
            self.store_camera_keyframe(frame, view);
        } else {
            self.bump_generation();
        }
    }

    /// Store an object keyframe at the given frame index.
    pub fn store_object_keyframe(
        &mut self,
        frame: usize,
        object: &str,
        state: Option<usize>,
        transform: Option<lin_alg::f32::Mat4>,
    ) {
        if frame < self.frames.len() {
            self.frames[frame]
                .object_keyframes
                .insert(object.to_string(), ObjectKeyframe { transform, state });
            self.precomputed_object_transforms.clear();
            self.bump_generation();
        }
    }

    /// Clear camera and scene keys at one frame or throughout the movie.
    pub fn clear_camera_keyframes(&mut self, frame: Option<usize>) {
        let targets = match frame {
            Some(i) => self.frames.get_mut(i..=i).unwrap_or_default(),
            None => self.frames.as_mut_slice(),
        };
        let mut removed_view = false;
        for target in targets {
            removed_view |= target.view.take().is_some();
            target.is_camera_keyframe = false;
            target.scene_name = None;
        }
        if removed_view {
            self.precomputed_views.clear();
        }
        self.bump_generation();
    }

    /// Clear object keyframes at a specific frame for a specific object.
    pub fn clear_object_keyframes(&mut self, frame: Option<usize>, object: &str) {
        match frame {
            Some(f) => {
                if f < self.frames.len() {
                    self.frames[f].object_keyframes.remove(object);
                }
            }
            None => {
                for f in &mut self.frames {
                    f.object_keyframes.remove(object);
                }
            }
        }
        self.precomputed_object_transforms.clear();
        self.bump_generation();
    }

    // =========================================================================
    // Keyframe Interpolation
    // =========================================================================

    /// Precompute camera views using frame-time Hermite and spherical cubic curves.
    pub fn interpolate_keyframes(&mut self, loop_movie: bool) {
        let n = self.frames.len();
        let views = &mut self.precomputed_views;
        views.clear();
        views.resize(n, None);
        let mut keys = Vec::new();
        for (frame, f) in self.frames.iter().enumerate() {
            if let Some(view) = f.view.as_ref().filter(|_| f.is_camera_keyframe) {
                views[frame] = Some(view.clone());
                keys.push((frame, view));
            }
        }

        let Some(&(first, start)) = keys.first() else {
            return;
        };
        if keys.len() == 1 {
            views.fill(Some(start.clone()));
            return;
        }
        let (last, end) = keys[keys.len() - 1];
        if !loop_movie {
            views[..first].fill(Some(start.clone()));
            views[last + 1..].fill(Some(end.clone()));
        }
        // Dense, baked tracks already contain every view in their range.
        let range = if loop_movie { n } else { last - first + 1 };
        if keys.len() < range {
            interpolate_camera(&keys, loop_movie, views);
        }
    }

    /// Compute smooth interpolated object transforms for all frames between keyframes.
    ///
    /// Decomposes Mat4 keyframes into translation (Vec3) + rotation (Quat),
    /// interpolates with Catmull-Rom + SLERP, and recomposes.
    pub fn interpolate_object_keyframes(&mut self, loop_movie: bool) {
        use lin_alg::f32::{Mat4, Vec3};

        let n = self.frames.len();
        if n == 0 {
            self.precomputed_object_transforms.clear();
            return;
        }

        // Collect all object names that have transform keyframes
        let mut object_names: Vec<String> = Vec::new();
        for frame in &self.frames {
            for (name, kf) in &frame.object_keyframes {
                if kf.transform.is_some() && !object_names.contains(name) {
                    object_names.push(name.clone());
                }
            }
        }

        self.precomputed_object_transforms.clear();

        for obj_name in &object_names {
            // Collect keyframes: (frame_index, translation, quaternion)
            let keyframes: Vec<(usize, Vec3, Quat)> = self
                .frames
                .iter()
                .enumerate()
                .filter_map(|(i, f)| {
                    f.object_keyframes.get(obj_name).and_then(|kf| {
                        kf.transform.as_ref().map(|m| {
                            let translation = Vec3::new(m.data[3], m.data[7], m.data[11]);
                            let q = Quat::from_mat4(m).normalized();
                            (i, translation, q)
                        })
                    })
                })
                .collect();

            if keyframes.is_empty() {
                continue;
            }

            let mut transforms: Vec<Option<Mat4>> = vec![None; n];

            // Single keyframe: all frames get that transform
            if keyframes.len() == 1 {
                let m = self.frames[keyframes[0].0]
                    .object_keyframes
                    .get(obj_name)
                    .and_then(|kf| kf.transform.clone());
                transforms = vec![m; n];
                self.precomputed_object_transforms
                    .insert(obj_name.clone(), transforms);
                continue;
            }

            let kf_count = keyframes.len();

            // Interpolate between consecutive keyframe pairs
            for seg in 0..kf_count {
                let next_seg = if seg + 1 < kf_count {
                    seg + 1
                } else if loop_movie {
                    0
                } else {
                    break;
                };

                let (start_frame, ref start_pos, ref start_q) = keyframes[seg];
                let (end_frame, ref end_pos, ref end_q) = keyframes[next_seg];

                let span = if end_frame > start_frame {
                    end_frame - start_frame
                } else if loop_movie && next_seg == 0 {
                    n - start_frame + end_frame
                } else {
                    continue;
                };

                if span == 0 {
                    continue;
                }

                // Catmull-Rom tangent control points
                let prev_seg = if seg > 0 {
                    seg - 1
                } else if loop_movie {
                    kf_count - 1
                } else {
                    seg
                };
                let next_next_seg = if next_seg + 1 < kf_count {
                    next_seg + 1
                } else if loop_movie {
                    0
                } else {
                    next_seg
                };

                let prev_pos = &keyframes[prev_seg].1;
                let next_next_pos = &keyframes[next_next_seg].1;

                let m0 = quat::catmull_rom_tangent_vec3(prev_pos, end_pos);
                let m1 = quat::catmull_rom_tangent_vec3(start_pos, next_next_pos);

                for step in 0..=span {
                    let frame_idx = (start_frame + step) % n;
                    let t = step as f32 / span as f32;

                    let pos = quat::hermite_vec3(start_pos, &m0, end_pos, &m1, t);
                    let rot = Quat::slerp(start_q, end_q, t).to_mat4();

                    // Compose: rotation * translation
                    let mut m = rot;
                    m.data[3] = pos.x;
                    m.data[7] = pos.y;
                    m.data[11] = pos.z;

                    transforms[frame_idx] = Some(m);
                }
            }

            // Hold first keyframe for frames before it
            let first_kf_frame = keyframes[0].0;
            if let Some(ref first_transform) = self.frames[first_kf_frame]
                .object_keyframes
                .get(obj_name)
                .and_then(|kf| kf.transform.clone())
            {
                for transform in transforms.iter_mut().take(first_kf_frame) {
                    if transform.is_none() {
                        *transform = Some(first_transform.clone());
                    }
                }
            }

            // Hold last keyframe for frames after it
            if !loop_movie {
                let last_kf_frame = keyframes[kf_count - 1].0;
                if let Some(ref last_transform) = self.frames[last_kf_frame]
                    .object_keyframes
                    .get(obj_name)
                    .and_then(|kf| kf.transform.clone())
                {
                    for transform in transforms.iter_mut().take(n).skip(last_kf_frame + 1) {
                        if transform.is_none() {
                            *transform = Some(last_transform.clone());
                        }
                    }
                }
            }

            self.precomputed_object_transforms
                .insert(obj_name.clone(), transforms);
        }
    }

    /// Get the interpolated object transform for the current frame.
    pub fn interpolated_object_transform(&self, object: &str) -> Option<lin_alg::f32::Mat4> {
        self.precomputed_object_transforms
            .get(object)
            .and_then(|transforms| transforms.get(self.current_frame))
            .and_then(|t| t.clone())
    }

    /// Get all object names that have interpolated transforms for the current frame.
    pub fn objects_with_transforms(&self) -> Vec<(String, lin_alg::f32::Mat4)> {
        let mut result = Vec::new();
        for (name, transforms) in &self.precomputed_object_transforms {
            if let Some(Some(transform)) = transforms.get(self.current_frame) {
                result.push((name.clone(), transform.clone()));
            }
        }
        result
    }

    /// Check if precomputed interpolation data is available.
    pub fn has_interpolation(&self) -> bool {
        !self.precomputed_views.is_empty()
    }

    /// Get the scene name for the current frame, if any.
    pub fn current_scene_name(&self) -> Option<&str> {
        self.frames
            .get(self.current_frame)
            .and_then(|f| f.scene_name.as_deref())
    }

    /// Enable or disable rock mode
    pub fn set_rock(&mut self, enabled: bool) {
        self.rock_enabled = enabled;
        self.rock_angle = 0.0;
        self.rock_offset = 0.0;
    }

    /// Check if rock mode is enabled
    pub fn is_rock_enabled(&self) -> bool {
        self.rock_enabled
    }

    /// Get the current rock angle for view modification
    pub fn rock_angle(&self) -> f32 {
        self.rock_angle
    }

    /// Update rock animation
    ///
    /// Returns the incremental delta angle to apply to the view.
    pub fn update_rock(&mut self, dt: f32, amplitude: f32, speed: f32) -> f32 {
        if !self.rock_enabled || !dt.is_finite() || dt <= 0.0 {
            return 0.0;
        }

        self.rock_angle += dt * speed;
        let next_offset = amplitude * self.rock_angle.sin();
        let delta = next_offset - self.rock_offset;
        self.rock_offset = next_offset;
        delta
    }
}

// Keep the transformed channels in f64 until the final conversion to SceneView:
// log/exp and subtracting nearby clipping distances would otherwise lose precision.
type CameraChannels = [f64; 9];

// Coordinates for the entire track. Switching coordinate systems at a key
// would make its incoming and outgoing derivatives incompatible.
struct CameraSpace {
    log_distance: bool,
    log_fov: bool,
    relative_clip: bool,
}

impl CameraSpace {
    fn for_keys(keys: &[(usize, &SceneView)], segments: usize) -> Self {
        let mut relative_clip = true;
        for i in 0..segments {
            let a = keys[i].1;
            let b = keys[(i + 1) % keys.len()].1;
            if a.position.z != b.position.z
                && (a.clip_front == b.clip_front || a.clip_back == b.clip_back)
            {
                relative_clip = false;
                break;
            }
            // Bound the near plane over the full segment using monotonicity of
            // distance, center offset and half-width, even for asymmetric cuts.
            let (ca, wa) = Self::relative_slab(a);
            let (cb, wb) = Self::relative_slab(b);
            let depth = f64::from(a.position.z.min(b.position.z));
            if depth + ca.min(cb) <= wa.max(wb) {
                relative_clip = false;
                break;
            }
        }
        Self {
            log_distance: keys.iter().all(|(_, v)| v.position.z > 0.0),
            log_fov: keys.iter().all(|(_, v)| v.fov > 0.0 && v.fov < 180.0),
            relative_clip,
        }
    }

    fn relative_slab(view: &SceneView) -> (f64, f64) {
        let front = f64::from(view.clip_front);
        let back = f64::from(view.clip_back);
        (
            (front + back) * 0.5 - f64::from(view.position.z),
            (back - front) * 0.5,
        )
    }

    fn encode(&self, view: &SceneView) -> CameraChannels {
        let d = f64::from(view.position.z);
        let fov = f64::from(view.fov);
        let (clip, width) = if self.relative_clip {
            Self::relative_slab(view)
        } else {
            let front = f64::from(view.clip_front);
            (front, f64::from(view.clip_back) - front)
        };
        [
            f64::from(view.position.x),
            f64::from(view.position.y),
            if self.log_distance { d.ln() } else { d },
            f64::from(view.origin.x),
            f64::from(view.origin.y),
            f64::from(view.origin.z),
            if self.log_fov {
                (fov.to_radians() * 0.5).tan().ln()
            } else {
                fov
            },
            clip,
            width,
        ]
    }

    fn decode(
        &self,
        values: CameraChannels,
        rotation: lin_alg::f32::Mat4,
        from: &SceneView,
        to: &SceneView,
    ) -> SceneView {
        let [x, y, z, ox, oy, oz, angle, clip, width] = values;
        let d = if self.log_distance { z.exp() } else { z };
        let fov = if self.log_fov {
            (2.0 * angle.exp().atan()).to_degrees()
        } else {
            angle
        };
        let (front, back) = if self.relative_clip {
            (d + clip - width, d + clip + width)
        } else if from.position.z != to.position.z {
            // Both planes must travel the same fraction of the depth interval
            // as the camera. This preserves fixed planes and interpolates the
            // clearance on either side of the target as a convex combination.
            let start = f64::from(from.position.z);
            let u = ((d - start) / (f64::from(to.position.z) - start)).clamp(0.0, 1.0);
            let plane = |a: f32, b: f32| f64::from(a) * (1.0 - u) + f64::from(b) * u;
            (
                plane(from.clip_front, to.clip_front),
                plane(from.clip_back, to.clip_back),
            )
        } else {
            (clip, clip + width)
        };
        // A thin slab can round to a single f32 plane, making projection singular.
        let clip_front = front as f32;
        let mut clip_back = back as f32;
        if width > 0.0 && clip_back == clip_front {
            clip_back = clip_front.next_up();
        }
        SceneView {
            rotation,
            position: Vec3::new(x as f32, y as f32, d as f32),
            origin: Vec3::new(ox as f32, oy as f32, oz as f32),
            clip_front,
            clip_back,
            fov: fov as f32,
        }
    }
}

struct CameraKey {
    values: CameraChannels,
    slopes: CameraChannels,
    rotation: Quat,
    velocity: Vec3,
}

fn interpolate_camera(
    keys: &[(usize, &SceneView)],
    loop_movie: bool,
    views: &mut [Option<SceneView>],
) {
    let count = keys.len();
    let segments = if loop_movie { count } else { count - 1 };
    let space = CameraSpace::for_keys(keys, segments);
    let mut curve = Vec::with_capacity(count);
    let mut previous = Quat::identity();
    for &(_, view) in keys {
        let rotation = previous.align(Quat::from_mat4(&view.rotation).normalized());
        curve.push(CameraKey {
            values: space.encode(view),
            slopes: [0.0; 9],
            rotation,
            velocity: Vec3::default(),
        });
        previous = rotation;
    }

    let n = views.len();
    let span = |i: usize| {
        if i + 1 < count {
            keys[i + 1].0 - keys[i].0
        } else {
            n - keys[i].0 + keys[0].0
        }
    };
    // Open tracks start and end at rest. In a cycle even the first and last
    // keys have two neighbors, with the time across the seam included.
    let first_interior = usize::from(!loop_movie);
    for i in first_interior..segments {
        let prev = (i + count - 1) % count;
        let next = (i + 1) % count;
        let before = span(prev) as f64;
        let after = span(i) as f64;
        let a = &curve[prev];
        let b = &curve[i];
        let c = &curve[next];
        let slopes = std::array::from_fn(|j| {
            quat::monotone_slope(
                (b.values[j] - a.values[j]) / before,
                (c.values[j] - b.values[j]) / after,
                before,
                after,
            )
        });
        let q = b.rotation;
        let incoming = q.rotation_to(q.align(a.rotation)) * (-1.0 / before as f32);
        let outgoing = q.rotation_to(q.align(c.rotation)) * (1.0 / after as f32);
        curve[i].velocity = quat::angular_velocity(incoming, outgoing, before as f32, after as f32);
        curve[i].slopes = slopes;
    }

    for i in 0..segments {
        let h = span(i);
        if h == 1 {
            continue;
        }
        let next = (i + 1) % count;
        let (start, from) = keys[i];
        let to = keys[next].1;
        let a = &curve[i];
        let b = &curve[next];
        // A full turn can end at -q. Align the closing arc locally without
        // changing the lift chosen for the rest of the track.
        let rotation = (from.rotation.data != to.rotation.data).then(|| {
            quat::RotationCurve::new(
                a.rotation,
                a.rotation.align(b.rotation),
                a.velocity,
                b.velocity,
                h as f32,
            )
        });
        for step in 1..h {
            let t = step as f32 / h as f32;
            let values = std::array::from_fn(|j| {
                let left = a.values[j];
                let delta = b.values[j] - left;
                if delta == 0.0 {
                    return left;
                }
                // Normalize the interval to keep the Hermite basis well scaled.
                let scale = h as f64 / delta;
                let u = quat::hermite(
                    0.0,
                    (a.slopes[j] * scale) as f32,
                    1.0,
                    (b.slopes[j] * scale) as f32,
                    t,
                );
                let u = f64::from(u.clamp(0.0, 1.0));
                left * (1.0 - u) + b.values[j] * u
            });
            let matrix = match &rotation {
                Some(r) => r.sample(t).to_mat4(),
                None => from.rotation.clone(),
            };
            views[(start + step) % n] = Some(space.decode(values, matrix, from, to));
        }
    }
}

#[cfg(test)]
fn camera_at(movie: &mut Movie, frame: usize) -> SceneView {
    movie.goto_frame(frame);
    movie.interpolated_view().unwrap()
}

#[test]
fn scene_and_camera_keys_can_be_written_in_either_order() {
    let mut movie = Movie::new();
    movie.set_from_spec(vec![1, 2, 1]);
    let pose = SceneView {
        fov: 23.,
        ..SceneView::default()
    };
    movie.store_scene_keyframe(0, "style", None);
    assert!(!movie.frame_at(0).unwrap().is_empty());
    movie.store_camera_keyframe(1, pose.clone());
    movie.interpolate_keyframes(false);
    assert_eq!(camera_at(&mut movie, 0).fov, pose.fov);
    movie.store_camera_keyframe(0, pose.clone());
    movie.store_scene_keyframe(1, "style", None);
    movie.store_scene_keyframe(2, "other", Some(SceneView::default()));
    movie.store_scene_keyframe(2, "style", None);
    movie.store_scene_keyframe(2, "full", Some(pose.clone()));
    assert_eq!(
        movie.frame_at(2).unwrap().scene_name.as_deref(),
        Some("full")
    );
    movie.store_scene_keyframe(2, "style", None);
    for i in 0..3 {
        let frame = movie.frame_at(i).unwrap();
        assert_eq!(frame.scene_name.as_deref(), Some("style"));
        assert!(frame.is_camera_keyframe);
        assert_eq!(frame.view.as_ref().unwrap().fov, pose.fov);
    }
    movie.store_object_keyframe(1, "mol", Some(3), None);
    movie.clear_camera_keyframes(Some(0));
    assert!(movie.frame_at(0).unwrap().is_empty());
    assert!(!movie.frame_at(1).unwrap().is_empty());
    movie.clear_camera_keyframes(None);
    for frame in &movie.frames {
        assert!(frame.scene_name.is_none() && frame.view.is_none() && !frame.is_camera_keyframe);
    }
    assert_eq!(
        movie.frame_at(1).unwrap().object_keyframes["mol"].state,
        Some(3)
    );
    assert_eq!(movie.frame_to_state(1), 1);
}

#[test]
fn editing_scene_markers_preserves_interpolated_views_across_the_loop_seam() {
    let mut movie = Movie::with_frames(17);
    for frame in [2, 6, 14] {
        let mut view = SceneView::default();
        view.origin.x = frame as f32;
        movie.store_camera_keyframe(frame, view);
    }
    movie.interpolate_keyframes(true);
    let seam = camera_at(&mut movie, 0).to_pymol_array();
    for name in ["first", "second", "second"] {
        movie.store_scene_keyframe(0, name, None);
        assert_eq!(camera_at(&mut movie, 0).to_pymol_array(), seam);
    }
    movie.interpolate_keyframes(true);
    assert_eq!(camera_at(&mut movie, 0).to_pymol_array(), seam);
    movie.clear_camera_keyframes(Some(0));
    assert_eq!(camera_at(&mut movie, 0).to_pymol_array(), seam);
    movie.clear_camera_keyframes(Some(2));
    assert!(movie.interpolated_view().is_none());
}

#[test]
fn camera_constant_speed_survives_unequal_key_intervals() {
    let mut movie = Movie::with_frames(76);
    for frame in [0, 15, 45, 75] {
        let mut view = SceneView::default();
        view.position.x = frame as f32;
        view.origin.y = -2.0 * frame as f32;
        movie.store_camera_keyframe(frame, view);
    }
    movie.interpolate_keyframes(false);
    for frame in 15..=45 {
        let view = camera_at(&mut movie, frame);
        assert!((view.position.x - frame as f32).abs() < 1e-5);
        assert!((view.origin.y + 2.0 * frame as f32).abs() < 1e-5);
    }
}

#[test]
fn camera_holds_identical_poses_without_extra_keys() {
    let mut movie = Movie::with_frames(82);
    let mut pose = SceneView::default();
    pose.position.z = 150.0;
    pose.origin.x = 2.0;
    pose.clip_front = 30.0;
    pose.clip_back = 270.0;
    movie.store_camera_keyframe(0, SceneView::default());
    movie.store_camera_keyframe(10, pose.clone());
    movie.store_scene_keyframe(80, "next", Some(pose.clone()));
    movie.store_camera_keyframe(81, SceneView::default());
    movie.interpolate_keyframes(false);
    for frame in 10..=80 {
        assert_eq!(
            camera_at(&mut movie, frame).to_pymol_array(),
            pose.to_pymol_array()
        );
    }
    assert_eq!(movie.current_scene_name(), Some("next"));
}

#[test]
fn camera_zoom_preserves_relative_clipping_and_optical_midpoint() {
    let mut movie = Movie::with_frames(61);
    for (frame, z) in [(0, 750.0), (60, 150.0)] {
        let mut view = SceneView::default();
        view.position.z = z;
        view.clip_front = z - 120.0;
        view.clip_back = z + 100.0;
        movie.store_camera_keyframe(frame, view);
    }
    movie.interpolate_keyframes(false);
    let mid = camera_at(&mut movie, 30);
    assert!((mid.position.z - (750.0_f32 * 150.0).sqrt()).abs() < 1e-4);
    for frame in 0..=60 {
        let view = camera_at(&mut movie, frame);
        assert!((view.position.z - view.clip_front - 120.0).abs() < 1e-4);
        assert!((view.clip_back - view.position.z - 100.0).abs() < 1e-4);
    }
}

#[test]
fn camera_zoom_keeps_the_target_visible_as_the_slab_shrinks() {
    use crate::camera::{Camera, Projection};

    let mut camera = Camera::new();
    let mut movie = Movie::with_frames(61);
    for (frame, radius) in [(0, 88.0), (60, 2.7)] {
        camera.zoom_to_sphere(Vec3::default(), radius, 0.0);
        movie.store_camera_keyframe(frame, camera.current_view());
    }
    movie.interpolate_keyframes(false);
    for frame in 0..=60 {
        let view = camera_at(&mut movie, frame);
        camera.set_view(view);
        for projection in [Projection::Orthographic, Projection::Perspective] {
            camera.set_projection(projection);
            assert!(
                camera
                    .project_to_screen(Vec3::default(), (0.0, 0.0, 480.0, 360.0))
                    .is_some(),
                "target clipped at frame {frame} in {projection:?}"
            );
        }
    }
}

#[test]
fn camera_zoom_keeps_the_near_margin_when_the_far_plane_is_fixed() {
    let mut movie = Movie::with_frames(61);
    for (frame, z) in [(0, 750.0), (60, 150.0)] {
        let mut view = SceneView::default();
        view.position.z = z;
        view.clip_front = z - 50.0;
        view.clip_back = 1000.0;
        movie.store_camera_keyframe(frame, view);
    }
    movie.interpolate_keyframes(false);
    for frame in 0..=60 {
        let view = camera_at(&mut movie, frame);
        assert_eq!(view.clip_back, 1000.0);
        assert!((view.position.z - view.clip_front - 50.0).abs() < 1e-4);
    }
}

#[test]
fn camera_rotation_slows_to_a_stop_at_a_hold() {
    let mut movie = Movie::with_frames(81);
    let half = std::f32::consts::FRAC_PI_4;
    let pose = SceneView {
        rotation: Quat::new(half.cos(), 0.0, half.sin(), 0.0).to_mat4(),
        ..SceneView::default()
    };
    movie.store_camera_keyframe(0, SceneView::default());
    movie.store_camera_keyframe(60, pose.clone());
    movie.store_camera_keyframe(80, pose.clone());
    movie.interpolate_keyframes(false);
    let before = camera_at(&mut movie, 59).rotation;
    let remaining = before.data[0].atan2(before.data[8]).to_degrees();
    assert!((0.0..0.1).contains(&remaining), "{remaining} degrees left");
    for frame in 60..=80 {
        assert_eq!(
            camera_at(&mut movie, frame).rotation.data,
            pose.rotation.data
        );
    }
}

#[test]
fn camera_cycle_completes_a_turn_across_the_seam() {
    let mut movie = Movie::with_frames(100);
    for (frame, degrees) in [(5, 0.0_f32), (30, 90.0), (55, 180.0), (80, 270.0)] {
        let half = degrees.to_radians() * 0.5;
        let view = SceneView {
            rotation: Quat::new(half.cos(), 0.0, half.sin(), 0.0).to_mat4(),
            ..SceneView::default()
        };
        movie.store_camera_keyframe(frame, view);
    }
    movie.interpolate_keyframes(true);
    for frame in 0..100 {
        let view = camera_at(&mut movie, frame);
        let angle = ((frame as f32 - 5.0) * 3.6).to_radians();
        assert!((view.rotation.data[0] - angle.cos()).abs() < 1e-5);
        assert!((view.rotation.data[8] - angle.sin()).abs() < 1e-5);
        assert_eq!(view.position.z, 50.0);
    }
    movie.interpolate_keyframes(false);
    for (frame, key) in [(0, 5), (99, 80)] {
        assert_eq!(
            camera_at(&mut movie, frame).rotation.data,
            camera_at(&mut movie, key).rotation.data
        );
    }
}

#[test]
fn camera_preserves_fixed_planes_during_dolly_zoom() {
    let mut movie = Movie::with_frames(21);
    for (frame, distance, tangent) in [(0, 100.0, 1.0_f32), (20, 400.0, 0.25)] {
        let mut view = SceneView::default();
        view.position.z = distance;
        view.fov = 2.0 * tangent.atan().to_degrees();
        view.clip_front = 80.0;
        view.clip_back = 500.0;
        movie.store_camera_keyframe(frame, view);
    }
    movie.interpolate_keyframes(false);
    for frame in 0..=20 {
        let view = camera_at(&mut movie, frame);
        assert_eq!((view.clip_front, view.clip_back), (80.0, 500.0));
        let half_height = view.position.z * (view.fov.to_radians() * 0.5).tan();
        assert!((half_height - 100.0).abs() < 1e-4);
    }
}

#[test]
fn camera_handles_signed_distance_and_narrow_moving_slabs() {
    let mut movie = Movie::with_frames(21);
    for (frame, distance) in [(0, -50.0), (10, 0.0), (20, 50.0)] {
        let mut view = SceneView::default();
        view.position.z = distance;
        view.clip_front = distance + 51.0;
        view.clip_back = view.clip_front + 0.5;
        movie.store_camera_keyframe(frame, view);
    }
    movie.interpolate_keyframes(false);
    let mut previous = -50.0;
    for frame in 0..=20 {
        let view = camera_at(&mut movie, frame);
        assert!((previous..=50.0).contains(&view.position.z));
        assert!(view.clip_front > 0.0 && view.clip_front < view.clip_back);
        previous = view.position.z;
    }
    assert_eq!(camera_at(&mut movie, 10).position.z, 0.0);
}

#[test]
fn camera_keeps_distinct_clip_planes_after_rounding() {
    let mut movie = Movie::with_frames(3);
    for (frame, front) in [(0, 1.0 + 6.0 * f32::EPSILON), (2, 3.0)] {
        let view = SceneView {
            position: Vec3::new(0.0, 0.0, 1.0),
            clip_front: front,
            clip_back: front.next_up(),
            ..SceneView::default()
        };
        movie.store_camera_keyframe(frame, view);
    }
    movie.interpolate_keyframes(false);
    let mid = camera_at(&mut movie, 1);
    assert!(mid.clip_front < mid.clip_back);
}

#[test]
fn camera_keeps_exact_keys_when_baked_resized_or_cleared() {
    let mut movie = Movie::with_frames(3);
    let mut pose = SceneView::default();
    // A round trip through a normalized quaternion would change the stored bits.
    pose.rotation.data[0] = 0.9999999;
    movie.store_camera_keyframe(1, pose.clone());
    movie.interpolate_keyframes(false);
    assert_eq!(
        camera_at(&mut movie, 2).to_pymol_array(),
        pose.to_pymol_array()
    );
    for frame in [0, 2] {
        movie.store_camera_keyframe(frame, SceneView::default());
    }
    for looping in [false, true] {
        movie.interpolate_keyframes(looping);
        assert_eq!(
            camera_at(&mut movie, 1).to_pymol_array(),
            pose.to_pymol_array()
        );
    }
    movie.set_frame_count(7);
    movie.interpolate_keyframes(true);
    assert_eq!(
        camera_at(&mut movie, 1).to_pymol_array(),
        pose.to_pymol_array()
    );
    movie.clear_camera_keyframes(None);
    movie.interpolate_keyframes(true);
    assert!(movie.interpolated_view().is_none());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_movie_creation() {
        let movie = Movie::new();
        assert!(movie.is_empty());
        assert!(movie.is_stopped());
        assert_eq!(movie.fps(), 30.0);
    }

    #[test]
    fn test_movie_with_frames() {
        let movie = Movie::with_frames(10);
        assert_eq!(movie.frame_count(), 10);
        assert!(!movie.is_empty());
    }

    #[test]
    fn test_movie_frame_navigation() {
        let mut movie = Movie::with_frames(5);

        assert_eq!(movie.current_frame(), 0);
        movie.next_frame();
        assert_eq!(movie.current_frame(), 1);
        movie.prev_frame();
        assert_eq!(movie.current_frame(), 0);

        movie.goto_frame(3);
        assert_eq!(movie.current_frame(), 3);

        movie.fast_forward();
        assert_eq!(movie.current_frame(), 4);

        movie.rewind();
        assert_eq!(movie.current_frame(), 0);
    }

    #[test]
    fn test_movie_add_remove_frames() {
        let mut movie = Movie::new();

        movie.add_frame(MovieFrame::new());
        movie.add_frame(MovieFrame::new());
        assert_eq!(movie.frame_count(), 2);

        movie.remove_frame(0);
        assert_eq!(movie.frame_count(), 1);

        movie.clear();
        assert!(movie.is_empty());
    }

    #[test]
    fn test_movie_generation_tracks_structural_changes_only() {
        let mut movie = Movie::with_frames(3);
        let initial = movie.generation();

        movie.goto_frame(1);
        movie.play();
        movie.update(0.1);
        movie.pause();
        movie.stop();
        assert_eq!(movie.generation(), initial);

        movie.set_from_spec(vec![1, 2, 3]);
        let after_mset = movie.generation();
        assert!(after_mset > initial);

        movie.append_from_spec(vec![3]);
        let after_append = movie.generation();
        assert!(after_append > after_mset);

        movie.set_frame_count(5);
        let after_resize = movie.generation();
        assert!(after_resize > after_append);

        movie.store_camera_keyframe(0, SceneView::default());
        let after_camera = movie.generation();
        assert!(after_camera > after_resize);

        movie.store_object_keyframe(0, "mol", Some(1), None);
        let after_object = movie.generation();
        assert!(after_object > after_camera);

        movie.clear_camera_keyframes(Some(0));
        let after_clear = movie.generation();
        assert!(after_clear > after_object);
    }

    #[test]
    fn test_movie_fps() {
        let mut movie = Movie::new();

        movie.set_fps(60.0);
        assert_eq!(movie.fps(), 60.0);

        movie.set_fps(0.0); // Should clamp to minimum
        assert!(movie.fps() >= 0.1);
    }

    #[test]
    fn test_movie_loop_mode() {
        let mut movie = Movie::new();

        assert_eq!(movie.loop_mode(), LoopMode::Once);
        movie.set_loop_mode(LoopMode::Loop);
        assert_eq!(movie.loop_mode(), LoopMode::Loop);
    }

    #[test]
    fn test_movie_playback_state() {
        let mut movie = Movie::with_frames(3);

        assert!(movie.is_stopped());

        movie.play();
        assert!(movie.is_playing());

        movie.pause();
        assert!(movie.is_paused());

        movie.resume();
        assert!(movie.is_playing());

        movie.stop();
        assert!(movie.is_stopped());
    }

    #[test]
    fn test_movie_toggle() {
        let mut movie = Movie::with_frames(3);

        movie.toggle(); // stopped -> playing
        assert!(movie.is_playing());

        movie.toggle(); // playing -> paused
        assert!(movie.is_paused());

        movie.toggle(); // paused -> playing
        assert!(movie.is_playing());
    }

    #[test]
    fn test_movie_frame_data() {
        let mut frame = MovieFrame::new();

        assert!(frame.is_empty());

        frame.set_object_state("protein", 5);
        frame.add_command("show cartoon");

        assert!(!frame.is_empty());
        assert_eq!(frame.object_states.get("protein"), Some(&5));
        assert_eq!(frame.commands.len(), 1);
    }

    #[test]
    fn test_movie_advance_loop() {
        let mut movie = Movie::with_frames(3);
        movie.set_loop_mode(LoopMode::Loop);
        movie.direction = PlayDirection::Forward;
        movie.current_frame = 2; // Last frame
        movie.state = PlaybackState::Playing;

        movie.advance_frame();
        assert_eq!(movie.current_frame(), 0); // Should wrap to first
    }

    #[test]
    fn test_movie_advance_swing() {
        let mut movie = Movie::with_frames(3);
        movie.set_loop_mode(LoopMode::Swing);
        movie.direction = PlayDirection::Forward;
        movie.current_frame = 2; // Last frame
        movie.state = PlaybackState::Playing;

        movie.advance_frame();
        assert_eq!(movie.current_frame(), 1); // Should reverse
        assert_eq!(movie.direction, PlayDirection::Backward);
    }

    #[test]
    fn test_effective_frame_count_no_movie() {
        let mut movie = Movie::new();
        assert_eq!(movie.effective_frame_count(), 1); // default n_object_states
        assert!(!movie.has_movie());

        movie.set_n_object_states(41);
        assert_eq!(movie.effective_frame_count(), 41);
        assert!(!movie.has_movie());
    }

    #[test]
    fn test_effective_frame_count_with_movie() {
        let mut movie = Movie::new();
        movie.set_n_object_states(41);
        movie.set_from_spec(vec![1; 100]); // 100 frames, all state 1
        assert_eq!(movie.effective_frame_count(), 100);
        assert!(movie.has_movie());
    }

    #[test]
    fn test_frame_to_state_identity() {
        let mut movie = Movie::new();
        movie.set_n_object_states(41);
        // No mset → identity mapping
        assert_eq!(movie.frame_to_state(0), 0);
        assert_eq!(movie.frame_to_state(5), 5);
        assert_eq!(movie.frame_to_state(40), 40);
    }

    #[test]
    fn test_frame_to_state_mset() {
        let mut movie = Movie::new();
        // mset 1 -41 → states [1, 2, ..., 41] (1-indexed)
        let states: Vec<usize> = (1..=41).collect();
        movie.set_from_spec(states);

        // frame_to_state converts 1-indexed → 0-indexed
        assert_eq!(movie.frame_to_state(0), 0); // state_index=1 → 0
        assert_eq!(movie.frame_to_state(1), 1); // state_index=2 → 1
        assert_eq!(movie.frame_to_state(40), 40); // state_index=41 → 40
    }

    #[test]
    fn test_frame_to_state_constant() {
        let mut movie = Movie::new();
        // mset 1 x100 → all frames map to state 1 (1-indexed)
        movie.set_from_spec(vec![1; 100]);

        assert_eq!(movie.frame_to_state(0), 0); // state_index=1 → 0
        assert_eq!(movie.frame_to_state(50), 0); // state_index=1 → 0
        assert_eq!(movie.frame_to_state(99), 0); // state_index=1 → 0
    }

    #[test]
    fn test_navigation_without_explicit_movie() {
        let mut movie = Movie::new();
        movie.set_n_object_states(5);

        // Navigation should work with effective frames
        assert_eq!(movie.current_frame(), 0);
        movie.next_frame();
        assert_eq!(movie.current_frame(), 1);
        movie.next_frame();
        assert_eq!(movie.current_frame(), 2);
        movie.prev_frame();
        assert_eq!(movie.current_frame(), 1);

        movie.fast_forward();
        assert_eq!(movie.current_frame(), 4); // last frame

        movie.rewind();
        assert_eq!(movie.current_frame(), 0);

        movie.goto_frame(3);
        assert_eq!(movie.current_frame(), 3);

        // Out of range should be no-op
        movie.goto_frame(10);
        assert_eq!(movie.current_frame(), 3);
    }

    #[test]
    fn test_play_without_explicit_movie() {
        let mut movie = Movie::new();
        movie.set_n_object_states(5);

        movie.play();
        assert!(movie.is_playing()); // should start playing
    }

    #[test]
    fn test_deterministic_update_advances_by_dt() {
        let mut movie = Movie::with_frames(3);
        movie.set_loop_mode(LoopMode::Loop);
        movie.set_fps(10.0);
        movie.play();

        assert!(movie.update(0.11));
        assert_eq!(movie.current_frame(), 1);

        assert!(movie.update(0.21));
        assert_eq!(movie.current_frame(), 0);
        assert!(movie.is_playing());
    }

    #[test]
    fn test_once_update_stops_at_end() {
        let mut movie = Movie::with_frames(2);
        movie.set_loop_mode(LoopMode::Once);
        movie.set_fps(10.0);
        movie.play();

        assert!(movie.update(0.11));
        assert_eq!(movie.current_frame(), 1);

        assert!(!movie.update(0.11));
        assert_eq!(movie.current_frame(), 1);
        assert!(movie.is_stopped());
    }

    #[test]
    fn test_rock_returns_bounded_incremental_delta() {
        let mut movie = Movie::new();
        movie.set_rock(true);
        let amplitude = 45.0_f32.to_radians();
        let mut accumulated = 0.0;
        let mut moved = false;

        for _ in 0..240 {
            accumulated += movie.update_rock(1.0 / 60.0, amplitude, 5.0);
            assert!(accumulated.abs() <= amplitude + 1.0e-5);
            moved |= accumulated.abs() > 1.0e-5;
        }
        assert!(moved, "enabled rocking must move the camera");
    }
}
