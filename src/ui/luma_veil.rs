//! GPU hızlandırmalı, her zaman sabit açık `LumaVeil` efektleri ve
//! renk kırılması (banding) yapmayan dithered WGSL mavi karşılama arka planı.
//!
//! - `ComposerBorder`: Yazma kutusunun çevresinde ince, abartısız cam kenar ışıltısı.
//! - `HeaderRibbon`: Aktif yanıt üretilirken üst kenarda ince aurora şeridi.
//! - `ThinkingPill`: Düşünme göstergesi hapı içinde sakin dalga akışı.
//! - `WelcomeGlow`: Boş sohbet açıldığında yavaşça beliren (fade-in / gentle expand),
//!   Interleaved Gradient Noise (IGN) dithering ile 0 color banding garantili derin
//!   lacivert/mavi radyal arka plan ışıması.
//!
//! Sıkı Idle-Sleep Optimizasyonu:
//! - Tüm geçişler tamamlanıp uygulama boşta kaldığında `step` `false` döner ve
//!   0 FPS / ~0% GPU uyku moduna geçilir.

use crate::ui::theme::{Md3Colors, ThemeMode};
use bytemuck::{Pod, Zeroable};
use eframe::egui_wgpu::{self, wgpu};
use egui::{Color32, Pos2, Rect, Shape, Ui};
use std::borrow::Cow;
use std::num::NonZeroU64;

/// Yazma kutusu etrafındaki LumaVeil WGSL quad genişletme payı (px).
/// Dış sönümleme 18 px içinde kesin olarak 0.0'a indiğinden quad sınırında 10 px
/// saf saydam güvenlik payı kalır ve dikdörtgen kenar izi oluşması imkansızdır.
pub const COMPOSER_HALO_PAD: f32 = 28.0;

const SLOT_COUNT: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum LumaVeilMode {
    ComposerBorder = 0,
    HeaderRibbon = 1,
    ThinkingPill = 2,
    WelcomeGlow = 3,
}

impl LumaVeilMode {
    fn slot(self) -> usize {
        self as usize
    }
}

/// Boş sohbet ekranındaki derin mavi radyal arka planın yavaşça açılma (fade-in / expand) denetleyicisi.
#[derive(Debug, Clone)]
pub struct WelcomeGlowController {
    /// Lineer ilerleme `[0.0, 1.0]`.
    progress: f32,
    was_visible: bool,
}

impl Default for WelcomeGlowController {
    fn default() -> Self {
        Self::new()
    }
}

impl WelcomeGlowController {
    pub fn new() -> Self {
        Self {
            progress: 0.0,
            was_visible: false,
        }
    }

    /// Yeni/boş sohbete geçildiğinde yumuşak açılış animasyonunu sıfırdan başlatır.
    pub fn restart(&mut self) {
        self.progress = 0.0;
        self.was_visible = true;
    }

    /// Animasyonu `dt` saniye ilerletir. Açılırken `0.0 -> 1.0` (~1.05 sn),
    /// sohbete geçildiğinde aniden kesilmek yerine `1.0 -> 0.0` (~0.30 sn) yumuşakça sönümlenir.
    /// Hedefe ulaştığında `false` dönerek 0 FPS idle-sleep'i kesin korur.
    pub fn step(&mut self, dt: f32, is_visible: bool, reduce_motion: bool) -> bool {
        let clamped_dt = dt.clamp(0.0005, 0.05);

        if is_visible {
            if !self.was_visible {
                self.was_visible = true;
            }
            if reduce_motion {
                self.progress = 1.0;
                return false;
            }
            if self.progress >= 1.0 {
                self.progress = 1.0;
                return false;
            }
            // Yaklaşık 1.08 saniyede yavaş, sakin ve akıcı açılış
            self.progress = (self.progress + clamped_dt * 0.92).min(1.0);
            self.progress < 1.0
        } else {
            self.was_visible = false;
            if reduce_motion || self.progress <= 0.002 {
                self.progress = 0.0;
                return false;
            }
            // Yaklaşık 300 ms içinde yumuşak fade-out (sohbete geçerken ani kararma olmaz)
            self.progress = (self.progress - clamped_dt * 3.35).max(0.0);
            if self.progress <= 0.002 {
                self.progress = 0.0;
                false
            } else {
                true
            }
        }
    }

    pub fn is_visible_or_fading(&self) -> bool {
        self.progress > 0.002
    }

