//! Orijinal Google Gemini sohbet akışı, animasyonlu geçmiş yükleme ekranı,
//! teknik etiketsiz çakışmasız çoklu fotoğraf ızgarası ve tam ekran opak Lightbox.

use crate::state::attachment::{AttachmentId, AttachmentRegistry, AttachmentState};
use crate::state::chat_state::{ChatMessage, ChatState, MessageRole, MessageStatus};
use crate::ui::composer::paint_cover_image;
use crate::ui::luma_veil::{LumaVeilController, LumaVeilMode};
use crate::ui::markdown::{render_markdown_blocks, MarkdownAction, MarkdownRenderCache};
use crate::ui::theme::{
    icon_circle_button, paint_gemini_logo, Md3Colors, Md3Typography, TextRole, ThemeMode, UiIcon,
};
use crate::utils::i18n::{
    fmt_image_failed_attempts, fmt_thinking_seconds, fmt_tokens_per_sec, fmt_zoom_pct, t, Lang,
    TextKey,
};
use crate::utils::perf::{
    BubbleSpringField, ChatTransitionChoreography, DeceleratingAutoScroll, SpringValue,
};
use egui::{
    pos2, Align, Align2, Color32, CornerRadius, CursorIcon, Frame, Key, Layout, Margin, Order,
    Pos2, Rect, ScrollArea, Sense, Stroke, TextureHandle, Ui, Vec2,
};

#[derive(Debug, Clone)]
pub enum ChatViewAction {
    CopyText(String),
    Markdown(MarkdownAction),
    RetryAttachment(AttachmentId),
    RetryLoadHistory,
    OpenLightbox {
        attachments: Vec<AttachmentId>,
        selected: AttachmentId,
    },
    SaveAttachmentToDisk(AttachmentId),
    CopyAttachmentToClipboard(AttachmentId),
}

pub struct LightboxState {
    pub attachments: Vec<AttachmentId>,
    pub current_index: usize,
    pub zoom: SpringValue,
    pub pan: Vec2,
}

impl LightboxState {
    pub fn open(attachments: Vec<AttachmentId>, selected: AttachmentId) -> Self {
        let current_index = attachments
            .iter()
            .position(|id| *id == selected)
            .unwrap_or(0);
        Self {
            attachments,
            current_index,
            zoom: SpringValue::md3_gentle(1.0),
            pan: Vec2::ZERO,
        }
    }

    pub fn current_id(&self) -> Option<AttachmentId> {
        self.attachments.get(self.current_index).copied()
    }

    pub fn step_animation(&mut self, dt: f32, reduce_motion: bool) -> bool {
        self.zoom.step(dt, reduce_motion)
    }

    pub fn zoom_by(&mut self, factor: f32) {
        let next = (self.zoom.target * factor).clamp(0.25, 5.0);
        self.zoom.set_target(next);
        if next <= 1.01 {
            self.pan = Vec2::ZERO;
        }
    }

    pub fn reset_view(&mut self) {
        self.zoom.set_target(1.0);
        self.pan = Vec2::ZERO;
    }

    pub fn prev(&mut self) {
        if self.attachments.len() > 1 {
            self.current_index = if self.current_index == 0 {
                self.attachments.len() - 1
            } else {
                self.current_index - 1
            };
            self.reset_view();
        }
    }

    pub fn next(&mut self) {
        if self.attachments.len() > 1 {
            self.current_index = (self.current_index + 1) % self.attachments.len();
            self.reset_view();
        }
    }
}

