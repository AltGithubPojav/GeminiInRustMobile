//! Performance & idle frame-throttling primitives.
//!
//! Ensures `gemini-desktop` runs at full native refresh rate (144Hz+) when
//! streaming responses, animating springs, or illuminating LumaVeil, while
//! dropping to 0 FPS (~0% GPU / <1% CPU) when completely idle.

use std::collections::HashMap;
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

/// Cubic ease-out (`1 - (1 - t)^3`).
#[inline]
pub fn ease_out_cubic(t: f32) -> f32 {
    let c = t.clamp(0.0, 1.0);
    1.0 - (1.0 - c).powi(3)
}

/// Quartic ease-out (`1 - (1 - t)^4`).
#[inline]
pub fn ease_out_quart(t: f32) -> f32 {
    let c = t.clamp(0.0, 1.0);
    1.0 - (1.0 - c).powi(4)
}

/// Quintic ease-out (`1 - (1 - t)^5`) — güçlü frenleme ve yumuşak duruş eğrisi.
#[inline]
pub fn ease_out_quint(t: f32) -> f32 {
    let c = t.clamp(0.0, 1.0);
    1.0 - (1.0 - c).powi(5)
}

/// Sohbet geçişlerinde Aşama 1 çıkış süresi (80 ms hızlı, temiz fade-out).
pub const CHAT_EXIT_DURATION_SECS: f32 = 0.080;
/// Kademeli mesaj girişinde ardışık görünür balonlar arası gecikme (30 ms).
pub const STAGGER_STEP_SECS: f32 = 0.030;
/// Kademeli mesaj girişinde toplam azami gecikme tavanı (150 ms).
pub const STAGGER_MAX_DELAY_SECS: f32 = 0.150;
/// Her bir mesaj balonunun giriş süresi (230 ms ease-out quart).
pub const STAGGER_ITEM_DURATION_SECS: f32 = 0.230;
/// Aşama 2 başladıktan sonra frenlemeli otomatik kaydırmanın devreye giriş gecikmesi (115 ms).
pub const AUTO_SCROLL_STAGE_DELAY_SECS: f32 = 0.115;
/// Frenlemeli otomatik kaydırma süresi (500 ms ease-out quint).
pub const AUTO_SCROLL_DURATION_SECS: f32 = 0.500;

/// Görünüm geçişi tamamlandıktan sonra yapılacak bekleyen hedef sohbet değişimi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingViewSwitch {
    Conversation(String),
    NewChat,
}

/// Modern 3 aşamalı, sıralı sohbet geçiş koreografisi:
/// - **Aşama 1 (`Exiting`):** Önceki sohbet ~80 ms içinde hızla fade-out olur (ana ekrandan
///   geliniyorsa `WelcomeToChatTransition` çalışır).
/// - **Aşama 2 (`StaggeredReveal`):** Yeni sohbetin görünür alandaki (viewport) mesaj balonları
///   30 ms kademeli gecikmeyle (max 150 ms) `+12 px -> 0 px` ve `opacity 0 -> 1` dalgasıyla oturur.
/// - **Aşama 3 (`DeceleratingAutoScroll`):** Aşama 2 başladıktan ~115 ms sonra devreye girer.
/// - Tüm aşamalar bitince `Idle` durumuna dönerek 0 FPS uyku garantisi verir.
#[derive(Debug, Clone)]
pub enum ChoreographyPhase {
    Idle,
    /// Aşama 1: Önceki sohbetin hızlı (~80 ms) çıkışı.
    Exiting {
        elapsed: f32,
        duration: f32,
        pending: PendingViewSwitch,
    },
    /// Aşama 2: Görünür mesajların kademeli dalga girişi (+12 px -> 0 px, opacity 0 -> 1).
    /// `lead_delay > 0` ise (ana ekrandan geçişte) başlık/composer açılırken kısa bir nefes payı bırakır.
    StaggeredReveal {
        elapsed: f32,
        lead_delay: f32,
        max_duration: f32,
    },
    /// Basit görünüm açılışı (ör. Yeni sohbet karşılama ekranı veya yükleme iskeleti).
    SimpleFadeIn {
        elapsed: f32,
        duration: f32,
    },
}

/// 3 aşamalı sohbet geçiş koreografisi durum makinesi.
#[derive(Debug, Clone)]
pub struct ChatTransitionChoreography {
    phase: ChoreographyPhase,
}

impl Default for ChatTransitionChoreography {
    fn default() -> Self {
        Self::settled()
    }
}

impl ChatTransitionChoreography {
    pub fn settled() -> Self {
        Self {
            phase: ChoreographyPhase::Idle,
        }
    }

    /// Sohbet A -> Sohbet B (veya Sohbet -> Yeni Sohbet) geçişi için Aşama 1 hızlı çıkışı başlatır.
    /// `reduce_motion` açıksa çıkışı atlayıp hedefi hemen döner.
    pub fn begin_exit_to(
        &mut self,
        pending: PendingViewSwitch,
        reduce_motion: bool,
    ) -> Option<PendingViewSwitch> {
        if reduce_motion {
            self.phase = ChoreographyPhase::Idle;
            return Some(pending);
        }
        // Zaten çıkış halindeysek süreyi sıfırlamadan yalnızca en son hedefi güncelle (hızlı tıklama koruması)
        if let ChoreographyPhase::Exiting {
            pending: existing, ..
        } = &mut self.phase
        {
            *existing = pending;
            return None;
        }
        self.phase = ChoreographyPhase::Exiting {
            elapsed: 0.0,
            duration: CHAT_EXIT_DURATION_SECS,
            pending,
        };
        None
    }

    /// Aşama 2: Görünür alandaki mesajlar için kademeli dalga girişini (staggered reveal) başlatır.
    pub fn begin_staggered_reveal(&mut self, lead_delay_secs: f32, reduce_motion: bool) {
        if reduce_motion {
            self.phase = ChoreographyPhase::Idle;
            return;
        }
        let lead = lead_delay_secs.max(0.0);
        self.phase = ChoreographyPhase::StaggeredReveal {
            elapsed: 0.0,
            lead_delay: lead,
            max_duration: lead + STAGGER_MAX_DELAY_SECS + STAGGER_ITEM_DURATION_SECS,
        };
    }

    /// Karşılama ekranı veya yükleme iskeleti için yumuşak giriş başlatır.
    pub fn begin_simple_fade_in(&mut self, duration_secs: f32, reduce_motion: bool) {
        if reduce_motion {
            self.phase = ChoreographyPhase::Idle;
            return;
        }
        self.phase = ChoreographyPhase::SimpleFadeIn {
            elapsed: 0.0,
            duration: duration_secs.clamp(0.12, 0.35),
        };
    }

    pub fn cancel(&mut self) {
        self.phase = ChoreographyPhase::Idle;
    }

    /// Koreografiyi `dt` saniye ilerletir.
    /// Dönüş: `(still_animating, completed_exit_switch)`.
    pub fn step(&mut self, dt: f32, reduce_motion: bool) -> (bool, Option<PendingViewSwitch>) {
        let clamped_dt = dt.clamp(0.0005, 0.05);
        match &mut self.phase {
            ChoreographyPhase::Idle => (false, None),
            ChoreographyPhase::Exiting {
                elapsed,
                duration,
                ..
            } => {
                if reduce_motion {
                    let old = std::mem::replace(&mut self.phase, ChoreographyPhase::Idle);
                    if let ChoreographyPhase::Exiting { pending, .. } = old {
                        return (false, Some(pending));
                    }
                    return (false, None);
                }
                *elapsed = (*elapsed + clamped_dt).min(*duration);
                if *elapsed >= *duration {
                    let old = std::mem::replace(&mut self.phase, ChoreographyPhase::Idle);
                    if let ChoreographyPhase::Exiting { pending, .. } = old {
                        return (true, Some(pending));
                    }
                    (false, None)
                } else {
                    (true, None)
                }
            }
            ChoreographyPhase::StaggeredReveal {
                elapsed,
                max_duration,
                ..
            } => {
                if reduce_motion {
                    self.phase = ChoreographyPhase::Idle;
                    return (false, None);
                }
                *elapsed = (*elapsed + clamped_dt).min(*max_duration);
                if *elapsed >= *max_duration {
                    self.phase = ChoreographyPhase::Idle;
                    (false, None)
                } else {
                    (true, None)
                }
            }
            ChoreographyPhase::SimpleFadeIn { elapsed, duration } => {
                if reduce_motion {
                    self.phase = ChoreographyPhase::Idle;
                    return (false, None);
                }
                *elapsed = (*elapsed + clamped_dt).min(*duration);
                if *elapsed >= *duration {
                    self.phase = ChoreographyPhase::Idle;
                    (false, None)
                } else {
                    (true, None)
                }
            }
        }
    }

    pub fn is_active(&self) -> bool {
        !matches!(self.phase, ChoreographyPhase::Idle)
    }

    pub fn is_exiting(&self) -> bool {
        matches!(self.phase, ChoreographyPhase::Exiting { .. })
    }

    pub fn is_staggering(&self) -> bool {
        matches!(self.phase, ChoreographyPhase::StaggeredReveal { .. })
    }