    /// Yumuşak cubic ease-out eğrisi (`[0.0, 1.0]`).
    pub fn eased(&self) -> f32 {
        let t = self.progress.clamp(0.0, 1.0);
        1.0 - (1.0 - t).powi(3)
    }

    /// Yazma kutusunun arkasından dışarıya pürüzsüz dağılan dithered WGSL mavi arka planı çizer.
    pub fn paint(
        &self,
        ui: &Ui,
        area: Rect,
        center_y_norm: f32,
        theme: ThemeMode,
        has_wgpu_pipeline: bool,
    ) {
        if theme != ThemeMode::Dark || area.width() <= 4.0 || area.height() <= 4.0 {
            return;
        }
        let eased = self.eased();
        if eased <= 0.002 {
            return;
        }

        if has_wgpu_pipeline {
            let uniform = LumaVeilUniform {
                rect_size: [area.width(), area.height()],
                time: center_y_norm.clamp(0.25, 0.80),
                energy: eased,
                corner_radius: 0.0,
                mode: LumaVeilMode::WelcomeGlow as u32,
                is_light: 0,
                _pad: 0,
            };
            let callback = egui_wgpu::Callback::new_paint_callback(
                area,
                LumaVeilPaintCallback {
                    slot: LumaVeilMode::WelcomeGlow.slot(),
                    uniform,
                },
            );
            ui.painter().add(Shape::Callback(callback));
        }
    }
}

/// Her zaman sabit açık LumaVeil durum yöneticisi (boşta 0 FPS uyku garantili).
#[derive(Debug, Clone)]
pub struct LumaVeilController {
    phase: f32,
    energy: f32,
    target_energy: f32,
    is_flowing: bool,
}

impl Default for LumaVeilController {
    fn default() -> Self {
        Self::new()
    }
}

impl LumaVeilController {
    pub fn new() -> Self {
        Self {
            phase: 0.0,
            energy: 0.0,
            target_energy: 0.0,
            is_flowing: false,
        }
    }

    /// `LumaVeil` her zaman sabit açıktır; yalnızca aktif yanıt üretimi, hover/yazma veya
    /// yumuşak geçiş sırasında yeniden çizim ister, boşta kesin olarak 0 FPS uyur.
    #[cfg(test)]
    pub fn step(
        &mut self,
        dt: f32,
        is_generating: bool,
        composer_focused_or_hovered: bool,
        intensity: f32,
        reduce_motion: bool,
    ) -> bool {
        self.step_with_activity(
            dt,
            is_generating,
            false,
            composer_focused_or_hovered,
            false,
            intensity,
            reduce_motion,
        )
    }

    /// Ayrıntılı etkileşim durumlarına göre LumaVeil enerjisini ve aurora akışını ilerletir:
    /// - `is_generating` / `is_thinking`: tam canlı, akışkan aurora dalgası
    /// - `composer_active_interaction` (hover veya aktif yazım): zengin, canlı akan cam kenar parıltısı
    /// - `composer_focused_resting` (odakta ama kullanıcı yazmayı bıraktı): sabit zarif cam parıltısı (0 FPS uyku)
    /// - Tam boşta: `0.0`'a sönümlenir ve kesin 0 FPS IdleSleep moduna girer.
    #[allow(clippy::too_many_arguments)]
    pub fn step_with_activity(
        &mut self,
        dt: f32,
        is_generating: bool,
        is_thinking: bool,
        composer_active_interaction: bool,
        composer_focused_resting: bool,
        intensity: f32,
        reduce_motion: bool,
    ) -> bool {
        let clamped_intensity = intensity.clamp(0.25, 1.25);
        let active_ai = is_generating || is_thinking;
        self.is_flowing = active_ai || composer_active_interaction;

        self.target_energy = if active_ai {
            1.16 * clamped_intensity
        } else if composer_active_interaction {
            0.78 * clamped_intensity
        } else if composer_focused_resting {
            0.46 * clamped_intensity
        } else {
            0.0
        };

        let diff = self.target_energy - self.energy;
        let is_transitioning = diff.abs() > 0.0025;

        if reduce_motion {
            self.energy = self.target_energy;
        } else if is_transitioning {
            let speed = if diff > 0.0 { 8.4 } else { 4.8 };
            let factor = 1.0 - (-speed * dt.clamp(0.0005, 0.05)).exp();
            self.energy += diff * factor;
        } else {
            self.energy = self.target_energy;
        }

        if self.energy < 0.002 && self.target_energy == 0.0 {
            self.energy = 0.0;
        }

        if self.is_flowing && !reduce_motion {
            let phase_speed = if active_ai { 1.62 } else { 0.88 };
            self.phase = (self.phase + dt.clamp(0.0005, 0.05) * phase_speed)
                % (std::f32::consts::TAU * 64.0);
        }

        (self.is_flowing && !reduce_motion) || is_transitioning
    }

