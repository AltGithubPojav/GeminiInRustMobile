//! Performance & idle frame-throttling primitives.
//!
//! Ensures `gemini-desktop` runs at full native refresh rate (144Hz+) when
//! streaming responses, animating springs, or illuminating LumaVeil, while
//! dropping to 0 FPS (~0% GPU / <1% CPU) when completely idle.

use std::time::{Duration, Instant};

/// Critically-damped / smooth spring scalar for micro-interactions (sidebar,
/// chip transitions, message entrance, lightbox zoom).
#[derive(Debug, Clone)]
pub struct SpringValue {
    pub value: f32,
    pub target: f32,
    pub velocity: f32,
    pub stiffness: f32,
    pub damping: f32,
    pub epsilon: f32,
}

impl SpringValue {
    pub fn new(initial: f32, stiffness: f32, damping: f32) -> Self {
        Self {
            value: initial,
            target: initial,
            velocity: 0.0,
            stiffness,
            damping,
            epsilon: 0.001,
        }
    }

    /// Snappy MD3 emphasized-decelerate spring preset.
    pub fn md3_emphasized(initial: f32) -> Self {
        Self::new(initial, 260.0, 28.0)
    }

    /// Smooth gentle spring preset for ambient effects and zoom.
    pub fn md3_gentle(initial: f32) -> Self {
        Self::new(initial, 160.0, 22.0)
    }

    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    pub fn snap(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    /// Advances the spring by `dt` seconds. Returns `true` if still animating.
    pub fn step(&mut self, dt: f32, reduce_motion: bool) -> bool {
        if reduce_motion {
            let changed = (self.value - self.target).abs() > f32::EPSILON;
            self.snap(self.target);
            return changed;
        }

        if !self.is_moving() {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }

        // Sub-step clamped dt for stability even after long idle sleeps.
        let clamped_dt = dt.clamp(0.0005, 0.05);
        let substeps = if clamped_dt > 0.016 { 2 } else { 1 };
        let h = clamped_dt / substeps as f32;

        for _ in 0..substeps {
            let displacement = self.value - self.target;
            let accel = -self.stiffness * displacement - self.damping * self.velocity;
            self.velocity += accel * h;
            self.value += self.velocity * h;
        }

        if !self.is_moving() {
            self.value = self.target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }

    pub fn is_moving(&self) -> bool {
        (self.value - self.target).abs() > self.epsilon || self.velocity.abs() > self.epsilon * 4.0
    }
}

/// Apple (macOS/iOS) tarzı cubic ease-out (`1 - (1 - t)^3`) görünüm geçiş animasyonu.
/// ~250 ms sürer; crossfade (opaklık) ve hafif yukarı kayma (8px slide-up) üretir.
/// Tamamlandığında tamamen uyur (0 FPS idle-sleep).
#[derive(Debug, Clone)]
pub struct ViewTransition {
    elapsed: f32,
    duration: f32,
    active: bool,
}

impl Default for ViewTransition {
    fn default() -> Self {
        Self::settled()
    }
}

impl ViewTransition {
    pub fn settled() -> Self {
        Self {
            elapsed: 0.25,
            duration: 0.25,
            active: false,
        }
    }

    /// Yeni bir Apple tarzı crossfade + slide-up geçişi başlatır.
    pub fn restart(&mut self) {
        self.elapsed = 0.0;
        self.duration = 0.25;
        self.active = true;
    }

    pub fn step(&mut self, dt: f32, reduce_motion: bool) -> bool {
        if !self.active {
            return false;
        }
        if reduce_motion {
            self.elapsed = self.duration;
            self.active = false;
            return false;
        }
        self.elapsed = (self.elapsed + dt.clamp(0.0005, 0.05)).min(self.duration);
        if self.elapsed >= self.duration {
            self.active = false;
        }
        self.active
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Cubic ease-out ilerleme değeri (`0.0..=1.0`).
    pub fn eased(&self) -> f32 {
        if !self.active || self.duration <= 0.0 {
            return 1.0;
        }
        let t = (self.elapsed / self.duration).clamp(0.0, 1.0);
        1.0 - (1.0 - t).powi(3)
    }

    /// Görünüm opaklığı (çok hafif başlangıç eşiğiyle ani kararma yapmadan yumuşak crossfade).
    pub fn opacity(&self) -> f32 {
        if !self.active {
            return 1.0;
        }
        (0.18 + 0.82 * self.eased()).clamp(0.0, 1.0)
    }

    /// Yukarı kayma ofseti (başlangıçta 8 px, biterken 0 px).
    pub fn slide_up_px(&self) -> f32 {
        if !self.active {
            return 0.0;
        }
        (1.0 - self.eased()) * 8.0
    }
}

/// Active reasons for requesting additional frames from `egui`.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameActivity {
    pub streaming: bool,
    pub thinking: bool,
    pub luma_veil_animating: bool,
    pub springs_animating: bool,
    pub media_spinners_active: bool,
    pub toast_active: bool,
}

impl FrameActivity {
    pub fn needs_high_refresh(&self) -> bool {
        self.streaming || self.thinking || self.luma_veil_animating || self.springs_animating
    }

    #[cfg(test)]
    pub fn is_completely_idle(&self) -> bool {
        !self.needs_high_refresh() && !self.media_spinners_active && !self.toast_active
    }
}

/// Repaint policy computed at the end of every UI frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepaintMode {
    /// Continuous native refresh (144Hz+) during streaming, LumaVeil waves, or springs.
    HighRefresh,
    /// Low-frequency timer wakeup for loading spinners / toast expiry.
    LowPowerTick(Duration),
    /// Strict reactive idle sleep — zero repaint requests issued.
    IdleSleep,
}

/// Governs reactive frame scheduling and computes lightweight telemetry.
pub struct FrameGovernor {
    last_frame_at: Instant,
    ema_frame_ms: f32,
    current_mode: RepaintMode,
    frames_in_window: u32,
    window_start: Instant,
    measured_fps: f32,
}

impl Default for FrameGovernor {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameGovernor {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            last_frame_at: now,
            ema_frame_ms: 0.0,
            current_mode: RepaintMode::IdleSleep,
            frames_in_window: 0,
            window_start: now,
            measured_fps: 0.0,
        }
    }