/// Dolu sohbet akışını (veya Apple tarzı geçmiş yükleme ekranını) ortalanmış ferah sütunda,
/// 3 aşamalı sıralı geçiş koreografisi, frenlemeli otomatik kaydırma ve iMessage tarzı yaylı
/// balon fiziği ile çizer.
#[allow(clippy::too_many_arguments)]
pub fn render_chat_view(
    ui: &mut Ui,
    chat: &mut ChatState,
    registry: &AttachmentRegistry,
    luma_veil: &LumaVeilController,
    has_wgpu_pipeline: bool,
    md_cache: &MarkdownRenderCache,
    gemini_logo: Option<&TextureHandle>,
    max_column_width: f32,
    lightbox_open: bool,
    choreography: &ChatTransitionChoreography,
    auto_scroll: &mut DeceleratingAutoScroll,
    snapped_auto_scroll_y: Option<f32>,
    bubble_springs: &mut BubbleSpringField,
    dt: f32,
    reduce_motion: bool,
    lang: Lang,
    theme_mode: ThemeMode,
    colors: &Md3Colors,
    typo: Md3Typography,
) -> Vec<ChatViewAction> {
    let mut actions = Vec::new();
    let avail_w = ui.available_width();
    let content_width = (avail_w - 48.0).clamp(320.0, max_column_width);
    let side_margin = ((avail_w - content_width) * 0.5).max(16.0);
    let feed_viewport_rect = ui.available_rect_before_wrap();

    bubble_springs.reset_for_conversation(&chat.active_conversation_id);

    let (is_history_loading, has_load_error) = {
        let conv = chat.active_conversation();
        (
            conv.should_show_history_loading(),
            conv.load_error.is_some() && conv.messages.is_empty(),
        )
    };

    // Kullanıcı müdahalesi kontrolü: tekerlek, dokunma/sürükleme veya klavye kaydırması
    // algılandığı an frenlemeli otomatik kaydırmayı iptal et; asla kullanıcıyla savaşma.
    if !lightbox_open && auto_scroll.is_active() {
        let user_scrolled_wheel = ui.input(|i| {
            i.smooth_scroll_delta.y.abs() > 0.1
                || i.raw
                    .events
                    .iter()
                    .any(|e| matches!(e, egui::Event::MouseWheel { .. }))
        });
        let user_dragged_or_touched = ui.input(|i| {
            i.pointer.any_down()
                && i.pointer
                    .interact_pos()
                    .map(|p| feed_viewport_rect.contains(p))
                    .unwrap_or(false)
        });
        let user_key_scrolled = !ui.ctx().egui_wants_keyboard_input()
            && ui.input(|i| {
                i.key_pressed(Key::PageUp)
                    || i.key_pressed(Key::PageDown)
                    || i.key_pressed(Key::Home)
                    || i.key_pressed(Key::End)
                    || i.key_pressed(Key::ArrowUp)
                    || i.key_pressed(Key::ArrowDown)
            });
        if user_scrolled_wheel || user_dragged_or_touched || user_key_scrolled {
            auto_scroll.cancel();
            chat.stick_to_bottom = false;
        }
    }

    let auto_scroll_running = !is_history_loading && !has_load_error && auto_scroll.is_active();
    let scroll_to_bottom = !is_history_loading
        && !has_load_error
        && !auto_scroll_running
        && snapped_auto_scroll_y.is_none()
        && (chat.scroll_to_bottom_requested || (chat.stick_to_bottom && chat.is_generating()));
    chat.scroll_to_bottom_requested = false;

    let mut scroll = ScrollArea::new([false, !lightbox_open])
        .id_salt(("chat_feed_scroll", &chat.active_conversation_id))
        .auto_shrink([false, false])
        .stick_to_bottom(
            chat.stick_to_bottom
                && !is_history_loading
                && !has_load_error
                && !auto_scroll_running,
        );

    if auto_scroll_running {
        if let Some(target_offset_y) = auto_scroll.active_offset_y() {
            scroll = scroll.vertical_scroll_offset(target_offset_y);
        }
    } else if !is_history_loading && !has_load_error {
        if let Some(final_snapped_y) = snapped_auto_scroll_y {
            scroll = scroll.vertical_scroll_offset(final_snapped_y);
            chat.stick_to_bottom = true;
        }
    }

    let container_opacity = choreography.container_opacity();
    let simple_slide_dy = choreography.simple_slide_y_px().max(0.0);
    let use_simple_slide_layer = simple_slide_dy > 0.5 && !choreography.is_staggering();
    let parent_layer = ui.layer_id();
    let feed_layer = egui::LayerId::new(
        parent_layer.order,
        ui.make_persistent_id("chat_feed_transition_layer"),
    );
    let hide_for_initial_measure = auto_scroll_running && auto_scroll.is_armed();
    let mut visible_msg_ids: Vec<String> = Vec::with_capacity(12);

    let scroll_out = if use_simple_slide_layer {
        ui.ctx().set_sublayer(parent_layer, feed_layer);
        let pre_clip = Rect::from_min_max(
            pos2(
                feed_viewport_rect.min.x,
                feed_viewport_rect.min.y - simple_slide_dy,
            ),
            pos2(
                feed_viewport_rect.max.x,
                feed_viewport_rect.max.y - simple_slide_dy,
            ),
        );
        let out = ui
            .scope_builder(egui::UiBuilder::new().layer_id(feed_layer), |ui| {
                ui.set_clip_rect(pre_clip);
                scroll.show_viewport(ui, |ui, viewport| {
                    ui.set_min_width(avail_w);
                    if container_opacity < 0.999 {
                        ui.multiply_opacity(container_opacity);
                    }
                    let origin_y = ui.cursor().top();
                    ui.add_space(22.0);
                    render_chat_feed_contents(
                        ui,
                        chat,
                        registry,
                        luma_veil,
                        has_wgpu_pipeline,
                        md_cache,
                        gemini_logo,
                        avail_w,
                        content_width,
                        side_margin,
                        origin_y,
                        viewport,
                        is_history_loading,
                        has_load_error,
                        scroll_to_bottom,
                        choreography,
                        bubble_springs,
                        hide_for_initial_measure,
                        &mut visible_msg_ids,
                        lang,
                        theme_mode,
                        colors,
                        typo,
                        &mut actions,
                    );
                })
            })
            .inner;
        ui.ctx().transform_layer_shapes(
            feed_layer,
            egui::emath::TSTransform::from_translation(Vec2::new(0.0, simple_slide_dy)),
        );
        out
    } else {
        scroll.show_viewport(ui, |ui, viewport| {
            ui.set_min_width(avail_w);
            if container_opacity < 0.999 {
                ui.multiply_opacity(container_opacity);
            }
            let origin_y = ui.cursor().top();
            ui.add_space(22.0);
            render_chat_feed_contents(
                ui,
                chat,
                registry,
                luma_veil,
                has_wgpu_pipeline,
                md_cache,
                gemini_logo,
                avail_w,
                content_width,
                side_margin,
                origin_y,
                viewport,
                is_history_loading,
                has_load_error,
                scroll_to_bottom,
                choreography,
                bubble_springs,
                hide_for_initial_measure,
                &mut visible_msg_ids,
                lang,
                theme_mode,
                colors,
                typo,
                &mut actions,
            );
        })
    };

    if !is_history_loading && !has_load_error {
        if auto_scroll.is_armed() {
            auto_scroll.initialize_from_layout(
                scroll_out.state.clamped_offset().y,
                scroll_out.content_size.y,
                scroll_out.inner_rect.height(),
            );
        } else if auto_scroll.is_active() {
            auto_scroll.sync_target_bottom(scroll_out.content_size.y, scroll_out.inner_rect.height());
            if auto_scroll.check_external_override(scroll_out.state.clamped_offset().y) {
                chat.stick_to_bottom = false;
            }
        }

        // Apple iMessage tarzı yaylı balon fiziğini hem manuel kaydırma hem frenlemeli
        // otomatik kaydırma ivmesiyle görünür mesaj balonları için ilerlet.
        if !choreography.is_exiting() && !hide_for_initial_measure {
            bubble_springs.step_scroll_and_springs(
                dt,
                scroll_out.state.clamped_offset().y,
                &visible_msg_ids,
                26.0,
                reduce_motion,
            );
        }
    }

    if !lightbox_open && !is_history_loading && !has_load_error && !auto_scroll.is_active() {
        let max_offset = (scroll_out.content_size.y - scroll_out.inner_rect.height()).max(0.0);
        let distance_from_bottom = max_offset - scroll_out.state.clamped_offset().y;
        if ui.input(|i| i.smooth_scroll_delta.y > 0.0) && distance_from_bottom > 48.0 {
            chat.stick_to_bottom = false;
        } else if distance_from_bottom <= 36.0 {
            chat.stick_to_bottom = true;
        }
    }

    actions
}