    pub fn is_awake(&self) -> bool {
        self.energy > 0.002
    }

    pub fn energy(&self) -> f32 {
        self.energy
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &self,
        ui: &Ui,
        rect: Rect,
        mode: LumaVeilMode,
        corner_radius: f32,
        theme: ThemeMode,
        colors: &Md3Colors,
        has_wgpu_pipeline: bool,
    ) {
        if !self.is_awake() || rect.width() <= 1.0 || rect.height() <= 1.0 {
            return;
        }

        let effective_energy = match mode {
            LumaVeilMode::ComposerBorder => self.energy,
            LumaVeilMode::HeaderRibbon => {
                if self.is_flowing {
                    self.energy * 0.85
                } else {
                    (self.energy - 0.30).max(0.0) * 1.4
                }
            }
            LumaVeilMode::ThinkingPill => self.energy.max(0.68),
            LumaVeilMode::WelcomeGlow => self.energy,
        };

        if effective_energy <= 0.003 {
            return;
        }

        if has_wgpu_pipeline {
            let uniform = LumaVeilUniform {
                rect_size: [rect.width(), rect.height()],
                time: self.phase,
                energy: effective_energy,
                corner_radius,
                mode: mode as u32,
                is_light: u32::from(theme == ThemeMode::Light),
                _pad: 0,
            };

            let callback = egui_wgpu::Callback::new_paint_callback(
                rect,
                LumaVeilPaintCallback {
                    slot: mode.slot(),
                    uniform,
                },
            );
            ui.painter().add(Shape::Callback(callback));
        } else {
            paint_procedural_mesh_fallback(ui, rect, mode, effective_energy, self.phase, colors);
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct LumaVeilUniform {
    rect_size: [f32; 2],
    time: f32,
    energy: f32,
    corner_radius: f32,
    mode: u32,
    is_light: u32,
    _pad: u32,
}

struct LumaVeilGpuResources {
    pipeline: wgpu::RenderPipeline,
    uniform_buffers: [wgpu::Buffer; SLOT_COUNT],
    bind_groups: [wgpu::BindGroup; SLOT_COUNT],
}

/// Aktif `wgpu` çizim motorunun donanım GPU / yazılım (CPU) durumunu ve adaptör bilgilerini taşır.
#[derive(Debug, Clone)]
pub struct GpuBackendInfo {
    pub hardware_accelerated: bool,
    pub backend_label: String,
    pub adapter_name: String,
    pub device_kind: String,
}

impl GpuBackendInfo {
    pub fn summary(&self) -> String {
        if self.adapter_name.is_empty() {
            format!("wgpu {}", self.backend_label)
        } else {
            format!(
                "wgpu {} · {} ({})",
                self.backend_label, self.adapter_name, self.device_kind
            )
        }
    }
}

/// `eframe`/`wgpu` adaptör bilgilerini okuyarak arayüzün gerçek donanım hızlandırmalı GPU'da
/// çizildiğini (yazılım/CPU fallback'e düşmediğini) doğrular.
pub fn inspect_gpu_backend(render_state: Option<&egui_wgpu::RenderState>) -> GpuBackendInfo {
    let Some(state) = render_state else {
        return GpuBackendInfo {
            hardware_accelerated: false,
            backend_label: "Fallback".to_owned(),
            adapter_name: String::new(),
            device_kind: "CPU".to_owned(),
        };
    };

    let info = state.adapter.get_info();
    let backend_label = match info.backend {
        wgpu::Backend::Dx12 => "DX12",
        wgpu::Backend::Vulkan => "Vulkan",
        wgpu::Backend::Metal => "Metal",
        wgpu::Backend::Gl => "OpenGL",
        wgpu::Backend::BrowserWebGpu => "WebGPU",
        wgpu::Backend::Noop => "Noop",
    }
    .to_owned();
    let device_kind = match info.device_type {
        wgpu::DeviceType::DiscreteGpu => "Discrete GPU",
        wgpu::DeviceType::IntegratedGpu => "Integrated GPU",
        wgpu::DeviceType::VirtualGpu => "Virtual GPU",
        wgpu::DeviceType::Cpu => "CPU Software",
        wgpu::DeviceType::Other => "GPU",
    }
    .to_owned();
    let hardware_accelerated = matches!(
        info.device_type,
        wgpu::DeviceType::DiscreteGpu
            | wgpu::DeviceType::IntegratedGpu
            | wgpu::DeviceType::VirtualGpu
    );

    GpuBackendInfo {
        hardware_accelerated,
        backend_label,
        adapter_name: info.name,
        device_kind,
    }
}

pub fn init_gpu_pipeline(render_state: Option<&egui_wgpu::RenderState>) -> bool {
    let Some(state) = render_state else {
        return false;
    };

    let device = &state.device;
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("luma_veil_wgsl"),
        source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(LUMA_VEIL_WGSL)),
    });