    /// Computes frame delta time clamped safely after idle wakeups.
    pub fn begin_frame(&mut self) -> f32 {
        let now = Instant::now();
        let raw_dt = now.duration_since(self.last_frame_at).as_secs_f32();
        self.last_frame_at = now;

        // Track rolling FPS without allocating.
        self.frames_in_window += 1;
        let window_elapsed = now.duration_since(self.window_start).as_secs_f32();
        if window_elapsed >= 0.75 {
            self.measured_fps = self.frames_in_window as f32 / window_elapsed;
            self.frames_in_window = 0;
            self.window_start = now;
        }

        // Ignore multi-second idle gaps in the frame-time EMA.
        if raw_dt < 0.25 {
            let ms = raw_dt * 1000.0;
            self.ema_frame_ms = if self.ema_frame_ms == 0.0 {
                ms
            } else {
                self.ema_frame_ms * 0.88 + ms * 0.12
            };
        }

        raw_dt.clamp(0.0005, 0.05)
    }

    /// Applies the strict idle-sleep repaint policy to the egui context.
    pub fn end_frame(&mut self, ctx: &egui::Context, activity: FrameActivity) -> RepaintMode {
        let mode = if activity.needs_high_refresh() {
            ctx.request_repaint();
            RepaintMode::HighRefresh
        } else if activity.media_spinners_active {
            let interval = Duration::from_millis(50); // 20Hz smooth spinner while waiting on network
            ctx.request_repaint_after(interval);
            RepaintMode::LowPowerTick(interval)
        } else if activity.toast_active {
            let interval = Duration::from_millis(250);
            ctx.request_repaint_after(interval);
            RepaintMode::LowPowerTick(interval)
        } else {
            // Strict Idle Sleep: Do NOT schedule any repaint. GPU stays near 0%.
            self.measured_fps = 0.0;
            RepaintMode::IdleSleep
        };

        self.current_mode = mode;
        mode
    }

    pub fn mode(&self) -> RepaintMode {
        self.current_mode
    }

    pub fn fps(&self) -> f32 {
        if self.current_mode == RepaintMode::IdleSleep {
            0.0
        } else {
            self.measured_fps
        }
    }

    pub fn ema_frame_ms(&self) -> f32 {
        self.ema_frame_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_converges_and_stops() {
        let mut s = SpringValue::md3_emphasized(0.0);
        s.set_target(1.0);
        let mut steps = 0;
        while s.step(1.0 / 120.0, false) && steps < 600 {
            steps += 1;
        }
        assert!(!s.is_moving());
        assert!((s.value - 1.0).abs() < 0.002);
    }

    #[test]
    fn idle_activity_reports_sleep() {
        let act = FrameActivity::default();
        assert!(act.is_completely_idle());
        assert!(!act.needs_high_refresh());
    }

    #[test]
    fn view_transition_eases_out_and_sleeps() {
        let mut tr = ViewTransition::settled();
        assert!(!tr.is_active());
        assert_eq!(tr.opacity(), 1.0);
        assert_eq!(tr.slide_up_px(), 0.0);

        tr.restart();
        assert!(tr.is_active());
        assert!(tr.slide_up_px() > 7.0);

        let mut frames = 0;
        while tr.step(1.0 / 60.0, false) && frames < 60 {
            frames += 1;
        }
        assert!(!tr.is_active());
        assert_eq!(tr.opacity(), 1.0);
        assert_eq!(tr.slide_up_px(), 0.0);
    }
}