#[allow(clippy::too_many_arguments)]
fn render_chat_feed_contents(
    ui: &mut Ui,
    chat: &mut ChatState,
    registry: &AttachmentRegistry,
    luma_veil: &LumaVeilController,
    has_wgpu_pipeline: bool,
    md_cache: &MarkdownRenderCache,
    gemini_logo: Option<&TextureHandle>,
    avail_w: f32,
    content_width: f32,
    side_margin: f32,
    origin_y: f32,
    viewport: Rect,
    is_history_loading: bool,
    has_load_error: bool,
    scroll_to_bottom: bool,
    choreography: &ChatTransitionChoreography,
    bubble_springs: &BubbleSpringField,
    hide_for_initial_measure: bool,
    visible_msg_ids: &mut Vec<String>,
    lang: Lang,
    theme_mode: ThemeMode,
    colors: &Md3Colors,
    typo: Md3Typography,
    actions: &mut Vec<ChatViewAction>,
) {
    let active_elapsed = chat.active_stream.as_ref().map(|s| s.elapsed_secs());

    if is_history_loading {
        ui.horizontal(|ui| {
            ui.add_space(side_margin);
            ui.vertical(|ui| {
                ui.set_width(content_width);
                render_history_loading_skeleton(
                    ui,
                    content_width,
                    gemini_logo,
                    lang,
                    theme_mode,
                    colors,
                    typo,
                );
            });
        });
        return;
    }

    if has_load_error {
        let err_text = chat
            .active_conversation()
            .load_error
            .clone()
            .unwrap_or_default();
        ui.horizontal(|ui| {
            ui.add_space(side_margin);
            ui.vertical(|ui| {
                ui.set_width(content_width);
                render_history_load_error(ui, &err_text, lang, colors, typo, actions);
            });
        });
        return;
    }

    let overscan = 420.0;
    let vis_top = viewport.top() - overscan;
    let vis_bot = viewport.bottom() + overscan;
    let is_staggering = choreography.is_staggering();
    let scroll_clip = ui.clip_rect();
    let parent_layer = ui.layer_id();
    let mut visible_wave_idx = 0usize;

    let conv = chat.active_conversation_mut();
    for msg in &mut conv.messages {
        let msg_top = ui.cursor().top() - origin_y;
        let is_settled = msg.status == MessageStatus::Complete
            && !msg.stream_fade.is_active()
            && !msg.entrance.is_moving()
            && !msg
                .attachments
                .iter()
                .any(|id| registry.get(*id).map(|a| a.is_loading()).unwrap_or(false));

        // Uzun sohbetlerde görünür pencerenin dışındaki sabitlenmiş mesajların ağır
        // Markdown/widget düzenini atla; ölçülmüş kesin yüksekliği koruyarak 0 sıçrama sağla.
        if is_settled {
            if let Some((cached_w, cached_h)) = msg.cached_layout_height {
                if (cached_w - content_width).abs() <= 2.0
                    && cached_h > 4.0
                    && (msg_top + cached_h < vis_top || msg_top > vis_bot)
                {
                    ui.allocate_space(Vec2::new(avail_w, cached_h));
                    ui.add_space(26.0);
                    continue;
                }
            }
        }

        // Aşama 2 + iMessage Yay Fiziği: Yalnızca görünür alandaki (viewport) mesaj balonlarına
        // kademeli dalga ve kaydırma/sekme yay ofseti uygula (tam piksel yuvarlanmış, 0 font ölçekleme).
        let est_h = msg
            .cached_layout_height
            .map(|(_, h)| h)
            .unwrap_or(110.0);
        let in_visible_viewport =
            msg_top + est_h >= viewport.top() - 24.0 && msg_top <= viewport.bottom() + 24.0;

        if in_visible_viewport {
            visible_msg_ids.push(msg.id.clone());
        }

        let (stagger_opacity, stagger_dy) = if hide_for_initial_measure {
            (0.0, 12.0)
        } else if is_staggering && in_visible_viewport {
            let idx = visible_wave_idx;
            visible_wave_idx = visible_wave_idx.saturating_add(1);
            choreography.message_stagger_state(idx)
        } else {
            (1.0, 0.0)
        };

        let spring_dy = if in_visible_viewport && !hide_for_initial_measure {
            bubble_springs.offset_for(&msg.id)
        } else {
            0.0
        };
        let total_dy = (stagger_dy + spring_dy).round();

        let before_y = ui.cursor().top();
        if total_dy.abs() >= 1.0 && stagger_opacity > 0.001 {
            let msg_layer = egui::LayerId::new(
                parent_layer.order,
                ui.make_persistent_id(("msg_motion_layer", &msg.id)),
            );
            ui.ctx().set_sublayer(parent_layer, msg_layer);
            let pre_clip = scroll_clip.translate(Vec2::new(0.0, -total_dy));
            ui.scope_builder(egui::UiBuilder::new().layer_id(msg_layer), |ui| {
                ui.set_clip_rect(pre_clip);
                if stagger_opacity < 0.999 {
                    ui.multiply_opacity(stagger_opacity);
                }
                ui.horizontal(|ui| {
                    ui.add_space(side_margin);
                    ui.vertical(|ui| {
                        ui.set_width(content_width);
                        render_message_turn(
                            ui,
                            msg,
                            content_width,
                            active_elapsed,
                            registry,
                            luma_veil,
                            has_wgpu_pipeline,
                            md_cache,
                            gemini_logo,
                            lang,
                            theme_mode,
                            colors,
                            typo,
                            actions,
                        );
                    });
                });
            });
            ui.ctx().transform_layer_shapes(
                msg_layer,
                egui::emath::TSTransform::from_translation(Vec2::new(0.0, total_dy)),
            );
        } else {
            ui.scope(|ui| {
                if stagger_opacity < 0.999 {
                    ui.multiply_opacity(stagger_opacity);
                }
                ui.horizontal(|ui| {
                    ui.add_space(side_margin);
                    ui.vertical(|ui| {
                        ui.set_width(content_width);
                        render_message_turn(
                            ui,
                            msg,
                            content_width,
                            active_elapsed,
                            registry,
                            luma_veil,
                            has_wgpu_pipeline,
                            md_cache,
                            gemini_logo,
                            lang,
                            theme_mode,
                            colors,
                            typo,
                            actions,
                        );
                    });
                });
            });
        }

        let measured_h = (ui.cursor().top() - before_y).max(0.0);
        if is_settled && measured_h > 4.0 {
            msg.cached_layout_height = Some((content_width, measured_h));
        }
        ui.add_space(26.0);
    }

    ui.add_space(24.0);
    if scroll_to_bottom {
        ui.scroll_to_cursor(Some(Align::BOTTOM));
    }
}