    /// Aşama 1 (`Exiting`) veya `SimpleFadeIn` için genel kap opaklığı (`0.0..=1.0`).
    /// `StaggeredReveal` sırasında kap opaklığı `1.0` kalır; her görünür balon kendi dalga opaklığını alır.
    pub fn container_opacity(&self) -> f32 {
        match self.phase {
            ChoreographyPhase::Idle | ChoreographyPhase::StaggeredReveal { .. } => 1.0,
            ChoreographyPhase::Exiting {
                elapsed, duration, ..
            } => {
                let t = if duration > 0.0 {
                    (elapsed / duration).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                // 80 ms hızlı, temiz fade-out (`1.0 -> 0.0`)
                (1.0 - t).powi(2)
            }
            ChoreographyPhase::SimpleFadeIn { elapsed, duration } => {
                let t = if duration > 0.0 {
                    (elapsed / duration).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                (0.04 + 0.96 * ease_out_cubic(t)).clamp(0.0, 1.0)
            }
        }
    }

    /// `SimpleFadeIn` için hafif yukarı kayma ofseti (piksel yuvarlanmış).
    pub fn simple_slide_y_px(&self) -> f32 {
        match self.phase {
            ChoreographyPhase::SimpleFadeIn { elapsed, duration } if duration > 0.0 => {
                let t = (elapsed / duration).clamp(0.0, 1.0);
                ((1.0 - ease_out_cubic(t)) * 10.0).round()
            }
            _ => 0.0,
        }
    }

    /// Aşama 2 sırasında görünür alandaki `visible_idx`. mesaj balonu için `(opacity, offset_y_px)`.
    /// Piksel keskinliği için `offset_y_px` tam piksele yuvarlanır; asla font ölçekleme yapılmaz.
    pub fn message_stagger_state(&self, visible_idx: usize) -> (f32, f32) {
        match self.phase {
            ChoreographyPhase::StaggeredReveal {
                elapsed,
                lead_delay,
                ..
            } => {
                let wave_elapsed = (elapsed - lead_delay).max(0.0);
                let item_delay = (visible_idx as f32 * STAGGER_STEP_SECS).min(STAGGER_MAX_DELAY_SECS);
                if wave_elapsed <= item_delay {
                    return (0.0, 12.0);
                }
                let u = ((wave_elapsed - item_delay) / STAGGER_ITEM_DURATION_SECS).clamp(0.0, 1.0);
                let eased = ease_out_quart(u);
                let opacity = eased.clamp(0.0, 1.0);
                let offset_y = ((1.0 - eased) * 12.0).round();
                (opacity, offset_y)
            }
            _ => (1.0, 0.0),
        }
    }
}

/// Üst çubuktaki sohbet başlığı için yumuşak cross-fade + mikro dikey kayma (`+6 px -> 0 px`).
/// Tamamlanınca 0 FPS uykuya geçer.
#[derive(Debug, Clone, Default)]
pub struct HeaderTitleTransition {
    current: String,
    outgoing: Option<String>,
    elapsed: f32,
    duration: f32,
    active: bool,
}

impl HeaderTitleTransition {
    pub fn new() -> Self {
        Self {
            current: String::new(),
            outgoing: None,
            elapsed: 0.20,
            duration: 0.20,
            active: false,
        }
    }

    pub fn update_title(&mut self, next_title: &str, reduce_motion: bool) {
        if self.current == next_title {
            return;
        }
        if self.current.is_empty() || reduce_motion {
            self.current = next_title.to_owned();
            self.outgoing = None;
            self.elapsed = self.duration;
            self.active = false;
            return;
        }
        self.outgoing = Some(std::mem::replace(&mut self.current, next_title.to_owned()));
        self.elapsed = 0.0;
        self.duration = 0.20;
        self.active = true;
    }

    pub fn step(&mut self, dt: f32, reduce_motion: bool) -> bool {
        if !self.active {
            return false;
        }
        if reduce_motion {
            self.outgoing = None;
            self.elapsed = self.duration;
            self.active = false;
            return false;
        }
        self.elapsed = (self.elapsed + dt.clamp(0.0005, 0.05)).min(self.duration);
        if self.elapsed >= self.duration {
            self.outgoing = None;
            self.active = false;
        }
        self.active
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Çıkan eski başlığın `(metin, opaklık, dikey_ofset_px)` durumu (~80 ms içinde hızlı fade-out).
    pub fn outgoing_state(&self) -> Option<(&str, f32, f32)> {
        if !self.active {
            return None;
        }
        let text = self.outgoing.as_deref()?;
        let u = (self.elapsed / CHAT_EXIT_DURATION_SECS).clamp(0.0, 1.0);
        if u >= 1.0 {
            return None;
        }
        let alpha = (1.0 - u).powi(2);
        let dy = -(ease_out_cubic(u) * 4.0).round();
        Some((text, alpha, dy))
    }

    /// Giren yeni başlığın `(opaklık, dikey_ofset_px)` durumu (`+6 px -> 0 px` ease-out cubic).
    pub fn incoming_state(&self) -> (f32, f32) {
        if !self.active {
            return (1.0, 0.0);
        }
        let start_delay = 0.035;
        let span = (self.duration - start_delay).max(0.05);
        let u = ((self.elapsed - start_delay) / span).clamp(0.0, 1.0);
        let eased = ease_out_cubic(u);
        let dy = ((1.0 - eased) * 6.0).round();
        (eased, dy)
    }
}

/// Aşama 3: Sıralı ve sona yaklaşırken güçlü frenleyerek yavaşlayan (`ease_out_quint`)
/// otomatik alt kaydırma denetleyicisi.
/// - Uzun sohbetlerde başlangıç noktasını görünmez biçimde hedefin makul mesafe yukarısına
///   (`start_y = (target_bottom - (viewport_h * 0.75).clamp(240.0, 520.0)).max(0.0)`) alır.
/// - Aşama 2 başladıktan ~115 ms sonra devreye girip ~500 ms boyunca frenleyerek süzülür.
/// - Kullanıcı tekerlek/sürükleme/dokunma müdahalesi yaptığı an iptal edilir.
/// - Hedefe `< 0.5 px` kalınca veya `t >= 1.0` olunca tam piksele sabitlenip 0 FPS uykuya geçer.
#[derive(Debug, Clone)]
pub enum AutoScrollPhase {
    Idle,
    /// İlk karede gerçek `content_size` ve `viewport_height` ölçümünü bekler.
    Armed {
        delay_remaining: f32,
        duration: f32,
    },
    /// `start_y` konumunda Aşama 2'nin başlamasını bekler (~115 ms sıralı gecikme).
    WaitingDelay {
        start_y: f32,
        target_y: f32,
        delay_remaining: f32,
        duration: f32,
    },
    /// `start_y -> target_y` aralığında `ease_out_quint` ile frenleyerek süzülür.
    Gliding {
        start_y: f32,
        target_y: f32,
        elapsed: f32,
        duration: f32,
        current_y: f32,
    },
}

#[derive(Debug, Clone)]
pub struct DeceleratingAutoScroll {
    phase: AutoScrollPhase,
    /// Son komuta edilen kaydırma konumu (kullanıcının scrollbar sürüklemesini algılamak için).
    last_commanded_y: Option<f32>,
}

impl Default for DeceleratingAutoScroll {
    fn default() -> Self {
        Self::idle()
    }
}

impl DeceleratingAutoScroll {
    pub fn idle() -> Self {
        Self {
            phase: AutoScrollPhase::Idle,
            last_commanded_y: None,
        }
    }

    /// Yeni sohbet açıldığında (veya geçmiş yüklendiğinde) Aşama 3 frenlemeli kaydırmayı hazırlar.
    /// `delay_secs`: Aşama 2 başlangıcına eklenen sıralı bekleme süresi (tipik ~115 ms + varsa lead_delay).
    pub fn arm(&mut self, delay_secs: f32, reduce_motion: bool) {
        self.last_commanded_y = None;
        if reduce_motion {
            self.phase = AutoScrollPhase::Idle;
            return;
        }
        self.phase = AutoScrollPhase::Armed {
            delay_remaining: delay_secs.max(0.0),
            duration: AUTO_SCROLL_DURATION_SECS,
        };
    }

    /// Kullanıcı tekerlek/sürükleme/dokunma ile müdahale ettiğinde kaydırmayı anında iptal eder.
    pub fn cancel(&mut self) {
        self.phase = AutoScrollPhase::Idle;
        self.last_commanded_y = None;
    }

    pub fn is_active(&self) -> bool {
        !matches!(self.phase, AutoScrollPhase::Idle)
    }

    pub fn is_armed(&self) -> bool {
        matches!(self.phase, AutoScrollPhase::Armed { .. })
    }

    /// Ölçülen gerçek içerik ve görünüm yüksekliğiyle başlangıç `start_y` konumunu hesaplar.
    /// Uzun sohbetlerde en fazla `min(viewport_h * 0.75, 520 px)` mesafeden başlar;
    /// kısa sohbetlerde mevcut konumdan başlar, taşma yoksa hemen uyur.
    pub fn initialize_from_layout(
        &mut self,
        current_scroll_y: f32,
        content_height: f32,
        viewport_height: f32,
    ) -> Option<f32> {
        let AutoScrollPhase::Armed {
            delay_remaining,
            duration,
        } = self.phase
        else {
            return None;
        };

        let target_bottom = (content_height - viewport_height).max(0.0).round();
        if target_bottom <= 1.0 {
            self.cancel();
            return None;
        }

        let max_glide_dist = (viewport_height * 0.75).clamp(240.0, 520.0);
        let ideal_start = (target_bottom - max_glide_dist).max(0.0).round();
        // Kısa sohbette `target_bottom <= max_glide_dist` olduğundan `ideal_start == 0.0` olur;
        // eğer mevcut kaydırma zaten `ideal_start` ile `target_bottom` arasındaysa geri sıçramaz.
        let start_y = if current_scroll_y > ideal_start && current_scroll_y < target_bottom {
            current_scroll_y.round()
        } else {
            ideal_start
        };

        if (target_bottom - start_y).abs() < 0.5 {
            self.cancel();
            return Some(target_bottom);
        }

        self.phase = AutoScrollPhase::WaitingDelay {
            start_y,
            target_y: target_bottom,
            delay_remaining,
            duration,
        };
        self.last_commanded_y = Some(start_y);
        Some(start_y)
    }

    /// Aktif kaydırma sırasında dinamik içerik (ör. görsel) yüklenirse hedef alt noktayı günceller.
    pub fn sync_target_bottom(&mut self, content_height: f32, viewport_height: f32) {
        let target_bottom = (content_height - viewport_height).max(0.0).round();
        match &mut self.phase {
            AutoScrollPhase::WaitingDelay { target_y, .. }
            | AutoScrollPhase::Gliding { target_y, .. }
                if target_bottom > *target_y =>
            {
                *target_y = target_bottom;
            }
            _ => {}
        }
    }

    /// Animasyonu `dt` saniye ilerletir.
    /// Dönüş: `(still_animating, snapped_final_y)` — tamamlandığında son tam piksel hedefini döner.
    pub fn step(&mut self, dt: f32, reduce_motion: bool) -> (bool, Option<f32>) {
        if reduce_motion {
            let final_y = match self.phase {
                AutoScrollPhase::WaitingDelay { target_y, .. }
                | AutoScrollPhase::Gliding { target_y, .. } => Some(target_y.round()),
                _ => None,
            };
            self.cancel();
            return (false, final_y);
        }

        let clamped_dt = dt.clamp(0.0005, 0.05);
        match &mut self.phase {
            AutoScrollPhase::Idle => (false, None),
            AutoScrollPhase::Armed { .. } => (true, None),
            AutoScrollPhase::WaitingDelay {
                start_y,
                target_y,
                delay_remaining,
                duration,
            } => {
                *delay_remaining -= clamped_dt;
                if *delay_remaining <= 0.0 {
                    let overflow_dt = (-*delay_remaining).min(*duration);
                    let s = *start_y;
                    let t = *target_y;
                    let dur = *duration;
                    let progress = if dur > 0.0 {
                        (overflow_dt / dur).clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    let next_y = s + (t - s) * ease_out_quint(progress);
                    self.phase = AutoScrollPhase::Gliding {
                        start_y: s,
                        target_y: t,
                        elapsed: overflow_dt,
                        duration: dur,
                        current_y: next_y,
                    };
                    self.last_commanded_y = Some(next_y);
                }
                (true, None)
            }
            AutoScrollPhase::Gliding {
                start_y,
                target_y,
                elapsed,
                duration,
                current_y,
            } => {
                *elapsed = (*elapsed + clamped_dt).min(*duration);
                let progress = if *duration > 0.0 {
                    (*elapsed / *duration).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                // Güçlü frenleme eğrisi (`ease_out_quint`): başta akıcı, sona yaklaşırken belirgin yavaşlama
                let eased = ease_out_quint(progress);
                let next_y = *start_y + (*target_y - *start_y) * eased;
                *current_y = next_y;
                self.last_commanded_y = Some(next_y);

                if progress >= 1.0 || (*target_y - next_y).abs() < 0.5 {
                    let snapped = target_y.round();
                    self.phase = AutoScrollPhase::Idle;
                    self.last_commanded_y = Some(snapped);
                    (false, Some(snapped))
                } else {
                    (true, None)
                }
            }
        }
    }

    /// Bu karede `ScrollArea::vertical_scroll_offset` içine uygulanması gereken dikey konum.
    pub fn active_offset_y(&self) -> Option<f32> {
        match self.phase {
            AutoScrollPhase::WaitingDelay { start_y, .. } => Some(start_y),
            AutoScrollPhase::Gliding { current_y, .. } => Some(current_y),
            _ => None,
        }
    }

    /// Son karedeki `ScrollArea` ofseti komuta edilen değerden dışarı saptıysa (scrollbar sürükleme)
    /// kullanıcı müdahalesi olarak algılar.
    pub fn check_external_override(&mut self, observed_scroll_y: f32) -> bool {
        if let Some(cmd_y) = self.last_commanded_y {
            if self.is_active() && !self.is_armed() && (observed_scroll_y - cmd_y).abs() > 3.5 {
                self.cancel();
                return true;
            }
        }
        false
    }
}

/// "Nereden başlayalım?" karşılama ekranından (ilk mesajla veya sol menüden mevcut sohbete
/// tıklayarak) aktif sohbet görünümüne pürüzsüz (~280 ms `ease_out_quint`) geçiş denetleyicisi:
/// - Karşılama başlığı hafifçe yukarı süzülerek (`-10 px`) fade-out olur
/// - Arka plandaki `WelcomeGlow` yumuşakça söner
/// - Yazma kutusu (composer) Luma Veil efektiyle birlikte ekran ortasından alt konuma kayar
/// - Tamamlanınca tamamen durur (0 FPS idle-sleep).
#[derive(Debug, Clone)]
pub struct WelcomeToChatTransition {
    elapsed: f32,
    duration: f32,
    active: bool,
    start_composer_top_y: f32,
    start_heading_center_y: f32,
}

impl Default for WelcomeToChatTransition {
    fn default() -> Self {
        Self::settled()
    }
}

impl WelcomeToChatTransition {
    pub fn settled() -> Self {
        Self {
            elapsed: 0.28,
            duration: 0.28,
            active: false,
            start_composer_top_y: 0.0,
            start_heading_center_y: 0.0,
        }
    }

    pub fn start(
        &mut self,
        composer_top_y: f32,
        heading_center_y: f32,
        reduce_motion: bool,
    ) {
        if reduce_motion {
            self.cancel();
            return;
        }
        self.elapsed = 0.0;
        self.duration = 0.28;
        self.active = true;
        self.start_composer_top_y = composer_top_y;
        self.start_heading_center_y = heading_center_y;
    }

    pub fn cancel(&mut self) {
        self.elapsed = self.duration;
        self.active = false;
    }

    pub fn step(&mut self, dt: f32, reduce_motion: bool) -> bool {
        if !self.active {
            return false;
        }
        if reduce_motion {
            self.cancel();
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

    fn normalized_t(&self) -> f32 {
        if !self.active || self.duration <= 0.0 {
            return 1.0;
        }
        (self.elapsed / self.duration).clamp(0.0, 1.0)
    }

    /// Güçlü `ease_out_quint` (`1 - (1 - t)^5`) — ortadan alta pürüzsüz ve yumuşak frenlemeli kayış.
    pub fn eased(&self) -> f32 {
        ease_out_quint(self.normalized_t())
    }

    /// Karşılama başlığının ilk ~155 ms içinde yumuşak fade-out opaklığı (`1.0 -> 0.0`).
    pub fn heading_opacity(&self) -> f32 {
        if !self.active {
            return 0.0;
        }
        let u = (self.normalized_t() / 0.55).clamp(0.0, 1.0);
        (1.0 - u).powi(2)
    }

    /// Karşılama başlığının çözünürken yukarı doğru süzüldüğü piksel keskinliğinde Y konumu (`-10 px`).
    pub fn heading_y(&self) -> f32 {
        let u = (self.normalized_t() / 0.65).clamp(0.0, 1.0);
        let lift = (ease_out_cubic(u) * 10.0).round();
        self.start_heading_center_y - lift
    }

    /// Yazma kutusunun ekran ortasından alt rıhtıma pürüzsüz kayan üst Y konumu.
    pub fn composer_top_y(&self, final_top_y: f32) -> f32 {
        if !self.active {
            return final_top_y;
        }
        let e = self.eased();
        self.start_composer_top_y + (final_top_y - self.start_composer_top_y) * e
    }
}

/// Canlı stream sırasında tamamlanıp serbest bırakılan bir cümle/satır bloğunun
/// geliş zamanı (`Instant`) ve render edilen karakter aralığı (`[start_char, end_char)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamFadeSpan {
    pub start_char: usize,
    pub end_char: usize,
    pub arrived_at: Instant,
}

/// Cümle cümle yumuşak fade-in süresi (400 ms `ease_out_cubic`, 360–440 ms aralığında).
pub const STREAM_FADE_DURATION_SECS: f32 = 0.400;
/// Noktalama gelmeyen çok uzun tek cümlelerde kelime sınırından güvenlik boşaltma eşiği.
pub const STREAM_SENTENCE_SAFETY_CHARS: usize = 120;
/// Akış cümle ortasında duraksarsa kelime sınırından güvenlik boşaltma süresi (~400 ms).
pub const STREAM_SENTENCE_STALL_SECS: f32 = 0.400;

/// Aktif Gemini yanıt akışında metni gerçek **cümle / satır sınırlarına** göre gruplayıp
/// her tamamlanan cümleyi tek bir pürüzsüz blok halinde (~400 ms `ease_out_cubic`,
/// `alpha: 0.0 -> 1.0`) sisin içinden çıkarır gibi ortaya getiren fade-in tamponu:
/// - Henüz bitmemiş son cümle parçası `[released_chars..total_chars)` `LayoutJob` içinde
///   tam font metrikleriyle ama `alpha = 0.0` (saydam) tutulur -> **sıfır layout sıçraması / titreme**.
/// - Cümle tamamlandığında (`. `, `! `, `? `, `… `, `\n`), ~120 karaktere ulaştığında, ~400 ms
///   duraksadığında veya akış bittiğinde cümle tek parça halinde `0.0 -> 1.0` süzülür.
/// - Eski/tamamlanmış mesajlarda tamamen boştur (0 maliyet); akış bitip son cümlenin
///   fade-in'i tamamlandığı an kesin olarak **0 FPS `IdleSleep`** moduna döner.
#[derive(Debug, Clone)]
pub struct StreamFadeBuffer {
    spans: Vec<StreamFadeSpan>,
    total_chars: usize,
    released_chars: usize,
    pending_since: Option<Instant>,
    duration_secs: f32,
}

impl Default for StreamFadeBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamFadeBuffer {
    pub fn new() -> Self {
        Self {
            spans: Vec::new(),
            total_chars: 0,
            released_chars: 0,
            pending_since: None,
            duration_secs: STREAM_FADE_DURATION_SECS,
        }
    }

    pub fn is_active(&self) -> bool {
        !self.spans.is_empty() || self.released_chars < self.total_chars
    }

    /// Eski veya geçmişten yüklenen tamamlanmış mesajlarda tüm metni anında %100 görünür
    /// işaretler (sıfır animasyon, sıfır bölünme, 0 FPS).
    pub fn mark_all_settled(&mut self, count: usize) {
        self.spans.clear();
        self.total_chars = count;
        self.released_chars = count;
        self.pending_since = None;
    }

    /// Durdurma, hata veya `reduce_motion` durumunda bekleyen kuyruğu da anında görünür
    /// kılarak tamponu temizler (hiçbir metin `alpha = 0.0` olarak görünmez kalmaz).
    pub fn clear_and_settle(&mut self) {
        self.spans.clear();
        self.released_chars = self.total_chars;
        self.pending_since = None;
    }

    /// Canlı akıştan gelen güncel render metnini alır; tamamlanan cümle/satır sınırlarını
    /// (veya 120 karakter / 400 ms güvenlik eşiğini) tek parça cümle bloğu olarak serbest bırakır.
    pub fn ingest_rendered_text(
        &mut self,
        rendered_text: &str,
        now: Instant,
        speed_multiplier: f32,
        reduce_motion: bool,
    ) {
        self.duration_secs =
            (STREAM_FADE_DURATION_SECS / speed_multiplier.clamp(0.85, 1.15)).clamp(0.360, 0.440);

        let chars: Vec<char> = rendered_text.chars().collect();
        let new_total = chars.len();

        if reduce_motion {
            self.mark_all_settled(new_total);
            return;
        }

        // Markdown kapanışı (`**...**` vb.) nedeniyle render karakter sayısı hafifçe kısalırsa
        // tüm indeksleri güvenle kırp.
        if new_total < self.total_chars {
            for sp in &mut self.spans {
                sp.start_char = sp.start_char.min(new_total);
                sp.end_char = sp.end_char.min(new_total);
            }
            self.spans.retain(|sp| sp.start_char < sp.end_char);
            self.released_chars = self.released_chars.min(new_total);
            self.total_chars = new_total;
            if self.released_chars >= self.total_chars {
                self.pending_since = None;
            }
        } else if new_total > self.total_chars {
            if self.released_chars == self.total_chars {
                self.pending_since = Some(now);
            }
            self.total_chars = new_total;
        }

        if self.released_chars >= self.total_chars {
            self.pending_since = None;
            return;
        }
        if self.pending_since.is_none() {
            self.pending_since = Some(now);
        }

        self.try_release_ready_sentences(&chars, now);
    }

    /// Her karede zamanlayıcıyı ilerletir:
    /// - Akış devam ederken cümle ortasında `>= 400 ms` beklendiyse kelime sınırından boşaltır.
    /// - Akış bittiyse kalan son parçayı hemen serbest bırakır.
    /// - Süresi dolmuş fade aralıklarını temizler; tüm cümleler %100 opak olunca `false` döner (0 FPS).
    pub fn tick(
        &mut self,
        rendered_text: &str,
        now: Instant,
        is_streaming: bool,
        reduce_motion: bool,
    ) -> bool {
        if reduce_motion {
            self.clear_and_settle();
            return false;
        }

        if self.released_chars < self.total_chars {
            if !is_streaming {
                self.release_up_to(self.total_chars, now);
            } else if let Some(since) = self.pending_since {
                if now.saturating_duration_since(since).as_secs_f32() >= STREAM_SENTENCE_STALL_SECS
                {
                    let chars: Vec<char> = rendered_text.chars().collect();
                    let limit = self.total_chars.min(chars.len());
                    if limit > self.released_chars {
                        let flush_end = find_word_flush_end(&chars, self.released_chars, limit);
                        self.release_up_to(flush_end, now);
                    } else {
                        self.release_up_to(self.total_chars, now);
                    }
                }
            }
        }

        let dur = self.duration_secs;
        self.spans.retain(|sp| {
            now.saturating_duration_since(sp.arrived_at).as_secs_f32() < dur
        });

        self.is_active()
    }

    /// Akış tamamlandığında henüz noktalama gelmemiş son kuyruk parçasını son fade-in cümlesi
    /// olarak serbest bırakır.
    pub fn flush_remaining(&mut self, now: Instant, reduce_motion: bool) {
        if reduce_motion {
            self.clear_and_settle();
            return;
        }
        if self.released_chars < self.total_chars {
            self.release_up_to(self.total_chars, now);
        }
        self.pending_since = None;
    }

    fn try_release_ready_sentences(&mut self, chars: &[char], now: Instant) {
        let limit = self.total_chars.min(chars.len());
        if self.released_chars >= limit {
            return;
        }

        // 1. Öncelik: Tamamlanmış cümle / paragraf / liste / kod satırı sınırına kadar serbest bırak
        if let Some(boundary_end) = find_sentence_release_end(chars, self.released_chars, limit) {
            self.release_up_to(boundary_end, now);
        }

        // 2. Güvenlik: Hâlâ >= 120 karakter noktalama olmadan biriktiyse kelime sınırından boşalt
        let pending_len = limit.saturating_sub(self.released_chars);
        if pending_len >= STREAM_SENTENCE_SAFETY_CHARS {
            let flush_end = find_word_flush_end(chars, self.released_chars, limit);
            if flush_end > self.released_chars {
                self.release_up_to(flush_end, now);
            }
        }

        // 3. Güvenlik: Akış duraksadıysa (~400 ms) beklemeden kelime sınırından boşalt
        if self.released_chars < limit {
            if let Some(since) = self.pending_since {
                if now.saturating_duration_since(since).as_secs_f32() >= STREAM_SENTENCE_STALL_SECS
                {
                    let flush_end = find_word_flush_end(chars, self.released_chars, limit);
                    if flush_end > self.released_chars {
                        self.release_up_to(flush_end, now);
                    }
                }
            }
        }
    }

    fn release_up_to(&mut self, end_char: usize, now: Instant) {
        let clamped_end = end_char.min(self.total_chars);
        if clamped_end <= self.released_chars {
            return;
        }
        let start = self.released_chars;
        self.released_chars = clamped_end;
        self.pending_since = if self.released_chars < self.total_chars {
            Some(now)
        } else {
            None
        };

        // Yalnızca aynı milisaniyede (< 4 ms) ardışık serbest bırakılan aralıkları birleştir;
        // ayrı zamanlarda biten cümleler kendi bağımsız ~400 ms fade dalgasına sahip olur.
        if let Some(last) = self.spans.last_mut() {
            if last.end_char == start
                && now.saturating_duration_since(last.arrived_at) <= Duration::from_millis(4)
            {
                last.end_char = clamped_end;
                return;
            }
        }

        self.spans.push(StreamFadeSpan {
            start_char: start,
            end_char: clamped_end,
            arrived_at: now,
        });

        if self.spans.len() > 192 {
            let dur = self.duration_secs;
            self.spans.retain(|sp| {
                now.saturating_duration_since(sp.arrived_at).as_secs_f32() < dur
            });
            if self.spans.len() > 192 {
                let overflow = self.spans.len() - 192;
                self.spans.drain(0..overflow);
            }
        }
    }

    /// Tamponda %100 yerleşmemiş en küçük karakter indeksi (aktif fade aralığı veya bekleyen kuyruk).
    pub fn first_non_settled_char(&self) -> Option<usize> {
        if !self.is_active() {
            return None;
        }
        let from_span = self.spans.first().map(|s| s.start_char);
        let from_pending = (self.released_chars < self.total_chars).then_some(self.released_chars);
        match (from_span, from_pending) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Verilen karakter konumundaki anlık opaklığı (`0.0..=1.0`, `ease_out_cubic`) döndürür.
    /// Henüz cümle tamamlanmamış bekleyen kuyruk `[released_chars..total_chars)` tam yerini
    /// koruyarak `0.0` (saydam) döner -> sıfır layout sıçraması.
    pub fn alpha_at(&self, char_idx: usize, now: Instant) -> f32 {
        if !self.is_active() {
            return 1.0;
        }
        if char_idx >= self.released_chars && char_idx < self.total_chars {
            return 0.0;
        }
        for sp in &self.spans {
            if char_idx >= sp.start_char && char_idx < sp.end_char {
                let elapsed = now.saturating_duration_since(sp.arrived_at).as_secs_f32();
                let t = (elapsed / self.duration_secs).clamp(0.0, 1.0);
                return ease_out_cubic(t);
            }
        }
        1.0
    }

    /// `[global_start, global_start + len)` aralığındaki bir metin parçasını yalnızca gerçek
    /// cümle fade-in / bekleyen kuyruk sınırlarında `(local_start, local_end, alpha)` dilimlerine
    /// böler. Yerleşmiş ön metin tek dilimde (`alpha = 1.0`) döner.
    pub fn slice_alpha_runs(
        &self,
        global_start: usize,
        len: usize,
        now: Instant,
    ) -> Vec<(usize, usize, f32)> {
        if len == 0 {
            return Vec::new();
        }
        let global_end = global_start.saturating_add(len);
        let Some(first_active) = self.first_non_settled_char() else {
            return vec![(0, len, 1.0)];
        };
        if global_end <= first_active {
            return vec![(0, len, 1.0)];
        }

        let mut runs: Vec<(usize, usize, f32)> = Vec::with_capacity(4);
        let mut cursor = global_start;

        for sp in &self.spans {
            if sp.end_char <= cursor {
                continue;
            }
            if sp.start_char >= global_end {
                break;
            }
            if sp.start_char > cursor {
                let seg_end = sp.start_char.min(global_end).min(self.released_chars);
                if seg_end > cursor {
                    push_merged_alpha_run(
                        &mut runs,
                        cursor - global_start,
                        seg_end - global_start,
                        1.0,
                    );
                    cursor = seg_end;
                }
            }
            let ov_start = cursor.max(sp.start_char);
            let ov_end = global_end.min(sp.end_char);
            if ov_end > ov_start {
                let elapsed = now.saturating_duration_since(sp.arrived_at).as_secs_f32();
                let alpha = ease_out_cubic((elapsed / self.duration_secs).clamp(0.0, 1.0));
                push_merged_alpha_run(
                    &mut runs,
                    ov_start - global_start,
                    ov_end - global_start,
                    alpha,
                );
                cursor = ov_end;
            }
        }

        // Yerleşmiş ama son span'ın ötesinde kalan aralık (`cursor < released_chars`)
        if cursor < global_end && cursor < self.released_chars {
            let settled_end = global_end.min(self.released_chars);
            push_merged_alpha_run(
                &mut runs,
                cursor - global_start,
                settled_end - global_start,
                1.0,
            );
            cursor = settled_end;
        }

        // Henüz cümle tamamlanmamış bekleyen kuyruk (`[released_chars..total_chars)` -> alpha = 0.0)
        if cursor < global_end && cursor < self.total_chars {
            let pending_end = global_end.min(self.total_chars);
            push_merged_alpha_run(
                &mut runs,
                cursor - global_start,
                pending_end - global_start,
                0.0,
            );
            cursor = pending_end;
        }

        if cursor < global_end {
            push_merged_alpha_run(&mut runs, cursor - global_start, len, 1.0);
        }

        runs
    }
}

/// `from..limit` aralığında tamamlanmış son cümle veya satır/blok sınırının bitiş indeksini bulur.
/// Ondalık sayıları (`3.14`), alan adlarını (`gemini.google.com`), üç noktayı (`...`) ve
/// satır başı numaralı madde öneklerini (`1. `) yanlışlıkla bölmez.
fn find_sentence_release_end(chars: &[char], from: usize, limit: usize) -> Option<usize> {
    let end = limit.min(chars.len());
    let mut best: Option<usize> = None;
    let mut i = from;

    while i < end {
        let ch = chars[i];
        if ch == '\n' {
            best = Some(i + 1);
            i += 1;
            continue;
        }

        if matches!(ch, '.' | '!' | '?' | '…') {
            // `...` üç noktanın yalnızca son noktasında kontrol et
            if ch == '.' && i + 1 < end && chars[i + 1] == '.' {
                i += 1;
                continue;
            }
            // Ondalık sayı / sürüm (`3.14`, `v1.0`) koruması
            if ch == '.'
                && i > 0
                && chars[i - 1].is_ascii_digit()
                && i + 1 < end
                && chars[i + 1].is_ascii_digit()
            {
                i += 1;
                continue;
            }
            // Satır başı numaralı önek (`1. `, `12. `) koruması
            if ch == '.' && is_line_start_number_prefix(chars, i) {
                i += 1;
                continue;
            }

            // Opsiyonel kapanış tırnak/parantezleri tüket (`"Harika!" `, `(tamam). `)
            let mut j = i + 1;
            while j < end && matches!(chars[j], '"' | '\'' | ')' | ']' | '”' | '’' | '»') {
                j += 1;
            }

            // Cümle sonu kesinleşmesi için hemen ardından boşluk veya satır sonu gelmeli
            if j < end && matches!(chars[j], ' ' | '\t' | '\n') {
                best = Some(j + 1);
                i = j + 1;
                continue;
            }
        }

        i += 1;
    }

    best
}

fn is_line_start_number_prefix(chars: &[char], dot_idx: usize) -> bool {
    if dot_idx == 0 {
        return false;
    }
    let mut k = dot_idx;
    let mut digits = 0usize;
    while k > 0 && chars[k - 1].is_ascii_digit() {
        k -= 1;
        digits += 1;
    }
    if digits == 0 || digits > 3 {
        return false;
    }
    k == 0 || chars[k - 1] == '\n'
}

/// 120 karakter veya 400 ms güvenlik boşaltmasında kelimeyi ortadan kesmemek için
/// mümkünse son boşluk/satır sonu sınırını seçer; boşluk yoksa tüm bekleyen aralığı bırakır.
fn find_word_flush_end(chars: &[char], from: usize, limit: usize) -> usize {
    let end = limit.min(chars.len());
    if end <= from {
        return end;
    }
    for i in (from..end).rev() {
        if matches!(chars[i], ' ' | '\t' | '\n') && i >= from + 4 {
            return i + 1;
        }
    }
    end
}

fn push_merged_alpha_run(runs: &mut Vec<(usize, usize, f32)>, start: usize, end: usize, alpha: f32) {
    if end <= start {
        return;
    }
    if let Some(last) = runs.last_mut() {
        if last.1 == start && (last.2 - alpha).abs() < 0.015 {
            last.1 = end;
            return;
        }
    }
    runs.push((start, end, alpha));
}

/// Mesaj balonu yay fiziğinde tek bir balonun maksimum dikey sapma sınırı (`±14 px`).
pub const BUBBLE_SPRING_MAX_OFFSET_PX: f32 = 14.0;
/// Ardışık mesaj balonları arasında garanti edilen en küçük görsel boşluk (`>= 6 px`, asla negatif olmaz).
pub const BUBBLE_MIN_VISUAL_GAP_PX: f32 = 6.0;
/// Yay durma eşiği (konum < 0.12 px ve hız < 0.5 px/sn olunca tam 0.0'a sabitlenip 0 FPS uyur).
pub const BUBBLE_SETTLE_OFFSET_EPS: f32 = 0.12;
pub const BUBBLE_SETTLE_VEL_EPS: f32 = 0.50;

#[derive(Debug, Clone)]
struct BubbleSpring {
    offset_y: f32,
    velocity_y: f32,
    stiffness: f32,
    damping: f32,
    /// Yeni mesaj düşüşünde hedefi ~3–5 px geçebilmesi için geçici olarak üst sınır genişler,
    /// ardından standart `±14 px` sıkı sınırına oturur.
    max_abs_offset: f32,
}

impl BubbleSpring {
    fn scroll_default() -> Self {
        // Underdamped Apple iOS yay karakteri (ζ ≈ 0.66): tatlı esneme + yumuşak tek sekme
        Self {
            offset_y: 0.0,
            velocity_y: 0.0,
            stiffness: 260.0,
            damping: 21.5,
            max_abs_offset: BUBBLE_SPRING_MAX_OFFSET_PX,
        }
    }

    fn new_message_overshoot() -> Self {
        // Underdamped yeni mesaj giriş yayı (ζ ≈ 0.56): hedefi ~3–5 px geçip yumuşakça sekerek oturur
        Self {
            offset_y: 24.0,
            velocity_y: -92.0,
            stiffness: 300.0,
            damping: 19.5,
            max_abs_offset: 28.0,
        }
    }

    fn step(&mut self, dt: f32, reduce_motion: bool) -> bool {
        if reduce_motion {
            self.offset_y = 0.0;
            self.velocity_y = 0.0;
            return false;
        }
        let clamped_dt = dt.clamp(0.0005, 0.05);
        let substeps = if clamped_dt > 0.012 { 2 } else { 1 };
        let h = clamped_dt / substeps as f32;

        for _ in 0..substeps {
            let accel = -self.stiffness * self.offset_y - self.damping * self.velocity_y;
            self.velocity_y += accel * h;
            self.offset_y += self.velocity_y * h;
            // Giriş tamamlandıkça maksimum sınırı güvenle ±14 px'e daralt
            if self.max_abs_offset > BUBBLE_SPRING_MAX_OFFSET_PX && self.offset_y < BUBBLE_SPRING_MAX_OFFSET_PX {
                self.max_abs_offset = BUBBLE_SPRING_MAX_OFFSET_PX;
            }
            if self.offset_y > self.max_abs_offset {
                self.offset_y = self.max_abs_offset;
                if self.velocity_y > 0.0 {
                    self.velocity_y *= -0.15;
                }
            } else if self.offset_y < -self.max_abs_offset {
                self.offset_y = -self.max_abs_offset;
                if self.velocity_y < 0.0 {
                    self.velocity_y *= -0.15;
                }
            }
        }

        if self.is_settled() {
            self.offset_y = 0.0;
            self.velocity_y = 0.0;
            false
        } else {
            true
        }
    }

    fn is_settled(&self) -> bool {
        self.offset_y.abs() < BUBBLE_SETTLE_OFFSET_EPS
            && self.velocity_y.abs() < BUBBLE_SETTLE_VEL_EPS
    }
}

/// Apple iMessage tarzı görünür-alan (viewport) mesaj balonu yay fiziği yöneticisi:
/// - Kaydırma ivmesi (`scroll_delta` / hız değişimi) ile görünür balonlara kademeli ağırlıklı
///   yay itkisi vererek hızlanırken tatlı esneme, frenlerken yumuşak çarpma/sıkışma hissi oluşturur.
/// - Yeni mesaj düştüğünde underdamped sekme (~3–5 px overshoot) ve hemen üstündeki son 4
///   görünür balona azalan şiddette yukarı itki zinciri uygular.
/// - `±14 px` sınır ve ardışık çiftler için `visual_gap >= 6 px` garantisiyle üst üste binmeyi önler.
/// - Tüm yaylar durma eşiğine ulaştığında (`|offset| < 0.12`, `|vel| < 0.5`) temizlenip 0 FPS uyur.
#[derive(Debug, Clone, Default)]
pub struct BubbleSpringField {
    conversation_id: String,
    springs: HashMap<String, BubbleSpring>,
    last_scroll_y: Option<f32>,
    last_scroll_vel: f32,
    /// Önceki karede görünür olan mesaj kimlikleri (üstten alta sırayla, zincir tepkisi ve
    /// kaydırma ivmesi dağıtımı için).
    visible_ids: Vec<String>,
    /// Üst üste binme koruması uygulanmış son kare ofset haritası (tam piksel yuvarlamaya hazır).
    resolved_offsets: HashMap<String, f32>,
}

impl BubbleSpringField {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset_for_conversation(&mut self, conv_id: &str) {
        if self.conversation_id != conv_id {
            self.conversation_id = conv_id.to_owned();
            self.springs.clear();
            self.resolved_offsets.clear();
            self.visible_ids.clear();
            self.last_scroll_y = None;
            self.last_scroll_vel = 0.0;
        }
    }

    pub fn clear(&mut self) {
        self.springs.clear();
        self.resolved_offsets.clear();
        self.visible_ids.clear();
        self.last_scroll_y = None;
        self.last_scroll_vel = 0.0;
    }

    /// Yeni bir kullanıcı mesajı veya Gemini yanıt balonu eklendiğinde:
    /// - Yeni balon için hedefi ~3–5 px geçen underdamped overshoot yayı başlatır.
    /// - Hemen üstündeki son en fazla 4 görünür balona azalan şiddette yukarı itki uygular.
    pub fn trigger_new_message(
        &mut self,
        new_msg_id: &str,
        preceding_ids_bottom_up: &[&str],
        reduce_motion: bool,
    ) {
        if reduce_motion {
            return;
        }
        self.springs
            .insert(new_msg_id.to_owned(), BubbleSpring::new_message_overshoot());

        // Üstteki son 4 balona azalan şiddette doğal yukarı yay itkisi (zincir tepkisi)
        const CHAIN_IMPULSES: [f32; 4] = [-135.0, -82.0, -46.0, -24.0];
        for (rank, (&prev_id, &impulse)) in preceding_ids_bottom_up
            .iter()
            .zip(CHAIN_IMPULSES.iter())
            .enumerate()
        {
            if prev_id == new_msg_id {
                continue;
            }
            let sp = self
                .springs
                .entry(prev_id.to_owned())
                .or_insert_with(BubbleSpring::scroll_default);
            sp.velocity_y = (sp.velocity_y + impulse).clamp(-360.0, 360.0);
            // Çok hafif başlangıç itişiyle 0 gecikmeli tepki
            sp.offset_y = (sp.offset_y - (1.8 / (rank as f32 + 1.0)))
                .clamp(-BUBBLE_SPRING_MAX_OFFSET_PX, BUBBLE_SPRING_MAX_OFFSET_PX);
        }
    }

    /// Her karede kaydırma ofsetini (`scroll_y`), görünür balonların üstten-alta kimlik listesini
    /// ve zaman adımını (`dt`) işleyerek yay fiziğini günceller.
    /// Dönüş: Hâlâ hareket eden yay varsa `true`, tam dengede ve 0 FPS uykuya hazırsa `false`.
    pub fn step_scroll_and_springs(
        &mut self,
        dt: f32,
        current_scroll_y: f32,
        visible_msg_ids: &[String],
        base_gap_px: f32,
        reduce_motion: bool,
    ) -> bool {
        self.visible_ids.clear();
        self.visible_ids.extend(visible_msg_ids.iter().cloned());

        if reduce_motion {
            self.springs.clear();
            self.resolved_offsets.clear();
            self.last_scroll_y = Some(current_scroll_y);
            self.last_scroll_vel = 0.0;
            return false;
        }

        let clamped_dt = dt.clamp(0.0005, 0.05);
        let scroll_delta = match self.last_scroll_y {
            Some(prev) => current_scroll_y - prev,
            None => 0.0,
        };
        self.last_scroll_y = Some(current_scroll_y);

        // Büyük tek-kare sıçramaları (ör. sohbet açılışı başlangıç konumlaması) yay patlatmasın
        let scroll_vel = if scroll_delta.abs() > 260.0 {
            0.0
        } else {
            (scroll_delta / clamped_dt).clamp(-2800.0, 2800.0)
        };
        let accel_delta_v = (scroll_vel - self.last_scroll_vel).clamp(-2200.0, 2200.0);
        self.last_scroll_vel = scroll_vel;

        // Kaydırma ivmesi veya anlamlı hız değişimi varsa görünür balonlara kademeli yay itkisi ver
        let has_scroll_impulse =
            (accel_delta_v.abs() > 22.0 || scroll_vel.abs() > 35.0) && !visible_msg_ids.is_empty();
        if has_scroll_impulse {
            let count = visible_msg_ids.len();
            let denom = (count.saturating_sub(1)).max(1) as f32;
            let scrolling_down = if scroll_vel.abs() > 5.0 {
                scroll_vel >= 0.0
            } else {
                accel_delta_v >= 0.0
            };

            for (idx, msg_id) in visible_msg_ids.iter().enumerate() {
                // Ekrandaki sıraya göre kademeli ağırlık (0.35 -> 1.00):
                // Hızlanırken arkadaki balonlar tatlıca geride kalıp boşluğu esnetir,
                // yavaşlayıp dururken ters ivmeyle yumuşakça sıkışıp yaylanarak yerine oturur.
                let rank_norm = if scrolling_down {
                    idx as f32 / denom
                } else {
                    (count.saturating_sub(1).saturating_sub(idx)) as f32 / denom
                };
                let weight = 0.35 + 0.65 * rank_norm;

                let sp = self
                    .springs
                    .entry(msg_id.clone())
                    .or_insert_with(BubbleSpring::scroll_default);

                // İvme itkisi + hafif hız sürüklemesi (frenlemede otomatik ters yönlü rebound üretir)
                let impulse = accel_delta_v * 0.095 * weight + scroll_vel * 0.24 * weight * clamped_dt;
                sp.velocity_y = (sp.velocity_y + impulse).clamp(-340.0, 340.0);
            }
        }

        // Tüm aktif yayları ilerlet ve durma eşiğine inenleri temizle (0 FPS IdleSleep)
        let mut any_active = false;
        self.springs.retain(|_, sp| {
            let moving = sp.step(clamped_dt, false);
            if moving {
                any_active = true;
            }
            moving
        });

        // Yalnızca görünür balonlar için üst üste binme korumalı ofsetleri çöz
        self.resolve_non_overlapping_offsets(visible_msg_ids, base_gap_px);

        // Eğer hâlâ aktif yay varsa veya bir önceki karede hız sıfıra inerken frenleme itkisi
        // oluşacaksa (last_scroll_vel != 0) bir sonraki karede sakinleşmeyi tamamla
        any_active || self.last_scroll_vel.abs() > 25.0
    }

    fn resolve_non_overlapping_offsets(&mut self, visible_msg_ids: &[String], base_gap_px: f32) {
        self.resolved_offsets.clear();
        if self.springs.is_empty() || visible_msg_ids.is_empty() {
            return;
        }

        let mut offsets: Vec<f32> = visible_msg_ids
            .iter()
            .map(|id| {
                self.springs
                    .get(id)
                    .map(|sp| sp.offset_y.clamp(-sp.max_abs_offset, sp.max_abs_offset))
                    .unwrap_or(0.0)
            })
            .collect();

        // Üst üste binme koruması: ardışık her çift için `base_gap + offset[i+1] - offset[i] >= 6 px`
        let max_compression = (base_gap_px - BUBBLE_MIN_VISUAL_GAP_PX).max(0.0);
        for _ in 0..2 {
            for i in 0..offsets.len().saturating_sub(1) {
                let diff = offsets[i] - offsets[i + 1];
                if diff > max_compression {
                    let excess = diff - max_compression;
                    offsets[i] -= excess * 0.5;
                    offsets[i + 1] += excess * 0.5;
                }
            }
            for i in (0..offsets.len().saturating_sub(1)).rev() {
                let diff = offsets[i] - offsets[i + 1];
                if diff > max_compression {
                    let excess = diff - max_compression;
                    offsets[i] -= excess * 0.5;
                    offsets[i + 1] += excess * 0.5;
                }
            }
        }

        for (id, off) in visible_msg_ids.iter().zip(offsets) {
            let max_lim = self
                .springs
                .get(id)
                .map(|sp| sp.max_abs_offset)
                .unwrap_or(BUBBLE_SPRING_MAX_OFFSET_PX);
            let clamped = off.clamp(-max_lim, max_lim);
            if clamped.abs() >= BUBBLE_SETTLE_OFFSET_EPS {
                self.resolved_offsets.insert(id.clone(), clamped);
            }
        }
    }

    /// Verilen mesaj balonu için çözümlenmiş dikey ofseti döndürür (yoksa `0.0`).
    pub fn offset_for(&self, msg_id: &str) -> f32 {
        self.resolved_offsets.get(msg_id).copied().unwrap_or(0.0)
    }

    pub fn is_active(&self) -> bool {
        !self.springs.is_empty() || self.last_scroll_vel.abs() > 25.0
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
    fn choreography_runs_sequential_exit_then_staggered_reveal_and_sleeps() {
        let mut ch = ChatTransitionChoreography::settled();
        assert!(!ch.is_active());
        assert_eq!(ch.container_opacity(), 1.0);

        // Aşama 1: Hızlı ~80 ms çıkış sırasında hedef henüz hemen değişmez
        assert!(ch
            .begin_exit_to(PendingViewSwitch::Conversation("chat_b".into()), false)
            .is_none());
        assert!(ch.is_exiting());

        let (still, swapped) = ch.step(0.04, false);
        assert!(still);
        assert!(swapped.is_none());
        assert!(ch.container_opacity() < 0.5 && ch.container_opacity() > 0.0);

        // 80 ms dolduğunda hedef değişim sinyali döner
        let (_, swapped2) = ch.step(0.05, false);
        assert_eq!(swapped2, Some(PendingViewSwitch::Conversation("chat_b".into())));

        // Aşama 2: Kademeli mesaj girişi (30 ms aralık, max 150 ms gecikme, +12px -> 0px)
        ch.begin_staggered_reveal(0.0, false);
        assert!(ch.is_staggering());
        let (op0, dy0) = ch.message_stagger_state(0);
        assert_eq!(op0, 0.0);
        assert_eq!(dy0, 12.0);

        // 45 ms sonra ilk balon açılırken 3. balon (90 ms gecikmeli) henüz başlamamış olmalı
        let (still_stagger, _) = ch.step(0.045, false);
        assert!(still_stagger);
        let (op0_mid, dy0_mid) = ch.message_stagger_state(0);
        let (op3_mid, dy3_mid) = ch.message_stagger_state(3);
        assert!(op0_mid > 0.4 && dy0_mid < 8.0);
        assert_eq!(op3_mid, 0.0);
        assert_eq!(dy3_mid, 12.0);

        // Çok yüksek indeksler bile max 150 ms gecikme tavanını aşmamalı
        let (op9, _) = ch.message_stagger_state(9);
        let (op25, _) = ch.message_stagger_state(25);
        assert_eq!(op9, op25);

        // Tamamlanınca 0 FPS uykuya geçmeli
        let mut frames = 0;
        while ch.step(1.0 / 60.0, false).0 && frames < 60 {
            frames += 1;
        }
        assert!(!ch.is_active());
        assert_eq!(ch.message_stagger_state(0), (1.0, 0.0));
    }

    #[test]
    fn header_title_transition_crossfades_and_sleeps() {
        let mut title = HeaderTitleTransition::new();
        title.update_title("Sohbet A", false);
        assert!(!title.is_active());

        title.update_title("Sohbet B", false);
        assert!(title.is_active());
        let (out_txt, out_a, _) = title.outgoing_state().unwrap();
        assert_eq!(out_txt, "Sohbet A");
        assert!((out_a - 1.0).abs() < 0.01);
        let (in_a0, in_dy0) = title.incoming_state();
        assert_eq!(in_a0, 0.0);
        assert_eq!(in_dy0, 6.0);

        let mut frames = 0;
        while title.step(1.0 / 60.0, false) && frames < 60 {
            frames += 1;
        }
        assert!(!title.is_active());
        assert!(title.outgoing_state().is_none());
        assert_eq!(title.incoming_state(), (1.0, 0.0));
    }

    #[test]
    fn decelerating_auto_scroll_clamps_start_decelerates_cancels_and_sleeps() {
        let mut sc = DeceleratingAutoScroll::idle();
        assert!(!sc.is_active());

        // Uzun sohbet (4000 px içerik, 700 px görünüm -> hedef = 3300 px)
        // start_y = (3300 - min(700 * 0.75, 520)) = 3300 - 520 = 2780 px
        sc.arm(AUTO_SCROLL_STAGE_DELAY_SECS, false);
        assert!(sc.is_armed());
        let start_y = sc.initialize_from_layout(0.0, 4000.0, 700.0).unwrap();
        assert_eq!(start_y, 2780.0);

        // İlk 115 ms boyunca (Aşama 2 sıralı bekleme) start_y konumunda sabit kalmalı
        for _ in 0..5 {
            let (active_wait, done_wait) = sc.step(0.02, false);
            assert!(active_wait);
            assert!(done_wait.is_none());
            assert_eq!(sc.active_offset_y(), Some(2780.0));
        }

        // 115 ms dolunca Aşama 3 frenlemeli süzülme başlamalı (20 ms karelerle ilerlet)
        sc.step(0.02, false); // toplam 120 ms -> 5 ms süzüldü
        for _ in 0..5 {
            sc.step(0.02, false); // ilk ~105 ms süzülme (t ≈ 0.21)
        }
        let y_early = sc.active_offset_y().unwrap();
        let early_gain = y_early - start_y;

        for _ in 0..5 {
            sc.step(0.02, false); // orta bölge (~205 ms, t ≈ 0.41)
        }
        let y_mid = sc.active_offset_y().unwrap();
        for _ in 0..5 {
            sc.step(0.02, false); // geç frenleme bölgesi (~305 ms, t ≈ 0.61)
        }
        let y_late = sc.active_offset_y().unwrap();
        let late_gain = y_late - y_mid;

        assert!(
            early_gain > late_gain * 3.0,
            "ease_out_quint başta akıcı, sona yaklaşırken belirgin frenleme yapmalı (early={early_gain}, late={late_gain})"
        );

        // Tamamlanınca tam piksele (3300.0) sabitlenip 0 FPS uykuya geçmeli
        let mut final_snapped = None;
        for _ in 0..40 {
            let (still, snapped) = sc.step(0.02, false);
            if snapped.is_some() {
                final_snapped = snapped;
            }
            if !still {
                break;
            }
        }
        assert!(!sc.is_active());
        assert_eq!(final_snapped, Some(3300.0));

        // Kullanıcı müdahalesi anında iptal etmeli
        sc.arm(0.0, false);
        sc.initialize_from_layout(0.0, 4000.0, 700.0);
        sc.step(0.02, false);
        assert!(sc.is_active());
        sc.cancel();
        assert!(!sc.is_active());
        assert!(sc.active_offset_y().is_none());
    }

    #[test]
    fn welcome_to_chat_transition_glides_composer_and_sleeps() {
        let mut tr = WelcomeToChatTransition::settled();
        assert!(!tr.is_active());
        assert_eq!(tr.heading_opacity(), 0.0);

        tr.start(340.0, 260.0, false);
        assert!(tr.is_active());
        assert!((tr.composer_top_y(680.0) - 340.0).abs() < 0.01);
        assert!((tr.heading_opacity() - 1.0).abs() < 0.01);
        assert_eq!(tr.heading_y(), 260.0);

        let mut frames = 0;
        while tr.step(1.0 / 60.0, false) && frames < 60 {
            frames += 1;
        }
        assert!(!tr.is_active());
        assert!((tr.composer_top_y(680.0) - 680.0).abs() < 0.01);
        assert_eq!(tr.heading_opacity(), 0.0);
        assert_eq!(tr.heading_y(), 250.0, "Başlık tam -10 px yukarı süzülmüş olmalı");
    }

    #[test]
    fn stream_fade_buffer_groups_sentences_fades_smoothly_and_sleeps_at_zero_fps() {
        let mut buf = StreamFadeBuffer::new();
        let t0 = Instant::now();
        assert!(!buf.is_active());

        // 1. Cümle henüz tamamlanmadan (ondalık 3.14 dahil!) küt diye serbest bırakılmamalı;
        //    LayoutJob'da yerini koruyarak alpha=0.0 beklemeli (sıfır layout sıçraması).
        let partial = "Pi değeri 3.14 olarak hesaplanır ve";
        buf.ingest_rendered_text(partial, t0, 1.0, false);
        assert!(buf.is_active());
        assert_eq!(
            buf.alpha_at(0, t0),
            0.0,
            "Tamamlanmamış cümle bekleyen kuyrukta alpha=0.0 durmalı"
        );
        assert_eq!(buf.slice_alpha_runs(0, partial.chars().count(), t0), vec![(0, partial.chars().count(), 0.0)]);

        // 2. İlk cümle `. ` ile bitip ikinci cümle başladığında YALNIZCA ilk cümle tek parça
        //    olarak serbest bırakılmalı; ikinci yarım cümle bekleyen kuyrukta kalmalı.
        let t1 = t0 + Duration::from_millis(80);
        let two_part = "Pi değeri 3.14 olarak hesaplanır ve biter. İkinci cümle";
        let s1_len = "Pi değeri 3.14 olarak hesaplanır ve biter. ".chars().count();
        let total_len = two_part.chars().count();
        buf.ingest_rendered_text(two_part, t1, 1.0, false);

        // Serbest bırakıldığı t1 anında ilk cümle 0.0'dan başlar, 200 ms sonra (t2) ~0.875 olur
        let t2 = t1 + Duration::from_millis(200);
        let a_s1 = buf.alpha_at(5, t2);
        let a_s2 = buf.alpha_at(s1_len + 2, t2);
        assert!(
            a_s1 > 0.78 && a_s1 < 0.96,
            "400 ms ease_out_cubic yarı noktasında ilk cümle pürüzsüz süzülmeli (got {a_s1})"
        );
        assert_eq!(a_s2, 0.0, "Bitmemiş ikinci cümle henüz alpha=0.0 beklemeli");

        let runs = buf.slice_alpha_runs(0, total_len, t2);
        assert_eq!(runs.len(), 2);
        assert_eq!((runs[0].0, runs[0].1), (0, s1_len));
        assert_eq!((runs[1].0, runs[1].1), (s1_len, total_len));
        assert_eq!(runs[1].2, 0.0);

        // 3. 400 ms stall güvenlik boşaltması: cümle ortasında duraksanınca kelime sınırından bırakmalı
        let t3 = t1 + Duration::from_millis(420);
        assert!(buf.tick(two_part, t3, true, false));
        let t3_mid = t3 + Duration::from_millis(120);
        assert!(
            buf.alpha_at(s1_len, t3_mid) > 0.3,
            "400 ms stall sonrasında bekleyen kelime bloğu yumuşakça süzülmeye başlamalı"
        );

        // 4. 120 karakterlik uzun noktalama-içermeyen cümle kelime sınırından otomatik boşalmalı
        let long_runon = format!(
            "{two_part} bu cümle çok uzun devam ediyor ve yüz yirmi karakteri aştığında hiç beklemeden kelime sınırından yumuşakça belirir sonkelime"
        );
        let t4 = t3 + Duration::from_millis(50);
        buf.ingest_rendered_text(&long_runon, t4, 1.0, false);
        let t4_later = t4 + Duration::from_millis(160);
        assert!(
            buf.alpha_at(total_len + 10, t4_later) > 0.5,
            "120+ karakterlik noktalama içermeyen metin güvenlik boşaltmasıyla süzülmeli"
        );

        // 5. Akış tamamlandığında (`flush_remaining`) son kalan kuyruk fade-in yapıp ardından
        //    kesin olarak 0 FPS IdleSleep'e geçmeli
        let t_done = t4 + Duration::from_millis(200);
        buf.flush_remaining(t_done, false);
        assert!(buf.is_active());
        let t_settled = t_done + Duration::from_millis(450);
        assert!(!buf.tick(&long_runon, t_settled, false, false));
        assert!(!buf.is_active());
        let full_chars = long_runon.chars().count();
        assert_eq!(
            buf.slice_alpha_runs(0, full_chars, t_settled),
            vec![(0, full_chars, 1.0)]
        );
    }

    #[test]
    fn bubble_spring_field_scroll_stretch_rebound_clamp_and_non_overlap() {
        let mut field = BubbleSpringField::new();
        field.reset_for_conversation("conv_1");
        let ids: Vec<String> = (0..5).map(|i| format!("m{i}")).collect();
        let base_gap = 26.0;

        // Başlangıç konumunu kaydet (0 hareket -> uyku)
        assert!(!field.step_scroll_and_springs(1.0 / 60.0, 0.0, &ids, base_gap, false));

        // Hızlı aşağı kaydırma ivmesi -> alt balonlar üst balonlardan daha fazla esnemeli
        let mut y = 0.0;
        let mut saw_graded_stretch = false;
        for step in 1..=8 {
            y += 18.0 + step as f32 * 4.0;
            let active = field.step_scroll_and_springs(1.0 / 60.0, y, &ids, base_gap, false);
            assert!(active);
            let off_top = field.offset_for("m0");
            let off_bot = field.offset_for("m4");
            if off_bot > off_top + 0.5 {
                saw_graded_stretch = true;
            }
            // Clamp ve üst üste binme değişmezi her karede korunmalı
            for i in 0..ids.len() {
                let oi = field.offset_for(&ids[i]);
                assert!(
                    oi.abs() <= BUBBLE_SPRING_MAX_OFFSET_PX + 0.01,
                    "Sapma ±14 px sınırını aşmamalı (got {oi})"
                );
                if i + 1 < ids.len() {
                    let o_next = field.offset_for(&ids[i + 1]);
                    let visual_gap = base_gap + o_next - oi;
                    assert!(
                        visual_gap >= BUBBLE_MIN_VISUAL_GAP_PX - 0.05,
                        "Ardışık balonlar asla iç içe girmemeli (gap={visual_gap})"
                    );
                }
            }
        }
        assert!(
            saw_graded_stretch,
            "Kaydırma hızlanırken görünür balonlar sıraya göre kademeli esnemeli"
        );

        // Kaydırma aniden durunca (frenleme) ters yönde yumuşak yaylanma (rebound) oluşmalı
        let mut saw_rebound = false;
        let mut settled = false;
        for _ in 0..160 {
            let active = field.step_scroll_and_springs(1.0 / 60.0, y, &ids, base_gap, false);
            if field.offset_for("m4") < -0.3 {
                saw_rebound = true;
            }
            for i in 0..ids.len().saturating_sub(1) {
                let visual_gap = base_gap + field.offset_for(&ids[i + 1]) - field.offset_for(&ids[i]);
                assert!(visual_gap >= BUBBLE_MIN_VISUAL_GAP_PX - 0.05);
            }
            if !active {
                settled = true;
                break;
            }
        }
        assert!(saw_rebound, "Frenlemede ters yönlü hafif rebound (sıkışma/sekme) olmalı");
        assert!(settled, "Tüm yaylar dengeye gelip 0 FPS IdleSleep'e geçmeli");
        assert!(!field.is_active());
        for id in &ids {
            assert_eq!(field.offset_for(id), 0.0);
        }
    }

    #[test]
    fn bubble_spring_field_new_message_overshoots_and_ripples_above() {
        let mut field = BubbleSpringField::new();
        field.reset_for_conversation("conv_ripple");
        let ids: Vec<String> = vec!["m0".into(), "m1".into(), "m2".into(), "m3".into(), "m_new".into()];
        let base_gap = 26.0;

        field.step_scroll_and_springs(1.0 / 60.0, 200.0, &ids, base_gap, false);
        field.trigger_new_message("m_new", &["m3", "m2", "m1", "m0"], false);

        let mut min_new_offset = 0.0_f32;
        let mut peak_up = [0.0_f32; 4]; // [m3, m2, m1, m0]
        let mut settled = false;

        for _ in 0..180 {
            let active = field.step_scroll_and_springs(1.0 / 60.0, 200.0, &ids, base_gap, false);
            let off_new = field.offset_for("m_new");
            if off_new < min_new_offset {
                min_new_offset = off_new;
            }
            for (rank, id) in ["m3", "m2", "m1", "m0"].iter().enumerate() {
                let v = field.offset_for(id);
                if v < peak_up[rank] {
                    peak_up[rank] = v;
                }
            }
            // Üst üste binme yasağı yeni mesaj sekmesi sırasında da korunmalı
            for i in 0..ids.len().saturating_sub(1) {
                let visual_gap = base_gap + field.offset_for(&ids[i + 1]) - field.offset_for(&ids[i]);
                assert!(
                    visual_gap >= BUBBLE_MIN_VISUAL_GAP_PX - 0.05,
                    "Yeni mesaj sekmesinde balonlar iç içe girmemeli (gap={visual_gap})"
                );
            }
            if !active {
                settled = true;
                break;
            }
        }

        assert!(
            (-7.5..=-2.0).contains(&min_new_offset),
            "Yeni mesaj balonu hedefi ~3–5 px geçip sekerek oturmalı (peak={min_new_offset})"
        );
        assert!(
            peak_up[0].abs() > peak_up[1].abs()
                && peak_up[1].abs() > peak_up[2].abs()
                && peak_up[2].abs() > 0.1,
            "Üstteki balonlarda azalan şiddette yukarı zincir itkisi olmalı (peaks={peak_up:?})"
        );
        assert!(settled, "Zincir tepkisi tamamlanınca 0 FPS uykuya geçmeli");
        assert!(!field.is_active());
    }
}