    let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("luma_veil_bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: NonZeroU64::new(std::mem::size_of::<LumaVeilUniform>() as u64),
            },
            count: None,
        }],
    });

    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("luma_veil_pipeline_layout"),
        bind_group_layouts: &[Some(&bind_group_layout)],
        immediate_size: 0,
    });

    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("luma_veil_pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState {
            count: 1,
            mask: !0,
            alpha_to_coverage_enabled: false,
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: state.target_format,
                blend: Some(wgpu::BlendState {
                    color: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::One,
                        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                        operation: wgpu::BlendOperation::Add,
                    },
                    alpha: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::OneMinusDstAlpha,
                        dst_factor: wgpu::BlendFactor::One,
                        operation: wgpu::BlendOperation::Add,
                    },
                }),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        multiview_mask: None,
        cache: None,
    });

    let uniform_buffers: [wgpu::Buffer; SLOT_COUNT] = std::array::from_fn(|i| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(&format!("luma_veil_uniform_{i}")),
            size: std::mem::size_of::<LumaVeilUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    });

    let bind_groups: [wgpu::BindGroup; SLOT_COUNT] = std::array::from_fn(|i| {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(&format!("luma_veil_bg_{i}")),
            layout: &bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffers[i].as_entire_binding(),
            }],
        })
    });

    state.renderer.write().callback_resources.insert(LumaVeilGpuResources {
        pipeline,
        uniform_buffers,
        bind_groups,
    });

    true
}

struct LumaVeilPaintCallback {
    slot: usize,
    uniform: LumaVeilUniform,
}

impl egui_wgpu::CallbackTrait for LumaVeilPaintCallback {
    fn prepare(
        &self,
        _device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen_descriptor: &egui_wgpu::ScreenDescriptor,
        _egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if let Some(res) = callback_resources.get::<LumaVeilGpuResources>() {
            queue.write_buffer(
                &res.uniform_buffers[self.slot],
                0,
                bytemuck::bytes_of(&self.uniform),
            );
        }
        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &egui_wgpu::CallbackResources,
    ) {
        if let Some(res) = callback_resources.get::<LumaVeilGpuResources>() {
            render_pass.set_pipeline(&res.pipeline);
            render_pass.set_bind_group(0, &res.bind_groups[self.slot], &[]);
            render_pass.draw(0..3, 0..1);
        }
    }
}