/// İpeksi çapraz ışık dalgalı (silky diagonal shimmer) Apple kalitesinde iskelet kartı çizer.
fn paint_diagonal_shimmer_pill(
    painter: &egui::Painter,
    rect: Rect,
    rounding: u8,
    base_fill: Color32,
    sheen_color: Color32,
    t: f32,
    phase_offset: f32,
) {
    painter.rect_filled(rect, CornerRadius::same(rounding), base_fill);

    // 1.55 sn döngüde sol-üstten sağ-alta akan yumuşak diyagonal ışık bandı
    let cycle = ((t * 0.65 - phase_offset).rem_euclid(1.45)) / 1.05;
    if !(0.0..=1.25).contains(&cycle) {
        return;
    }

    let w = rect.width().max(1.0);
    let h = rect.height().max(1.0);
    let band_half = (w * 0.24).clamp(42.0, 120.0);
    let skew = h * 0.62;
    let sweep_x = rect.left() - band_half - skew + cycle * (w + band_half * 2.0 + skew);

    let clipped = painter.with_clip_rect(rect);
    let mut mesh = egui::Mesh::default();
    let transparent = Color32::from_rgba_unmultiplied(
        sheen_color.r(),
        sheen_color.g(),
        sheen_color.b(),
        0,
    );

    // 4 dikey/eğik şerit ile yumuşak çan eğrisi parlaması (0 -> orta -> tepe -> orta -> 0)
    let mid = Color32::from_rgba_unmultiplied(
        sheen_color.r(),
        sheen_color.g(),
        sheen_color.b(),
        (sheen_color.a() as f32 * 0.45) as u8,
    );
    let offsets = [
        (-band_half, transparent),
        (-band_half * 0.42, mid),
        (0.0, sheen_color),
        (band_half * 0.42, mid),
        (band_half, transparent),
    ];

    for (dx, col) in offsets {
        let top_x = sweep_x + dx + skew * 0.5;
        let bot_x = sweep_x + dx - skew * 0.5;
        mesh.colored_vertex(pos2(top_x, rect.top() - 2.0), col);
        mesh.colored_vertex(pos2(bot_x, rect.bottom() + 2.0), col);
    }

    for i in 0..(offsets.len() as u32 - 1) {
        let b = i * 2;
        mesh.add_triangle(b, b + 1, b + 2);
        mesh.add_triangle(b + 1, b + 3, b + 2);
    }

    clipped.add(egui::Shape::mesh(mesh));
}

/// Apple (macOS/iOS) kalitesinde nefes alan ışık haleli Gemini logosu ve
/// çapraz ipeksi shimmer dalgalı modern sohbet iskeleti.
#[allow(clippy::too_many_arguments)]
fn render_history_loading_skeleton(
    ui: &mut Ui,
    content_width: f32,
    gemini_logo: Option<&TextureHandle>,
    lang: Lang,
    theme_mode: ThemeMode,
    colors: &Md3Colors,
    typo: Md3Typography,
) {
    let t = ui.input(|i| i.time) as f32;
    let breath = (t * 2.1).sin() * 0.5 + 0.5;
    let smooth_breath = breath * breath * (3.0 - 2.0 * breath);

    ui.add_space(42.0);
    ui.vertical_centered(|ui| {
        let (orb_rect, _) = ui.allocate_exact_size(Vec2::splat(74.0), Sense::hover());
        let c = orb_rect.center();

        // Çok katmanlı yumuşak nefes alan ışık halesi (Gemini mavi + menekşe derinliği)
        let outer_alpha = (10.0 + smooth_breath * 16.0) as u8;
        let mid_alpha = (18.0 + smooth_breath * 24.0) as u8;
        let core_alpha = (26.0 + smooth_breath * 30.0) as u8;

        ui.painter().circle_filled(
            c,
            34.0 + smooth_breath * 4.0,
            Color32::from_rgba_unmultiplied(110, 148, 255, outer_alpha),
        );
        ui.painter().circle_filled(
            c,
            25.0 + smooth_breath * 2.5,
            Color32::from_rgba_unmultiplied(
                colors.primary.r(),
                colors.primary.g(),
                colors.primary.b(),
                mid_alpha,
            ),
        );
        ui.painter().circle_filled(
            c,
            18.0 + smooth_breath * 1.5,
            Color32::from_rgba_unmultiplied(178, 198, 255, core_alpha),
        );

        // İnce, ucu sönümlemeli pürüzsüz dönen yörünge yayı
        let ring_r = 27.0;
        let base_angle = t * 2.15;
        let arc_steps = 28;
        let arc_span = std::f32::consts::PI * 1.18;
        for step in 0..arc_steps {
            let f0 = step as f32 / arc_steps as f32;
            let f1 = (step + 1) as f32 / arc_steps as f32;
            let a0 = base_angle + f0 * arc_span;
            let a1 = base_angle + f1 * arc_span;
            let p0 = pos2(c.x + a0.cos() * ring_r, c.y + a0.sin() * ring_r);
            let p1 = pos2(c.x + a1.cos() * ring_r, c.y + a1.sin() * ring_r);
            let head_fade = (1.0 - f0).powf(1.65);
            let seg_alpha = (head_fade * 205.0) as u8;
            let seg_w = 1.1 + head_fade * 1.35;
            ui.painter().line_segment(
                [p0, p1],
                Stroke::new(
                    seg_w,
                    Color32::from_rgba_unmultiplied(
                        colors.primary.r(),
                        colors.primary.g(),
                        colors.primary.b(),
                        seg_alpha,
                    ),
                ),
            );
        }

        paint_gemini_logo(ui.painter(), c, 24.5 + smooth_breath * 2.0, gemini_logo);

        ui.add_space(16.0);
        ui.label(typo.text(
            TextRole::Title,
            crate::utils::i18n::t(lang, TextKey::LoadingHistoryTitle),
            colors.on_surface,
        ));
        ui.add_space(4.0);
        ui.label(typo.text(
            TextRole::LabelSmall,
            crate::utils::i18n::t(lang, TextKey::LoadingHistorySubtitle),
            colors.on_surface_muted,
        ));
    });

    ui.add_space(34.0);

    let base_fill = if theme_mode == ThemeMode::Dark {
        Color32::from_rgb(28, 29, 32)
    } else {
        Color32::from_rgb(233, 236, 242)
    };
    let sheen_color = if theme_mode == ThemeMode::Dark {
        Color32::from_rgba_unmultiplied(214, 226, 255, 26)
    } else {
        Color32::from_rgba_unmultiplied(255, 255, 255, 165)
    };

    // Sağda kompakt kullanıcı mesaj iskeleti
    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
        let (r, _) = ui.allocate_exact_size(
            Vec2::new((content_width * 0.36).clamp(160.0, 260.0), 40.0),
            Sense::hover(),
        );
        paint_diagonal_shimmer_pill(ui.painter(), r, 20, base_fill, sheen_color, t, 0.0);
    });

    ui.add_space(24.0);

    // Solda Gemini avatar + 3 kademeli yanıt satırı iskeleti
    let gutter_w = 34.0;
    let body_w = (content_width - gutter_w).max(200.0);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.vertical(|ui| {
            ui.set_width(gutter_w);
            let (dot_r, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
            paint_diagonal_shimmer_pill(ui.painter(), dot_r, 10, base_fill, sheen_color, t, 0.08);
        });
        ui.vertical(|ui| {
            ui.set_width(body_w);
            let lines = [(0.94, 14.0, 0.14), (0.86, 14.0, 0.22), (0.62, 14.0, 0.30)];
            for (w_frac, h, phase) in lines {
                let (r, _) = ui.allocate_exact_size(
                    Vec2::new((body_w * w_frac).max(140.0), h),
                    Sense::hover(),
                );
                paint_diagonal_shimmer_pill(ui.painter(), r, 7, base_fill, sheen_color, t, phase);
                ui.add_space(10.0);
            }
            ui.add_space(8.0);
            // İnce ikincil içerik / kod kartı iskeleti
            let (card_r, _) = ui.allocate_exact_size(
                Vec2::new((body_w * 0.78).max(180.0), 74.0),
                Sense::hover(),
            );
            paint_diagonal_shimmer_pill(ui.painter(), card_r, 14, base_fill, sheen_color, t, 0.42);
        });
    });
}

/// Zaman aşımı veya geçici ağ hatasında siyah ekran yerine güvenli kurtarma kartı.
fn render_history_load_error(
    ui: &mut Ui,
    reason: &str,
    lang: Lang,
    colors: &Md3Colors,
    typo: Md3Typography,
    actions: &mut Vec<ChatViewAction>,
) {
    ui.add_space(64.0);
    ui.vertical_centered(|ui| {
        Frame::new()
            .fill(colors.surface_container)
            .stroke(Stroke::new(1.0, colors.outline_variant))
            .corner_radius(CornerRadius::same(20))
            .inner_margin(Margin::symmetric(28, 22))
            .show(ui, |ui| {
                ui.set_max_width(420.0);
                ui.vertical_centered(|ui| {
                    ui.label(typo.text(
                        TextRole::Title,
                        t(lang, TextKey::LoadHistoryFailedTitle),
                        colors.on_surface,
                    ));
                    ui.add_space(6.0);
                    ui.add(
                        egui::Label::new(typo.text(
                            TextRole::BodyMedium,
                            reason,
                            colors.on_surface_muted,
                        ))
                        .wrap(),
                    );
                    ui.add_space(16.0);
                    let btn = egui::Button::new(
                        typo.text(
                            TextRole::BodyMedium,
                            t(lang, TextKey::RetryButton),
                            colors.on_primary,
                        )
                        .strong(),
                    )
                    .fill(colors.primary)
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(18))
                    .min_size(Vec2::new(136.0, 36.0));
                    if ui
                        .add(btn)
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                    {
                        actions.push(ChatViewAction::RetryLoadHistory);
                    }
                });
            });
    });
}