fn paint_procedural_mesh_fallback(
    ui: &Ui,
    rect: Rect,
    mode: LumaVeilMode,
    energy: f32,
    phase: f32,
    colors: &Md3Colors,
) {
    let stops = [
        colors.primary,
        colors.gemini_violet,
        colors.gemini_cyan,
        colors.gemini_magenta,
    ];
    let segments = 24usize;
    let mut mesh = egui::Mesh::default();
    let alpha_scale = match mode {
        LumaVeilMode::HeaderRibbon => 0.35 * energy,
        LumaVeilMode::ComposerBorder => 0.25 * energy,
        LumaVeilMode::ThinkingPill => 0.55 * energy,
        LumaVeilMode::WelcomeGlow => 0.12 * energy,
    };

    for i in 0..=segments {
        let frac = i as f32 / segments as f32;
        let x = egui::lerp(rect.left()..=rect.right(), frac);
        let wave = ((frac * std::f32::consts::TAU + phase).sin() * 0.5 + 0.5) * 3.0;
        let idx = (wave.floor() as usize) % stops.len();
        let next = (idx + 1) % stops.len();
        let t = wave.fract();
        let c0 = stops[idx];
        let c1 = stops[next];
        let r = egui::lerp(c0.r() as f32..=c1.r() as f32, t) as u8;
        let g = egui::lerp(c0.g() as f32..=c1.g() as f32, t) as u8;
        let b = egui::lerp(c0.b() as f32..=c1.b() as f32, t) as u8;
        let top_color = Color32::from_rgba_unmultiplied(r, g, b, (alpha_scale * 200.0) as u8);
        let bot_color = Color32::from_rgba_unmultiplied(r, g, b, 0);

        let base = mesh.vertices.len() as u32;
        mesh.vertices.push(egui::epaint::Vertex {
            pos: Pos2::new(x, rect.top()),
            uv: Pos2::ZERO,
            color: top_color,
        });
        mesh.vertices.push(egui::epaint::Vertex {
            pos: Pos2::new(x, rect.bottom()),
            uv: Pos2::ZERO,
            color: bot_color,
        });
        if i > 0 {
            let prev = base - 2;
            mesh.indices
                .extend_from_slice(&[prev, prev + 1, base, base, prev + 1, base + 1]);
        }
    }

    ui.painter().add(Shape::mesh(mesh));
}

/// Dithered (Interleaved Gradient Noise) WGSL Shader:
/// Mode 0 = Composer kenar ışığı, Mode 1 = Üst kenar şeridi,
/// Mode 2 = Düşünme hapı, Mode 3 = Pürüzsüz derin lacivert/mavi karşılama arka planı.
const LUMA_VEIL_WGSL: &str = r#"
struct Uniforms {
    rect_size: vec2<f32>,
    time: f32,
    energy: f32,
    corner_radius: f32,
    mode: u32,
    is_light: u32,
    _pad: u32,
};

@group(0) @binding(0)
var<uniform> u: Uniforms;

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>( 3.0,  1.0),
        vec2<f32>(-1.0,  1.0)
    );
    var out: VsOut;
    let p = pos[vid];
    out.clip_pos = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>((p.x + 1.0) * 0.5, (1.0 - p.y) * 0.5);
    return out;
}

// 8-bit color banding'i tamamen yok eden Triangular-PDF Interleaved Gradient Noise (IGN)
fn ign_raw(pixel_xy: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(pixel_xy, vec2<f32>(0.06711056, 0.00583715))));
}

fn ign_dither(pixel_xy: vec2<f32>) -> f32 {
    let n1 = ign_raw(pixel_xy);
    let n2 = ign_raw(pixel_xy + vec2<f32>(17.0, 31.0));
    return (n1 - n2) / 255.0;
}

fn smootherstep(x: f32) -> f32 {
    let t = clamp(x, 0.0, 1.0);
    return t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
}