#[allow(clippy::too_many_arguments)]
fn render_message_turn(
    ui: &mut Ui,
    msg: &ChatMessage,
    content_width: f32,
    active_elapsed_secs: Option<f32>,
    registry: &AttachmentRegistry,
    luma_veil: &LumaVeilController,
    has_wgpu_pipeline: bool,
    md_cache: &MarkdownRenderCache,
    gemini_logo: Option<&TextureHandle>,
    lang: Lang,
    theme_mode: ThemeMode,
    colors: &Md3Colors,
    typo: Md3Typography,
    actions: &mut Vec<ChatViewAction>,
) {
    let ent_t = msg.entrance.value.clamp(0.0, 1.0);
    let ent_eased = 1.0 - (1.0 - ent_t).powi(3);
    // Dikey giriş sekmesi artık sıfır layout sıçramasıyla BubbleSpringField alt katmanında
    // yürütülür; burada yalnızca yumuşak opaklık girişi uygulanır.
    if ent_eased < 0.995 {
        ui.multiply_opacity(0.18 + 0.82 * ent_eased);
    }

    match msg.role {
        MessageRole::User => {
            let max_bubble_w = (content_width * 0.72).max(200.0);
            let max_inner_w = (max_bubble_w - 36.0).max(140.0);
            let raw_text = msg.raw_content().trim();

            // Orijinal Gemini'deki gibi metne göre dar, kompakt ve sağa yaslı baloncuk genişliği
            let measured_text_w = if !raw_text.is_empty() {
                let galley = ui.fonts_mut(|f| {
                    f.layout(
                        raw_text.to_owned(),
                        typo.font_id(TextRole::BodyLarge),
                        colors.on_surface,
                        max_inner_w,
                    )
                });
                galley.size().x.ceil() + 4.0
            } else {
                0.0
            };

            let photo_min_w = if !msg.attachments.is_empty() {
                max_inner_w.min(340.0)
            } else {
                0.0
            };
            let tight_inner_w = measured_text_w.max(photo_min_w).clamp(24.0, max_inner_w);

            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                Frame::new()
                    .fill(colors.user_bubble)
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius {
                        nw: 22,
                        ne: 6,
                        sw: 22,
                        se: 22,
                    })
                    .inner_margin(Margin::symmetric(18, 12))
                    .show(ui, |ui| {
                        ui.with_layout(Layout::top_down(Align::LEFT), |ui| {
                            ui.set_width(tight_inner_w);
                            ui.set_max_width(tight_inner_w);

                            if !msg.attachments.is_empty() {
                                render_message_photo_grid(
                                    ui,
                                    &msg.attachments,
                                    tight_inner_w,
                                    registry,
                                    lang,
                                    colors,
                                    typo,
                                    actions,
                                );
                                if !raw_text.is_empty() {
                                    ui.add_space(10.0);
                                }
                            }

                            if !raw_text.is_empty() {
                                ui.add(
                                    egui::Label::new(typo.text(
                                        TextRole::BodyLarge,
                                        raw_text,
                                        colors.on_surface,
                                    ))
                                    .wrap()
                                    .selectable(true),
                                );
                            }
                        });
                    });
            });
        }

        MessageRole::Assistant | MessageRole::System => {
            let gutter_w = 34.0;
            let body_w = (content_width - gutter_w).max(220.0);

            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;

                // Sol sütun: gerçek SVG'den üretilmiş pürüzsüz Gemini yıldızı
                ui.vertical(|ui| {
                    ui.set_width(gutter_w);
                    ui.add_space(2.0);
                    let (star_rect, _) =
                        ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                    paint_gemini_logo(ui.painter(), star_rect.center(), 21.0, gemini_logo);
                });

                ui.vertical(|ui| {
                    ui.set_width(body_w);

                    if matches!(msg.status, MessageStatus::Thinking) && msg.raw_content().is_empty()
                    {
                        let (pill_rect, _) = ui.allocate_exact_size(
                            Vec2::new(body_w.min(280.0), 34.0),
                            Sense::hover(),
                        );
                        luma_veil.paint(
                            ui,
                            pill_rect,
                            LumaVeilMode::ThinkingPill,
                            17.0,
                            theme_mode,
                            colors,
                            has_wgpu_pipeline,
                        );
                        let label = match active_elapsed_secs {
                            Some(s) => fmt_thinking_seconds(lang, s),
                            None => t(lang, TextKey::ThinkingEllipsis).to_owned(),
                        };
                        ui.painter().text(
                            pill_rect.left_center() + Vec2::new(14.0, 0.0),
                            Align2::LEFT_CENTER,
                            label,
                            typo.font_id(TextRole::BodyMedium),
                            colors.on_surface,
                        );
                        ui.add_space(8.0);
                    }

                    if !msg.attachments.is_empty() {
                        render_message_photo_grid(
                            ui,
                            &msg.attachments,
                            body_w,
                            registry,
                            lang,
                            colors,
                            typo,
                            actions,
                        );
                        ui.add_space(12.0);
                    }

                    if !msg.blocks().is_empty() {
                        let stream_fade = msg.stream_fade.is_active().then_some(&msg.stream_fade);
                        let md_actions = render_markdown_blocks(
                            ui,
                            &msg.id,
                            msg.blocks(),
                            lang,
                            colors,
                            typo,
                            md_cache,
                            matches!(msg.status, MessageStatus::Streaming),
                            stream_fade,
                        );
                        for act in md_actions {
                            actions.push(ChatViewAction::Markdown(act));
                        }
                    }

                    if let MessageStatus::Error(err) = &msg.status {
                        ui.add_space(8.0);
                        Frame::new()
                            .fill(colors.error_container)
                            .stroke(Stroke::NONE)
                            .corner_radius(CornerRadius::same(14))
                            .inner_margin(Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.label(typo.text(
                                    TextRole::BodyMedium,
                                    err,
                                    colors.on_error_container,
                                ));
                            });
                    }

                    if matches!(msg.status, MessageStatus::Stopped)
                        && msg.raw_content().trim().is_empty()
                    {
                        ui.add_space(3.0);
                        ui.label(typo.text(
                            TextRole::BodyMedium,
                            t(lang, TextKey::GenerationStopped),
                            colors.on_surface_muted,
                        ));
                    } else if !msg.status.is_active() && !msg.raw_content().trim().is_empty() {
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if icon_circle_button(
                                ui,
                                UiIcon::Copy,
                                30.0,
                                colors.on_surface_muted,
                                colors.surface_container_high,
                                None,
                                t(lang, TextKey::CopyResponseTooltip),
                            )
                            .clicked()
                            {
                                actions.push(ChatViewAction::CopyText(msg.raw_content().to_owned()));
                            }

                            if matches!(msg.status, MessageStatus::Stopped) {
                                ui.label(typo.text(
                                    TextRole::LabelSmall,
                                    t(lang, TextKey::Stopped),
                                    colors.on_surface_muted,
                                ));
                            } else if let Some(tps) = msg.tokens_per_sec {
                                ui.label(typo.text(
                                    TextRole::LabelSmall,
                                    fmt_tokens_per_sec(lang, tps),
                                    colors.on_surface_muted,
                                ));
                            }
                        });
                    }
                });
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_message_photo_grid(
    ui: &mut Ui,
    attachment_ids: &[AttachmentId],
    max_width: f32,
    registry: &AttachmentRegistry,
    lang: Lang,
    colors: &Md3Colors,
    typo: Md3Typography,
    actions: &mut Vec<ChatViewAction>,
) {
    if attachment_ids.is_empty() {
        return;
    }

    let gap = 8.0;
    let count = attachment_ids.len();

    if count == 1 {
        let id = attachment_ids[0];
        let aspect = registry
            .get(id)
            .map(|a| a.aspect_ratio())
            .unwrap_or(4.0 / 3.0);
        let tile_w = max_width.min(440.0);
        let tile_h = (tile_w / aspect).clamp(150.0, 340.0);
        render_single_photo_tile(
            ui,
            id,
            attachment_ids,
            Vec2::new(tile_w, tile_h),
            registry,
            lang,
            colors,
            typo,
            actions,
        );
        return;
    }

    let cols = if count == 2 || max_width < 520.0 {
        2
    } else {
        3
    };
    let tile_w = ((max_width - gap * (cols as f32 - 1.0)) / cols as f32).max(110.0);
    let tile_h = (tile_w * 0.78).clamp(120.0, 230.0);

    for (row_idx, row) in attachment_ids.chunks(cols).enumerate() {
        if row_idx > 0 {
            ui.add_space(gap);
        }
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for &att_id in row {
                render_single_photo_tile(
                    ui,
                    att_id,
                    attachment_ids,
                    Vec2::new(tile_w, tile_h),
                    registry,
                    lang,
                    colors,
                    typo,
                    actions,
                );
            }
        });
    }
}