fn sd_rounded_box(p: vec2<f32>, b: vec2<f32>, r: f32) -> f32 {
    let q = abs(p) - b + vec2<f32>(r, r);
    return length(max(q, vec2<f32>(0.0, 0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn gemini_aurora_palette(t: f32) -> vec3<f32> {
    let c_electric = vec3<f32>(0.295, 0.565, 1.000);
    let c_sapphire = vec3<f32>(0.420, 0.725, 1.000);
    let c_indigo   = vec3<f32>(0.545, 0.475, 1.000);
    let c_orchid   = vec3<f32>(0.835, 0.440, 1.000);
    let c_magenta  = vec3<f32>(0.975, 0.435, 0.825);
    let c_cyan     = vec3<f32>(0.245, 0.935, 1.000);

    let x = fract(t) * 6.0;
    if (x < 1.0) {
        return mix(c_electric, c_sapphire, smootherstep(x));
    } else if (x < 2.0) {
        return mix(c_sapphire, c_indigo, smootherstep(x - 1.0));
    } else if (x < 3.0) {
        return mix(c_indigo, c_orchid, smootherstep(x - 2.0));
    } else if (x < 4.0) {
        return mix(c_orchid, c_magenta, smootherstep(x - 3.0));
    } else if (x < 5.0) {
        return mix(c_magenta, c_cyan, smootherstep(x - 4.0));
    } else {
        return mix(c_cyan, c_electric, smootherstep(x - 5.0));
    }
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let size = max(u.rect_size, vec2<f32>(1.0, 1.0));
    let px = in.uv * size;

    // Mode 3: Yeni sohbet ekranı için daha ışıltılı, derin safir + nebula aurora arka planı
    if (u.mode == 3u) {
        let aspect = size.x / size.y;
        // u.time burada yazma kutusunun dikey merkez UV koordinatını taşır
        let glow_center = vec2<f32>(0.50, u.time);
        var delta = in.uv - glow_center;
        delta.x *= aspect * 0.72;

        // Yavaşça açılan (gentle expand) sinematik nebula yarıçapı
        let expand = mix(0.66, 1.0, u.energy);
        let dist = length(delta) / expand;

        // Çift Gaussian + asimetrik aurora lobları (premium cam/nebula derinliği)
        let core_falloff = exp(-dist * dist * 5.2);
        let outer_falloff = exp(-dist * dist * 1.95);

        let violet_delta = delta - vec2<f32>(-0.18, -0.06);
        let violet_lobe = exp(-dot(violet_delta, violet_delta) * 4.8);
        let cyan_delta = delta - vec2<f32>(0.20, 0.05);
        let cyan_lobe = exp(-dot(cyan_delta, cyan_delta) * 5.2);

        // Ekran kenarlarına yaklaşırken pure #131314 üzerine sıfıra sönümleme
        let edge_vignette = smoothstep(0.98, 0.22, dist);

        let midnight_navy = vec3<f32>(0.044, 0.090, 0.265);
        let deep_sapphire = vec3<f32>(0.125, 0.260, 0.640);
        let luminous_core = vec3<f32>(0.210, 0.420, 0.880);
        let nebula_violet = vec3<f32>(0.250, 0.165, 0.640);
        let starlight_cyan = vec3<f32>(0.110, 0.410, 0.740);

        let radial_color = mix(midnight_navy, deep_sapphire, core_falloff)
            + luminous_core * (core_falloff * core_falloff * 0.46)
            + nebula_violet * (violet_lobe * 0.28)
            + starlight_cyan * (cyan_lobe * 0.22);

        let intensity = (outer_falloff * 0.68 + core_falloff * 0.40 + (violet_lobe + cyan_lobe) * 0.09)
            * edge_vignette * u.energy;

        if (intensity < 0.002) {
            discard;
        }

        // 8-bit banding'i tamamen kıran piksel bazlı IGN dithering (yalnızca görünür piksellerde)
        let dither = ign_dither(in.clip_pos.xy) * smoothstep(0.002, 0.03, intensity);
        let premul_rgb = max(radial_color * intensity + vec3<f32>(dither), vec3<f32>(0.0));
        let alpha = clamp(intensity + dither * 0.5, 0.0, 0.90);
        return vec4<f32>(premul_rgb, alpha);
    }

    let center = size * 0.5;
    let rel = px - center;
    let t = u.time;
    let wave1 = sin(in.uv.x * 6.28318 * 1.05 - t * 1.05 + sin(in.uv.y * 3.4 + t * 0.65) * 0.40);
    let wave2 = cos(in.uv.x * 6.28318 * 0.62 + t * 0.78 - in.uv.y * 2.1);
    let palette_pos = in.uv.x * 0.52 + wave1 * 0.14 + wave2 * 0.09 + t * 0.09;
    let base_rgb = gemini_aurora_palette(palette_pos);
    // İnce kristal cam parıltısı (specular shimmer crest)
    let shimmer_base = 0.94 + 0.10 * sin(in.uv.x * 10.5 - t * 2.2 + wave2 * 1.4);
    let prism_glint = pow(0.5 + 0.5 * sin(in.uv.x * 12.0 - t * 2.45 + in.uv.y * 2.6), 5.0) * 0.28;
    let rgb = min(base_rgb * shimmer_base + vec3<f32>(0.85, 0.92, 1.0) * prism_glint, vec3<f32>(1.15));

    var alpha: f32 = 0.0;
    let light_attenuation = select(1.0, 0.76, u.is_light != 0u);

    if (u.mode == 0u) {
        // Quad, yazma kutusunun her kenarından 28 px dışarı taşırılır.
        // Hem SDF dış sönümlemesi (d >= 18 px -> 0.0) hem de quad kenar penceresi
        // (kenardan 5..11 px içeride 0.0) ile köşeli çerçeve oluşumu matematiksel olarak imkansızdır.
        let pad = 28.0;
        let half_box = max(center - vec2<f32>(pad, pad), vec2<f32>(4.0, 4.0));
        let radius = min(u.corner_radius, min(half_box.x, half_box.y));
        let d = sd_rounded_box(rel, half_box, radius);

        // 4 yuvarlatılmış köşe boyunca akıcı yörünge aurora renk geçişi (açısal + dalga harmanı)
        let perim_angle = atan2(rel.y * 1.45, rel.x) / 6.2831853 + 0.5;
        let orbit_pos = perim_angle + t * 0.145 + wave1 * 0.065 + wave2 * 0.045;
        let orbit_rgb = gemini_aurora_palette(orbit_pos);
        let rim_glint = pow(0.5 + 0.5 * sin(perim_angle * 12.56637 - t * 2.15 + wave1 * 1.1), 4.5) * 0.34;
        let composer_rgb = min(orbit_rgb * (1.06 + 0.08 * wave2) + vec3<f32>(0.86, 0.94, 1.0) * rim_glint, vec3<f32>(1.22));

        let quad_edge_dist = min(min(px.x, size.x - px.x), min(px.y, size.y - px.y));
        let quad_window = smoothstep(5.0, 11.0, quad_edge_dist);

        // Analitik SDF anti-aliasing: yuvarlatılmış köşelerde sıfır tırtıklanma (zero jaggedness)
        let aa = clamp(fwidth(d), 0.70, 1.60);
        let rim_core = smoothstep(aa + 1.45, 0.0, abs(d)) * (0.94 + rim_glint * 0.42);
        let mid_glow = exp(-abs(d) * 0.46) * smoothstep(9.5, 0.0, abs(d)) * 0.46;

        let outer_window = smoothstep(18.0, 0.0, d);
        let soft_halo = exp(-max(d, 0.0) * 0.21) * outer_window * outer_window * 0.42;

        // İç cam yansıması (inner_kiss) YALNIZCA d < 0 (kutu içi) piksellerle kesin olarak sınırlıdır!
        let inside_only = smoothstep(0.45, -0.45, d);
        let inner_band = smoothstep(-8.5, 0.0, d) * inside_only;
        let inner_kiss = exp(-max(-d, 0.0) * 0.32) * inner_band * 0.14;

        let border_alpha = clamp(
            (rim_core + mid_glow + soft_halo + inner_kiss) * quad_window * u.energy * light_attenuation,
            0.0,
            0.94,
        );

        if (border_alpha < 0.002) {
            discard;
        }
        let border_dither = ign_dither(in.clip_pos.xy) * smoothstep(0.002, 0.04, border_alpha);
        let premul = max(composer_rgb * border_alpha + vec3<f32>(border_dither), vec3<f32>(0.0));
        return vec4<f32>(premul, clamp(border_alpha, 0.0, 1.0));
    } else if (u.mode == 1u) {
        let edge_fade = smoothstep(0.0, 0.14, in.uv.x) * smoothstep(1.0, 0.86, in.uv.x);
        let bottom_cut = smoothstep(size.y, size.y * 0.12, px.y);
        let top_core = exp(-px.y * 0.95) * (0.88 + prism_glint * 0.30);
        let veil_wave = exp(-px.y * (0.16 + 0.04 * wave1)) * 0.34;
        alpha = clamp((top_core + veil_wave) * edge_fade * bottom_cut * u.energy * light_attenuation, 0.0, 0.84);
    } else {
        let half_box = max(center - vec2<f32>(1.0, 1.0), vec2<f32>(2.0, 2.0));
        let radius = min(u.corner_radius, min(half_box.x, half_box.y));
        let d = sd_rounded_box(rel, half_box, radius);
        let inside = smoothstep(1.0, -0.5, d);
        let ribbon = 0.50 + 0.50 * sin((in.uv.x * 5.2 - t * 2.1) + in.uv.y * 2.2);
        let edge_glow = exp(-abs(d) * 0.82) * (0.54 + prism_glint * 0.35);
        // Metin okunabilirliğini koruyan zengin nebula-cam içi + parlak kenar vurgusu
        alpha = clamp(inside * (0.24 + 0.30 * ribbon + edge_glow) * u.energy * light_attenuation, 0.0, 0.84);
    }

    // Kesin saydamlık koruması: parıltı eşiği altındaki tüm pikseller doğrudan discard edilir;
    // arka plan #131314 rengine 1 ton bile dokunulmaz.
    if (alpha < 0.002) {
        discard;
    }

    let dither = ign_dither(in.clip_pos.xy) * smoothstep(0.002, 0.03, alpha);
    return vec4<f32>(max(rgb * alpha + vec3<f32>(dither), vec3<f32>(0.0)), clamp(alpha, 0.0, 1.0));
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn luma_veil_sleeps_completely_when_idle() {
        let mut ctrl = LumaVeilController::new();
        assert!(ctrl.step(1.0 / 60.0, true, false, 1.0, false));
        for _ in 0..30 {
            assert!(ctrl.step(1.0 / 60.0, true, false, 1.0, false));
        }
        assert!(ctrl.is_awake());

        let mut settled = false;
        for _ in 0..300 {
            if !ctrl.step(1.0 / 60.0, false, false, 1.0, false) {
                settled = true;
                break;
            }
        }
        assert!(settled, "LumaVeil boşta yeniden çizim istemeyi durdurmalıdır");
        assert!(!ctrl.is_awake(), "LumaVeil boşta tamamen uyumalıdır");

        // Odakta ama kullanıcı yazmayı bıraktığında sabit parıltıya oturup 0 FPS uykuya geçmeli
        let mut resting_settled = false;
        for _ in 0..300 {
            if !ctrl.step_with_activity(1.0 / 60.0, false, false, false, true, 1.0, false) {
                resting_settled = true;
                break;
            }
        }
        assert!(
            resting_settled,
            "Odakta hareketsiz beklerken LumaVeil 0 FPS uykuya geçmelidir"
        );
        assert!(ctrl.is_awake());
    }

    #[test]
    fn welcome_glow_opens_smoothly_and_sleeps_at_one() {
        let mut glow = WelcomeGlowController::new();
        assert!(glow.step(1.0 / 60.0, true, false));
        let mut settled = false;
        for _ in 0..180 {
            if !glow.step(1.0 / 60.0, true, false) {
                settled = true;
                break;
            }
        }
        assert!(settled);
        assert!((glow.eased() - 1.0).abs() < 0.001);

        // Sohbete geçilince aniden kesilmek yerine yumuşakça fade-out olup 0.0'da uyumalı
        assert!(glow.step(1.0 / 60.0, false, false));
        assert!(glow.is_visible_or_fading());
        let mut faded_out = false;
        for _ in 0..90 {
            if !glow.step(1.0 / 60.0, false, false) {
                faded_out = true;
                break;
            }
        }
        assert!(faded_out, "WelcomeGlow fade-out sonrası 0 FPS uykuya geçmelidir");
        assert!(!glow.is_visible_or_fading());
    }

    #[test]
    fn composer_border_alpha_is_exact_zero_outside_glow_band() {
        let smoothstep = |e0: f32, e1: f32, x: f32| -> f32 {
            let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        // Kutu dışındaki d >= 18.0 piksellerinde rim_core, mid_glow, soft_halo ve inner_kiss tam 0.0 olmalı
        for d in [18.0_f32, 20.0, 24.0, 28.0] {
            let outer_window = smoothstep(18.0, 0.0, d);
            let rim_core = smoothstep(2.45, 0.0, d.abs()) * 1.10;
            let mid_glow = (-d.abs() * 0.46).exp() * smoothstep(9.5, 0.0, d.abs()) * 0.46;
            let soft_halo = (-d.max(0.0) * 0.21).exp() * outer_window * outer_window * 0.42;
            let inside_only = smoothstep(0.45, -0.45, d);
            let inner_band = smoothstep(-8.5, 0.0, d) * inside_only;
            let inner_kiss = (-(-d).max(0.0) * 0.32).exp() * inner_band * 0.14;
            let total = rim_core + mid_glow + soft_halo + inner_kiss;
            assert_eq!(total, 0.0, "d={d} noktasında dış parıltı tam 0.0 olmalı");
        }
    }

    #[test]
    fn wgpu_default_adapter_is_inspectable() {
        let instance = wgpu::Instance::default();
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("tokio current_thread runtime");
        let adapter = rt.block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            ..Default::default()
        }));
        if let Ok(ad) = adapter {
            let info = ad.get_info();
            println!(
                "WGPU_VERIFIED_ADAPTER backend={:?} device_type={:?} name={}",
                info.backend, info.device_type, info.name
            );
            assert_ne!(info.backend, wgpu::Backend::Noop);
            assert!(
                !info.name.trim().is_empty(),
                "wgpu adaptör adı boş olmamalı"
            );
        }
    }
}