/// Sohbet içi fotoğraf karosu: üzerinde hiçbir teknik rozet ("Yedek HTTP" vb.) göstermez.
#[allow(clippy::too_many_arguments)]
fn render_single_photo_tile(
    ui: &mut Ui,
    att_id: AttachmentId,
    sibling_ids: &[AttachmentId],
    tile_size: Vec2,
    registry: &AttachmentRegistry,
    lang: Lang,
    colors: &Md3Colors,
    typo: Md3Typography,
    actions: &mut Vec<ChatViewAction>,
) {
    let Some(item) = registry.get(att_id) else {
        return;
    };

    ui.vertical(|ui| {
        ui.set_width(tile_size.x);

        match &item.state {
            AttachmentState::Ready { texture, .. } => {
                let (rect, resp) = ui.allocate_exact_size(tile_size, Sense::click());
                paint_cover_image(ui, texture.id(), texture.resolution(), rect, 14.0);

                if resp.hovered() {
                    ui.painter().rect_stroke(
                        rect,
                        CornerRadius::same(14),
                        Stroke::new(1.5, colors.primary),
                        egui::StrokeKind::Inside,
                    );
                }

                if resp
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text(t(lang, TextKey::ClickToEnlarge))
                    .clicked()
                {
                    actions.push(ChatViewAction::OpenLightbox {
                        attachments: sibling_ids.to_vec(),
                        selected: att_id,
                    });
                }
            }

            AttachmentState::Queued
            | AttachmentState::Loading { .. }
            | AttachmentState::Evicted { .. } => {
                let (rect, _) = ui.allocate_exact_size(tile_size, Sense::hover());
                ui.painter()
                    .rect_filled(rect, CornerRadius::same(16), colors.surface_container);

                let spinner_rect = Rect::from_center_size(
                    rect.center() - Vec2::new(0.0, 12.0),
                    Vec2::splat(24.0),
                );
                ui.put(spinner_rect, egui::Spinner::new().color(colors.primary));

                ui.painter().text(
                    rect.center() + Vec2::new(0.0, 16.0),
                    Align2::CENTER_CENTER,
                    t(lang, TextKey::ImageLoading),
                    typo.font_id(TextRole::LabelSmall),
                    colors.on_surface_variant,
                );
            }

            AttachmentState::Failed {
                reason,
                attempts_made,
                can_retry,
            } => {
                Frame::new()
                    .fill(colors.error_container)
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(16))
                    .inner_margin(Margin::same(14))
                    .show(ui, |ui| {
                        ui.set_min_size(Vec2::new(
                            (tile_size.x - 28.0).max(80.0),
                            (tile_size.y - 28.0).max(80.0),
                        ));
                        ui.vertical_centered(|ui| {
                            ui.add_space(6.0);
                            ui.label(
                                typo.text(
                                    TextRole::BodyMedium,
                                    fmt_image_failed_attempts(lang, *attempts_made),
                                    colors.on_error_container,
                                )
                                .strong(),
                            );
                            ui.add_space(4.0);
                            ui.add(
                                egui::Label::new(typo.text(
                                    TextRole::LabelSmall,
                                    reason,
                                    colors.error,
                                ))
                                .wrap(),
                            );
                            if *can_retry {
                                ui.add_space(10.0);
                                let (r_rect, r_resp) =
                                    ui.allocate_exact_size(Vec2::new(104.0, 28.0), Sense::click());
                                ui.painter().rect_filled(
                                    r_rect,
                                    CornerRadius::same(14),
                                    Color32::from_rgba_unmultiplied(
                                        colors.error.r(),
                                        colors.error.g(),
                                        colors.error.b(),
                                        65,
                                    ),
                                );
                                ui.painter().text(
                                    r_rect.center(),
                                    Align2::CENTER_CENTER,
                                    t(lang, TextKey::Retry),
                                    typo.font_id(TextRole::LabelSmall),
                                    colors.on_error_container,
                                );
                                if r_resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                                    actions.push(ChatViewAction::RetryAttachment(att_id));
                                }
                            }
                        });
                    });
            }
        }
    });
}

/// En üst katmanda (`Order::Foreground`), tam ekran yoğun koyu opak perdeyle (`rgba(10,10,12,0.96)`)
/// alttaki sohbeti ve tüm alt-text/prompt metinlerini tamamen gizleyen sade Lightbox önizleyici.
pub fn render_lightbox(
    ctx: &egui::Context,
    lightbox: &mut LightboxState,
    registry: &AttachmentRegistry,
    lang: Lang,
    colors: &Md3Colors,
    typo: Md3Typography,
    actions: &mut Vec<ChatViewAction>,
) -> bool {
    let mut keep_open = true;

    if ctx.input(|i| i.key_pressed(Key::Escape)) {
        return false;
    }
    if ctx.input(|i| i.key_pressed(Key::ArrowLeft)) {
        lightbox.prev();
    }
    if ctx.input(|i| i.key_pressed(Key::ArrowRight)) {
        lightbox.next();
    }

    let screen = ctx.content_rect();
    let Some(att_id) = lightbox.current_id() else {
        return false;
    };
    let Some(item) = registry.get(att_id) else {
        return false;
    };

    egui::Area::new(egui::Id::unique("native_image_lightbox"))
        .order(Order::Foreground)
        .interactable(true)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            ui.set_min_size(screen.size());
            ui.set_max_size(screen.size());

            // 1. Tam ekran yoğun opak koyu perde (alttaki sohbet kesinlikle sızmaz)
            ui.painter().rect_filled(
                screen,
                0.0,
                Color32::from_rgba_unmultiplied(10, 10, 12, 245),
            );

            // Alttaki arayüze hiçbir tıklama / sürükleme / kaydırma geçişine izin vermeyen modal bariyer
            let backdrop_resp = ui.interact(
                screen,
                egui::Id::unique("lightbox_modal_barrier"),
                Sense::click_and_drag(),
            );

            // 2. Fotoğrafın çizileceği güvenli orta tuval (üst ve alt barlarla sıfır çakışma)
            let canvas_rect = Rect::from_min_max(
                Pos2::new(screen.left() + 68.0, screen.top() + 30.0),
                Pos2::new(screen.right() - 68.0, screen.bottom() - 88.0),
            );

            // Fare tekerleği ile yakınlaştırma / sürükle-kaydır / çift tıkla sıfırla
            let scroll_y = ctx.input(|i| i.smooth_scroll_delta.y);
            if scroll_y.abs() > 0.5 {
                let factor = if scroll_y > 0.0 { 1.12 } else { 0.89 };
                lightbox.zoom_by(factor);
            }
            if backdrop_resp.dragged() {
                lightbox.pan += backdrop_resp.drag_delta();
            }
            if backdrop_resp.double_clicked() {
                if (lightbox.zoom.target - 1.0).abs() < 0.05 {
                    lightbox.zoom.set_target(2.0);
                } else {
                    lightbox.reset_view();
                }
            }

            if let AttachmentState::Ready { texture, .. } = &item.state {
                let tex_size = texture.resolution_vec2();
                let fit_scale = (canvas_rect.width() / tex_size.x.max(1.0))
                    .min(canvas_rect.height() / tex_size.y.max(1.0))
                    .min(1.0);
                let display_size = tex_size * fit_scale * lightbox.zoom.value;
                let img_rect =
                    Rect::from_center_size(canvas_rect.center() + lightbox.pan, display_size);

                let clipped_painter = ui.painter().with_clip_rect(canvas_rect);
                clipped_painter.image(
                    texture.id(),
                    img_rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else {
                ui.painter().text(
                    canvas_rect.center(),
                    Align2::CENTER_CENTER,
                    t(lang, TextKey::ImagePreparing),
                    typo.font_id(TextRole::Title),
                    colors.on_surface_variant,
                );
            }

            // 3. Çoklu fotoğraf geçiş okları
            if lightbox.attachments.len() > 1 {
                let prev_rect = Rect::from_center_size(
                    Pos2::new(screen.left() + 34.0, canvas_rect.center().y),
                    Vec2::splat(42.0),
                );
                let next_rect = Rect::from_center_size(
                    Pos2::new(screen.right() - 34.0, canvas_rect.center().y),
                    Vec2::splat(42.0),
                );
                if ui
                    .put(
                        prev_rect,
                        egui::Button::new(typo.text(TextRole::Title, "‹", Color32::WHITE))
                            .fill(Color32::from_rgb(34, 36, 40))
                            .corner_radius(CornerRadius::same(21)),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
                {
                    lightbox.prev();
                }
                if ui
                    .put(
                        next_rect,
                        egui::Button::new(typo.text(TextRole::Title, "›", Color32::WHITE))
                            .fill(Color32::from_rgb(34, 36, 40))
                            .corner_radius(CornerRadius::same(21)),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
                {
                    lightbox.next();
                }
            }

            // 4. Alt kısımda sade, ortalanmış, prompt/alt-text içermeyen yüzen kontrol hapı
            let bar_w = if lightbox.attachments.len() > 1 {
                540.0_f32
            } else {
                490.0_f32
            }
            .min(screen.width() - 32.0);
            let bar_rect = Rect::from_center_size(
                pos2(screen.center().x, screen.bottom() - 42.0),
                Vec2::new(bar_w, 46.0),
            );

            ui.scope_builder(egui::UiBuilder::new().max_rect(bar_rect), |ui| {
                Frame::new()
                    .fill(Color32::from_rgb(30, 31, 32))
                    .stroke(Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 24)))
                    .corner_radius(CornerRadius::same(23))
                    .inner_margin(Margin::symmetric(16, 8))
                    .show(ui, |ui| {
                        ui.horizontal_centered(|ui| {
                            if lightbox.attachments.len() > 1 {
                                ui.label(typo.text(
                                    TextRole::LabelSmall,
                                    format!(
                                        "{} / {}",
                                        lightbox.current_index + 1,
                                        lightbox.attachments.len()
                                    ),
                                    colors.primary,
                                ));
                                ui.add_space(6.0);
                            }

                            if lightbox_pill_btn(ui, "−", typo, false) {
                                lightbox.zoom_by(0.8);
                            }
                            ui.label(typo.text(
                                TextRole::LabelSmall,
                                fmt_zoom_pct(lang, lightbox.zoom.value),
                                Color32::from_rgb(227, 227, 227),
                            ));
                            if lightbox_pill_btn(ui, "+", typo, false) {
                                lightbox.zoom_by(1.25);
                            }
                            if lightbox_pill_btn(ui, t(lang, TextKey::LightboxReset), typo, false) {
                                lightbox.reset_view();
                            }

                            ui.add_space(6.0);
                            if item.is_ready() {
                                if lightbox_pill_btn(ui, t(lang, TextKey::LightboxCopy), typo, false) {
                                    actions.push(ChatViewAction::CopyAttachmentToClipboard(att_id));
                                }
                                if lightbox_pill_btn(ui, t(lang, TextKey::LightboxSave), typo, false) {
                                    actions.push(ChatViewAction::SaveAttachmentToDisk(att_id));
                                }
                            }
                            if lightbox_pill_btn(ui, t(lang, TextKey::LightboxClose), typo, true) {
                                keep_open = false;
                            }
                        });
                    });
            });
        });

    keep_open
}

fn lightbox_pill_btn(ui: &mut Ui, label: &str, typo: Md3Typography, emphasize: bool) -> bool {
    let fill = if emphasize {
        Color32::from_rgb(56, 59, 64)
    } else {
        Color32::from_rgb(40, 42, 44)
    };
    let btn = egui::Button::new(typo.text(TextRole::LabelSmall, label, Color32::from_rgb(235, 237, 240)))
        .fill(fill)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(14));
    ui.add(btn).on_hover_cursor(CursorIcon::PointingHand).clicked()
}
