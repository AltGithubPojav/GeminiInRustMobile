//! Orijinal Google Gemini yüzen alt yazma kutusu (`Composer`).
//!
//! - Geniş yuvarlatılmış (`26px`) `#1E1F20` tek parça kart ve sabit açık zarif `LumaVeil` kenar ışığı.
//! - Aktif Gemini web oturumundan canlı çekilen gerçek model isimlerini (ör. Neon, Pro, Flash)
//!   hem yazma kutusundaki seçici butonunda hem de açılır menüde dinamik olarak gösterir.
//! - Bağımsız çoklu fotoğraf çip şeridi, sürükle-bırak ve pano yapıştırma (Ctrl+V).

use crate::backend::session::{LiveModelOption, ThinkingLevel};
use crate::state::attachment::{AttachmentId, AttachmentRegistry, AttachmentState};
use crate::ui::luma_veil::{LumaVeilController, LumaVeilMode, COMPOSER_HALO_PAD};
use crate::ui::theme::{
    icon_circle_button, paint_icon, Md3Colors, Md3Typography, TextRole, ThemeMode, UiIcon,
};
use crate::utils::i18n::{
    fmt_drop_photos, fmt_error_tooltip, fmt_photos_ready, t, Lang, TextKey,
};
use egui::{
    pos2, Align, Align2, Color32, CornerRadius, CursorIcon, Frame, Key, Layout, Margin, Modifiers,
    Order, Pos2, Rect, Sense, Stroke, TextEdit, Ui, Vec2,
};

#[derive(Debug, Clone)]
pub enum ComposerAction {
    SendMessage,
    StopGeneration,
    OpenFilePicker,
    PasteFromClipboard,
    RemoveAttachment(AttachmentId),
    RetryAttachment(AttachmentId),
    OpenLightbox {
        attachments: Vec<AttachmentId>,
        selected: AttachmentId,
    },
    SelectLiveModel(String),
    SelectThinkingLevel(ThinkingLevel),
    RefreshLiveModels,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ModelsUiStatus<'a> {
    pub syncing: bool,
    pub sync_error: Option<&'a str>,
    pub switching_model: Option<&'a str>,
    pub switching_thinking: bool,
    pub thinking_available: bool,
}

#[derive(Default)]
pub struct ComposerUiState {
    pub plus_menu_open: bool,
    pub plus_anchor: Option<Pos2>,
    pub model_menu_open: bool,
    pub model_anchor: Option<Pos2>,
    pub thinking_submenu_open: bool,
    /// Global kısayolla pencere öne getirildiğinde yazma kutusuna tek seferlik odak verir.
    pub request_focus: bool,
    /// Açılır menüler için 165 ms yumuşak ease-out açılış ilerlemeleri (`0.0..=1.0`, bitince 0 FPS uyku).
    pub plus_menu_anim: f32,
    pub model_menu_anim: f32,
    pub thinking_menu_anim: f32,
}

impl ComposerUiState {
    /// Açılır menülerin fade + hafif kayma animasyonlarını ilerletir; hedefe ulaşınca `false` döner.
    pub fn step_animations(&mut self, dt: f32, reduce_motion: bool) -> bool {
        const POPOVER_DURATION_SECS: f32 = 0.165;
        let step = if reduce_motion {
            1.0
        } else {
            dt.clamp(0.0005, 0.05) / POPOVER_DURATION_SECS
        };

        let mut animating = false;
        let advance = |open: bool, prog: &mut f32, moving: &mut bool| {
            if open {
                if *prog < 1.0 {
                    *prog = (*prog + step).min(1.0);
                    if *prog < 1.0 {
                        *moving = true;
                    }
                }
            } else {
                *prog = 0.0;
            }
        };

        advance(self.plus_menu_open, &mut self.plus_menu_anim, &mut animating);
        advance(
            self.model_menu_open,
            &mut self.model_menu_anim,
            &mut animating,
        );
        advance(
            self.model_menu_open && self.thinking_submenu_open,
            &mut self.thinking_menu_anim,
            &mut animating,
        );
        animating
    }

    pub fn is_animating(&self) -> bool {
        (self.plus_menu_open && self.plus_menu_anim < 1.0)
            || (self.model_menu_open && self.model_menu_anim < 1.0)
            || (self.model_menu_open && self.thinking_submenu_open && self.thinking_menu_anim < 1.0)
    }
}

fn ease_out_cubic(t: f32) -> f32 {
    let clamped = t.clamp(0.0, 1.0);
    1.0 - (1.0 - clamped).powi(3)
}

pub struct ComposerRenderResult {
    pub actions: Vec<ComposerAction>,
    pub focused: bool,
    pub hovered: bool,
    pub text_changed: bool,
    /// Yazma kutusunun kesin ekran dikdörtgeni (mavi arka plan ışığı ve yumuşak geçiş hizalaması için).
    pub card_rect: Rect,
}

#[allow(clippy::too_many_arguments)]
pub fn render_composer(
    ui: &mut Ui,
    text: &mut String,
    attachment_ids: &[AttachmentId],
    registry: &AttachmentRegistry,
    ui_state: &mut ComposerUiState,
    active_model_label: &str,
    models_status: ModelsUiStatus<'_>,
    max_column_width: f32,
    is_generating: bool,
    send_on_enter: bool,
    luma_veil: &LumaVeilController,
    has_wgpu_pipeline: bool,
    lang: Lang,
    theme_mode: ThemeMode,
    colors: &Md3Colors,
    typo: Md3Typography,
) -> ComposerRenderResult {
    let mut actions = Vec::new();
    let mut focused = false;
    let mut hovered = false;
    let mut text_changed = false;
    let mut card_rect = Rect::from_min_size(ui.cursor().min, Vec2::new(320.0, 104.0));

    let available_w = ui.available_width();
    let composer_width = (available_w - 40.0).clamp(320.0, max_column_width.min(820.0));
    let side_pad = ((available_w - composer_width) * 0.5).max(12.0);

    ui.horizontal(|ui| {
        ui.add_space(side_pad);

        ui.vertical(|ui| {
            ui.set_width(composer_width);

            // LumaVeil canlı parladığında alttaki statik gri kenarlığı yumuşat ki renkler tertemiz parlasın
            let glow_blend = (luma_veil.energy() / 0.85).clamp(0.0, 1.0);
            let static_border_alpha =
                ((colors.outline_variant.a() as f32) * (1.0 - 0.72 * glow_blend)).round() as u8;
            let border_color = Color32::from_rgba_unmultiplied(
                colors.outline_variant.r(),
                colors.outline_variant.g(),
                colors.outline_variant.b(),
                static_border_alpha,
            );

            let frame_resp = Frame::new()
                .fill(colors.surface_container)
                .stroke(Stroke::new(1.0, border_color))
                .corner_radius(CornerRadius::same(26))
                .shadow(egui::Shadow::NONE)
                .inner_margin(Margin {
                    left: 18,
                    right: 14,
                    top: 14,
                    bottom: 10,
                })
                .show(ui, |ui| {
                    ui.set_width((composer_width - 32.0).max(200.0));

                    if !attachment_ids.is_empty() {
                        render_attachment_chip_strip(
                            ui,
                            attachment_ids,
                            registry,
                            lang,
                            colors,
                            typo,
                            &mut actions,
                        );
                        ui.add_space(10.0);
                    }

                    let input_id = ui.make_persistent_id("gemini_composer_input");
                    let edit = TextEdit::multiline(text)
                        .id(input_id)
                        .frame(Frame::NONE)
                        .desired_rows(1)
                        .desired_width(ui.available_width())
                        .font(typo.font_id(TextRole::BodyLarge))
                        .hint_text(t(lang, TextKey::AskGeminiPlaceholder));

                    let edit_resp = egui::ScrollArea::vertical()
                        .id_salt("composer_input_scroll")
                        .max_height(152.0)
                        .show(ui, |ui| ui.add(edit))
                        .inner;

                    if ui_state.request_focus {
                        edit_resp.request_focus();
                        ui_state.request_focus = false;
                    }

                    if edit_resp.has_focus() {
                        focused = true;
                    }
                    if edit_resp.hovered() {
                        hovered = true;
                    }
                    if edit_resp.changed() {
                        text_changed = true;
                    }

                    if edit_resp.has_focus() && send_on_enter && !is_generating {
                        let enter_pressed =
                            ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
                        if enter_pressed && (!text.trim().is_empty() || !attachment_ids.is_empty())
                        {
                            actions.push(ComposerAction::SendMessage);
                        }
                    }

                    if edit_resp.has_focus() && !is_generating {
                        let ctrl_enter =
                            ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter));
                        if ctrl_enter && (!text.trim().is_empty() || !attachment_ids.is_empty()) {
                            actions.push(ComposerAction::SendMessage);
                        }
                    }

                    ui.add_space(10.0);

                    ui.horizontal(|ui| {
                        let plus_icon = if ui_state.plus_menu_open {
                            UiIcon::Close
                        } else {
                            UiIcon::Plus
                        };
                        let plus_active = if ui_state.plus_menu_open {
                            Some(colors.surface_container_high)
                        } else {
                            None
                        };
                        let plus_resp = icon_circle_button(
                            ui,
                            plus_icon,
                            36.0,
                            colors.on_surface,
                            colors.surface_container_high,
                            plus_active,
                            t(lang, TextKey::AttachFilesTooltip),
                        );
                        ui_state.plus_anchor = Some(plus_resp.rect.left_bottom());
                        if plus_resp.clicked() {
                            ui_state.plus_menu_open = !ui_state.plus_menu_open;
                            if ui_state.plus_menu_open {
                                ui_state.model_menu_open = false;
                                ui_state.thinking_submenu_open = false;
                            }
                        }

                        if !attachment_ids.is_empty() {
                            let ready_n = attachment_ids
                                .iter()
                                .filter(|id| {
                                    registry.get(**id).map(|a| a.is_ready()).unwrap_or(false)
                                })
                                .count();
                            let failed_n = attachment_ids
                                .iter()
                                .filter(|id| {
                                    registry.get(**id).map(|a| a.is_failed()).unwrap_or(false)
                                })
                                .count();
                            let pill_text =
                                fmt_photos_ready(lang, ready_n, attachment_ids.len(), failed_n);
                            let fg = if failed_n > 0 {
                                colors.error
                            } else {
                                colors.on_surface_variant
                            };
                            Frame::new()
                                .fill(colors.surface_container_high)
                                .stroke(Stroke::NONE)
                                .corner_radius(CornerRadius::same(16))
                                .inner_margin(Margin::symmetric(12, 6))
                                .show(ui, |ui| {
                                    ui.label(typo.text(TextRole::LabelSmall, pill_text, fg));
                                });
                        } else {
                            let paste_lbl = t(lang, TextKey::PasteImageLabel);
                            let paste_w =
                                (paste_lbl.chars().count() as f32 * 7.2 + 44.0).clamp(112.0, 168.0);
                            let (pill_rect, pill_resp) =
                                ui.allocate_exact_size(Vec2::new(paste_w, 32.0), Sense::click());
                            let pill_bg = if pill_resp.hovered() {
                                colors.surface_container_highest
                            } else {
                                colors.surface_container_high
                            };
                            ui.painter()
                                .rect_filled(pill_rect, CornerRadius::same(16), pill_bg);
                            paint_icon(
                                ui.painter(),
                                pos2(pill_rect.left() + 18.0, pill_rect.center().y),
                                15.0,
                                UiIcon::ClipboardImage,
                                colors.on_surface_variant,
                            );
                            ui.painter().text(
                                pos2(pill_rect.left() + 32.0, pill_rect.center().y),
                                Align2::LEFT_CENTER,
                                paste_lbl,
                                typo.font_id_medium(TextRole::LabelSmall),
                                colors.on_surface,
                            );
                            if pill_resp
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .on_hover_text(t(lang, TextKey::PasteImageTooltip))
                                .clicked()
                            {
                                actions.push(ComposerAction::PasteFromClipboard);
                            }
                        }

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if is_generating {
                                let (stop_rect, stop_resp) =
                                    ui.allocate_exact_size(Vec2::splat(36.0), Sense::click());
                                let bg = if stop_resp.hovered() {
                                    colors.surface_container_highest
                                } else {
                                    colors.surface_container_high
                                };
                                ui.painter().circle_filled(stop_rect.center(), 18.0, bg);
                                paint_icon(
                                    ui.painter(),
                                    stop_rect.center(),
                                    16.0,
                                    UiIcon::StopSquare,
                                    colors.on_surface,
                                );
                                if stop_resp
                                    .on_hover_cursor(CursorIcon::PointingHand)
                                    .on_hover_text(t(lang, TextKey::StopGenerationTooltip))
                                    .clicked()
                                {
                                    actions.push(ComposerAction::StopGeneration);
                                }
                            } else {
                                let has_ready_attachments = attachment_ids.iter().any(|id| {
                                    registry.get(*id).map(|a| a.is_ready()).unwrap_or(false)
                                });
                                let can_send = !text.trim().is_empty() || has_ready_attachments;

                                let (send_rect, send_resp) = ui.allocate_exact_size(
                                    Vec2::splat(36.0),
                                    if can_send {
                                        Sense::click()
                                    } else {
                                        Sense::hover()
                                    },
                                );
                                let (bg, icon_fg) = if can_send {
                                    let bg = if send_resp.hovered() {
                                        Color32::from_rgb(
                                            colors.primary.r().saturating_add(14),
                                            colors.primary.g().saturating_add(10),
                                            colors.primary.b(),
                                        )
                                    } else {
                                        colors.primary
                                    };
                                    (bg, colors.on_primary)
                                } else {
                                    (Color32::TRANSPARENT, colors.on_surface_muted)
                                };

                                if bg != Color32::TRANSPARENT {
                                    ui.painter().circle_filled(send_rect.center(), 18.0, bg);
                                }
                                paint_icon(
                                    ui.painter(),
                                    send_rect.center(),
                                    17.0,
                                    UiIcon::SendArrow,
                                    icon_fg,
                                );
                                if can_send
                                    && send_resp
                                        .on_hover_cursor(CursorIcon::PointingHand)
                                        .on_hover_text(t(lang, TextKey::SendTooltip))
                                        .clicked()
                                {
                                    actions.push(ComposerAction::SendMessage);
                                }
                            }

                            ui.add_space(4.0);

                            // Canlı Gemini model seçici butonu (ör. "Neon ∨", "Pro ∨", "Flash ∨")
                            let is_switching =
                                models_status.switching_model.is_some() || models_status.switching_thinking;
                            let shown_label = if is_switching {
                                t(lang, TextKey::ModelsSwitching)
                            } else if active_model_label.trim().is_empty() {
                                t(lang, TextKey::ModelFallbackLabel)
                            } else {
                                active_model_label.trim()
                            };
                            let pill_w =
                                (shown_label.chars().count() as f32 * 8.2 + 34.0).clamp(68.0, 190.0);
                            let (m_rect, m_resp) =
                                ui.allocate_exact_size(Vec2::new(pill_w, 34.0), Sense::click());
                            let m_bg = if ui_state.model_menu_open || m_resp.hovered() {
                                colors.surface_container_high
                            } else {
                                Color32::TRANSPARENT
                            };
                            if m_bg != Color32::TRANSPARENT {
                                ui.painter()
                                    .rect_filled(m_rect, CornerRadius::same(17), m_bg);
                            }
                            ui.painter().text(
                                pos2(m_rect.left() + 12.0, m_rect.center().y),
                                Align2::LEFT_CENTER,
                                truncate_name(shown_label, 18),
                                typo.font_id_medium(TextRole::BodyMedium),
                                if is_switching {
                                    colors.primary
                                } else {
                                    colors.on_surface
                                },
                            );
                            paint_icon(
                                ui.painter(),
                                pos2(m_rect.right() - 14.0, m_rect.center().y + 1.0),
                                12.0,
                                UiIcon::ChevronDown,
                                colors.on_surface_variant,
                            );

                            ui_state.model_anchor = Some(m_rect.right_top());
                            if m_resp
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .on_hover_text(t(lang, TextKey::ModelPickerTooltip))
                                .clicked()
                            {
                                ui_state.model_menu_open = !ui_state.model_menu_open;
                                ui_state.thinking_submenu_open = false;
                                if ui_state.model_menu_open {
                                    ui_state.plus_menu_open = false;
                                    actions.push(ComposerAction::RefreshLiveModels);
                                }
                            }
                        });
                    });
                });

            card_rect = frame_resp.response.rect;
            if frame_resp.response.hovered() {
                hovered = true;
            }

            let halo_rect = frame_resp.response.rect.expand(COMPOSER_HALO_PAD);
            if luma_veil.is_awake() {
                luma_veil.paint(
                    ui,
                    halo_rect,
                    LumaVeilMode::ComposerBorder,
                    26.0,
                    theme_mode,
                    colors,
                    has_wgpu_pipeline,
                );
            }
        });
    });

    ComposerRenderResult {
        actions,
        focused,
        hovered,
        text_changed,
        card_rect,
    }
}

/// `+` ekleme menüsü ve dinamik canlı Model & Düşünme Düzeyi açılır menülerini çizer.
#[allow(clippy::too_many_arguments)]
pub fn render_composer_popovers(
    ctx: &egui::Context,
    ui_state: &mut ComposerUiState,
    live_models: &[LiveModelOption],
    active_model_name: &str,
    thinking_level: ThinkingLevel,
    models_status: ModelsUiStatus<'_>,
    lang: Lang,
    colors: &Md3Colors,
    typo: Md3Typography,
    actions: &mut Vec<ComposerAction>,
) {
    let screen = ctx.content_rect();

    // 1. (+) Dosya ve Fotoğraf Ekleme Menüsü (yalnızca ekleme araçları)
    if ui_state.plus_menu_open {
        let menu_w = 268.0;
        let menu_h = 98.0;
        let anchor = ui_state
            .plus_anchor
            .unwrap_or(pos2(screen.center().x - 200.0, screen.bottom() - 80.0));
        let open_below = anchor.y + menu_h + 16.0 < screen.bottom();
        let eased = ease_out_cubic(ui_state.plus_menu_anim);
        let slide_y = if open_below {
            -(1.0 - eased) * 7.0
        } else {
            (1.0 - eased) * 7.0
        };
        let pos = pos2(
            anchor.x.clamp(12.0, (screen.right() - menu_w - 12.0).max(12.0)),
            (if open_below {
                anchor.y + 8.0
            } else {
                (anchor.y - 36.0 - menu_h - 8.0).max(12.0)
            }) + slide_y,
        );

        let resp = egui::Area::new(egui::Id::unique("composer_plus_popover"))
            .order(Order::Foreground)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                if eased < 0.999 {
                    ui.multiply_opacity(0.18 + 0.82 * eased);
                }
                Frame::new()
                    .fill(colors.surface_container)
                    .stroke(Stroke::new(1.0, colors.outline_variant))
                    .corner_radius(CornerRadius::same(18))
                    .shadow(egui::Shadow {
                        offset: [0, 8],
                        blur: 24,
                        spread: 0,
                        color: Color32::from_black_alpha(130),
                    })
                    .inner_margin(Margin::symmetric(8, 8))
                    .show(ui, |ui| {
                        ui.set_width(menu_w - 16.0);

                        if popover_item(
                            ui,
                            UiIcon::Paperclip,
                            t(lang, TextKey::UploadFileOrPhoto),
                            colors,
                            typo,
                        ) {
                            actions.push(ComposerAction::OpenFilePicker);
                            ui_state.plus_menu_open = false;
                        }
                        if popover_item(
                            ui,
                            UiIcon::ClipboardImage,
                            t(lang, TextKey::PastePhotoFromClipboard),
                            colors,
                            typo,
                        ) {
                            actions.push(ComposerAction::PasteFromClipboard);
                            ui_state.plus_menu_open = false;
                        }
                    });
            });

        if ctx.input(|i| i.pointer.any_click()) {
            if let Some(p) = ctx.input(|i| i.pointer.interact_pos()) {
                let trigger =
                    Rect::from_min_size(pos2(anchor.x, anchor.y - 36.0), Vec2::splat(36.0));
                if !resp.response.rect.contains(p) && !trigger.contains(p) {
                    ui_state.plus_menu_open = false;
                }
            }
        }
    }

    // 2. Canlı Dinamik Model Seçici & Düşünme Düzeyi Menüsü
    if ui_state.model_menu_open {
        let row_count = live_models.len().clamp(1, 7) as f32;
        let has_sync_err = live_models.is_empty() && models_status.sync_error.is_some();
        let menu_w = if has_sync_err { 356.0 } else { 286.0 };
        let menu_h = if has_sync_err {
            190.0
        } else {
            row_count * 54.0 + 78.0
        };
        let anchor = ui_state
            .model_anchor
            .unwrap_or(pos2(screen.center().x + 260.0, screen.bottom() - 80.0));
        let model_eased = ease_out_cubic(ui_state.model_menu_anim);
        let model_slide_y = (1.0 - model_eased) * 7.0;
        let pos = pos2(
            (anchor.x - menu_w).clamp(12.0, (screen.right() - menu_w - 12.0).max(12.0)),
            (anchor.y - menu_h - 10.0).clamp(12.0, (screen.bottom() - menu_h - 12.0).max(12.0))
                + model_slide_y,
        );

        let main_resp = egui::Area::new(egui::Id::unique("composer_model_popover"))
            .order(Order::Foreground)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                if model_eased < 0.999 {
                    ui.multiply_opacity(0.18 + 0.82 * model_eased);
                }
                Frame::new()
                    .fill(colors.surface_container)
                    .stroke(Stroke::new(1.0, colors.outline_variant))
                    .corner_radius(CornerRadius::same(18))
                    .shadow(egui::Shadow {
                        offset: [0, 8],
                        blur: 26,
                        spread: 0,
                        color: Color32::from_black_alpha(135),
                    })
                    .inner_margin(Margin::symmetric(8, 10))
                    .show(ui, |ui| {
                        ui.set_width(menu_w - 16.0);

                        if live_models.is_empty() {
                            if let Some(err_reason) = models_status.sync_error {
                                let title_txt = t(lang, TextKey::ModelsSyncFailedTitle);
                                let card_id = ui.make_persistent_id("models_sync_err_card");
                                let hovered = ui.memory(|m| {
                                    m.data.get_temp::<bool>(card_id).unwrap_or(false)
                                });
                                let card_resp = Frame::new()
                                    .fill(if hovered {
                                        colors.surface_container_high
                                    } else {
                                        Color32::TRANSPARENT
                                    })
                                    .corner_radius(CornerRadius::same(12))
                                    .inner_margin(Margin::symmetric(12, 10))
                                    .show(ui, |ui| {
                                        ui.set_width((menu_w - 40.0).max(180.0));
                                        ui.spacing_mut().item_spacing.y = 4.0;
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(title_txt)
                                                    .font(typo.font_id_medium(TextRole::BodyMedium))
                                                    .color(colors.error),
                                            )
                                            .selectable(false)
                                            .wrap(),
                                        );
                                        let trimmed_err = err_reason.trim();
                                        if !trimmed_err.is_empty()
                                            && !trimmed_err.eq_ignore_ascii_case(title_txt)
                                        {
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(truncate_name(
                                                        trimmed_err,
                                                        240,
                                                    ))
                                                    .font(typo.font_id(TextRole::LabelSmall))
                                                    .color(colors.on_surface_muted),
                                                )
                                                .selectable(false)
                                                .wrap(),
                                            );
                                        }
                                        ui.add_space(2.0);
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(t(
                                                    lang,
                                                    TextKey::ClickToRefresh,
                                                ))
                                                .font(typo.font_id_medium(TextRole::LabelSmall))
                                                .color(colors.primary),
                                            )
                                            .selectable(false),
                                        );
                                    });
                                let interact = ui
                                    .interact(
                                        card_resp.response.rect,
                                        card_id,
                                        Sense::click(),
                                    )
                                    .on_hover_cursor(CursorIcon::PointingHand);
                                ui.memory_mut(|m| {
                                    m.data.insert_temp(card_id, interact.hovered());
                                });
                                if interact.clicked() {
                                    actions.push(ComposerAction::RefreshLiveModels);
                                }
                            } else {
                                let (r, resp) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), 54.0),
                                    Sense::click(),
                                );
                                if resp.hovered() {
                                    ui.painter().rect_filled(
                                        r,
                                        CornerRadius::same(12),
                                        colors.surface_container_high,
                                    );
                                }
                                if models_status.syncing {
                                    let sp_rect = Rect::from_center_size(
                                        pos2(r.left() + 20.0, r.center().y),
                                        Vec2::splat(16.0),
                                    );
                                    ui.put(sp_rect, egui::Spinner::new().color(colors.primary));
                                }
                                let text_x = if models_status.syncing {
                                    r.left() + 36.0
                                } else {
                                    r.left() + 16.0
                                };
                                ui.painter().text(
                                    pos2(text_x, r.center().y - 9.0),
                                    Align2::LEFT_CENTER,
                                    t(lang, TextKey::LiveModelsSyncing),
                                    typo.font_id(TextRole::BodyMedium),
                                    colors.on_surface_variant,
                                );
                                ui.painter().text(
                                    pos2(text_x, r.center().y + 10.0),
                                    Align2::LEFT_CENTER,
                                    t(lang, TextKey::ClickToRefresh),
                                    typo.font_id(TextRole::LabelSmall),
                                    colors.primary,
                                );
                                if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                                    actions.push(ComposerAction::RefreshLiveModels);
                                }
                            }
                        } else {
                            for model in live_models {
                                let is_sel = model.selected
                                    || (!active_model_name.is_empty()
                                        && model
                                            .short_name
                                            .eq_ignore_ascii_case(active_model_name));
                                let is_pending_this = models_status
                                    .switching_model
                                    .map(|m| m.eq_ignore_ascii_case(&model.short_name))
                                    .unwrap_or(false);
                                let sub_display = if is_pending_this {
                                    t(lang, TextKey::ModelsSwitching)
                                } else {
                                    model.subtitle.as_str()
                                };
                                if two_line_choice_row(
                                    ui,
                                    &model.title,
                                    sub_display,
                                    is_sel,
                                    model.locked,
                                    colors,
                                    typo,
                                ) && !model.locked
                                    && models_status.switching_model.is_none()
                                {
                                    actions.push(ComposerAction::SelectLiveModel(
                                        model.short_name.clone(),
                                    ));
                                    ui_state.model_menu_open = false;
                                    ui_state.thinking_submenu_open = false;
                                }
                            }
                        }

                        ui.add_space(6.0);
                        let (sep_rect, _) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), 1.0),
                            Sense::hover(),
                        );
                        ui.painter()
                            .rect_filled(sep_rect, 0.0, colors.outline_variant);
                        ui.add_space(6.0);

                        let thinking_interactive =
                            live_models.is_empty() || models_status.thinking_available;
                        let (t_rect, t_resp) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), 38.0),
                            if thinking_interactive {
                                Sense::click()
                            } else {
                                Sense::hover()
                            },
                        );
                        let t_bg = if thinking_interactive
                            && (ui_state.thinking_submenu_open || t_resp.hovered())
                        {
                            colors.surface_container_high
                        } else {
                            Color32::TRANSPARENT
                        };
                        if t_bg != Color32::TRANSPARENT {
                            ui.painter()
                                .rect_filled(t_rect, CornerRadius::same(12), t_bg);
                        }
                        ui.painter().text(
                            pos2(t_rect.left() + 14.0, t_rect.center().y),
                            Align2::LEFT_CENTER,
                            t(lang, TextKey::ThinkingLevel),
                            typo.font_id_medium(TextRole::BodyMedium),
                            if thinking_interactive {
                                colors.on_surface
                            } else {
                                colors.on_surface_muted
                            },
                        );
                        let right_lbl = if models_status.switching_thinking {
                            t(lang, TextKey::ModelsSwitching)
                        } else if !thinking_interactive {
                            t(lang, TextKey::ThinkingLevelUnavailable)
                        } else {
                            thinking_level.title(lang)
                        };
                        ui.painter().text(
                            pos2(t_rect.right() - 26.0, t_rect.center().y),
                            Align2::RIGHT_CENTER,
                            truncate_name(right_lbl, 20),
                            typo.font_id(TextRole::LabelSmall),
                            if models_status.switching_thinking {
                                colors.primary
                            } else {
                                colors.on_surface_muted
                            },
                        );
                        if thinking_interactive {
                            paint_icon(
                                ui.painter(),
                                pos2(t_rect.right() - 12.0, t_rect.center().y),
                                12.0,
                                UiIcon::ChevronRight,
                                colors.on_surface_muted,
                            );
                            if t_resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                                ui_state.thinking_submenu_open = !ui_state.thinking_submenu_open;
                            }
                        }
                    });
            });

        let mut sub_rect_opt = None;
        if ui_state.thinking_submenu_open {
            let sub_w = 196.0;
            let sub_h = 186.0;
            let sub_eased = ease_out_cubic(ui_state.thinking_menu_anim);
            let sub_slide_x = (1.0 - sub_eased) * -6.0;
            let sub_x = if pos.x + menu_w + 8.0 + sub_w < screen.right() {
                pos.x + menu_w + 8.0 + sub_slide_x
            } else {
                (pos.x - sub_w - 8.0).max(12.0) - sub_slide_x
            };
            let sub_y = (pos.y + menu_h - sub_h)
                .clamp(12.0, (screen.bottom() - sub_h - 12.0).max(12.0));

            let sub_resp = egui::Area::new(egui::Id::unique("composer_thinking_subpopover"))
                .order(Order::Foreground)
                .fixed_pos(pos2(sub_x, sub_y))
                .show(ctx, |ui| {
                    if sub_eased < 0.999 {
                        ui.multiply_opacity(0.18 + 0.82 * sub_eased);
                    }
                    Frame::new()
                        .fill(colors.surface_container)
                        .stroke(Stroke::new(1.0, colors.outline_variant))
                        .corner_radius(CornerRadius::same(18))
                        .shadow(egui::Shadow {
                            offset: [0, 8],
                            blur: 24,
                            spread: 0,
                            color: Color32::from_black_alpha(135),
                        })
                        .inner_margin(Margin::symmetric(8, 10))
                        .show(ui, |ui| {
                            ui.set_width(sub_w - 16.0);
                            for lvl in [
                                ThinkingLevel::Low,
                                ThinkingLevel::Medium,
                                ThinkingLevel::High,
                            ] {
                                if two_line_choice_row(
                                    ui,
                                    lvl.title(lang),
                                    lvl.subtitle(lang),
                                    lvl == thinking_level,
                                    false,
                                    colors,
                                    typo,
                                ) {
                                    actions.push(ComposerAction::SelectThinkingLevel(lvl));
                                    ui_state.thinking_submenu_open = false;
                                    ui_state.model_menu_open = false;
                                }
                            }
                        });
                });
            sub_rect_opt = Some(sub_resp.response.rect);
        }

        if ctx.input(|i| i.pointer.any_click()) {
            if let Some(p) = ctx.input(|i| i.pointer.interact_pos()) {
                let trigger =
                    Rect::from_min_size(pos2(anchor.x - 140.0, anchor.y), Vec2::new(140.0, 34.0));
                let in_sub = sub_rect_opt.map(|r| r.contains(p)).unwrap_or(false);
                if !main_resp.response.rect.contains(p) && !in_sub && !trigger.contains(p) {
                    ui_state.model_menu_open = false;
                    ui_state.thinking_submenu_open = false;
                }
            }
        }
    }
}

fn popover_item(
    ui: &mut Ui,
    icon: UiIcon,
    label: &str,
    colors: &Md3Colors,
    typo: Md3Typography,
) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 38.0), Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(12), colors.surface_container_high);
    }
    paint_icon(
        ui.painter(),
        pos2(rect.left() + 18.0, rect.center().y),
        16.0,
        icon,
        colors.on_surface_variant,
    );
    ui.painter().text(
        pos2(rect.left() + 40.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        typo.font_id_medium(TextRole::BodyMedium),
        colors.on_surface,
    );
    resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

fn two_line_choice_row(
    ui: &mut Ui,
    title: &str,
    subtitle: &str,
    selected: bool,
    locked: bool,
    colors: &Md3Colors,
    typo: Md3Typography,
) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 54.0), Sense::click());
    if resp.hovered() && !locked {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(12), colors.surface_container_high);
    }
    if selected {
        paint_icon(
            ui.painter(),
            pos2(rect.left() + 16.0, rect.center().y),
            15.0,
            UiIcon::Check,
            colors.primary,
        );
    } else if locked {
        // Kilitli üst plan modeli göstergesi
        let lock_c = pos2(rect.left() + 16.0, rect.center().y);
        let body = Rect::from_center_size(lock_c + Vec2::new(0.0, 2.0), Vec2::new(10.0, 8.0));
        ui.painter().rect_stroke(
            body,
            CornerRadius::same(2),
            Stroke::new(1.3, colors.on_surface_muted),
            egui::StrokeKind::Middle,
        );
        ui.painter().circle_stroke(
            lock_c - Vec2::new(0.0, 3.0),
            3.2,
            Stroke::new(1.3, colors.on_surface_muted),
        );
    }

    let title_color = if locked {
        colors.on_surface_muted
    } else {
        colors.on_surface
    };
    let has_distinct_subtitle =
        !subtitle.trim().is_empty() && !subtitle.trim().eq_ignore_ascii_case(title.trim());

    if has_distinct_subtitle {
        ui.painter().text(
            pos2(rect.left() + 34.0, rect.center().y - 9.0),
            Align2::LEFT_CENTER,
            truncate_name(title, 30),
            typo.font_id_medium(TextRole::BodyMedium),
            title_color,
        );
        ui.painter().text(
            pos2(rect.left() + 34.0, rect.center().y + 10.0),
            Align2::LEFT_CENTER,
            truncate_name(subtitle, 34),
            typo.font_id(TextRole::LabelSmall),
            colors.on_surface_muted,
        );
    } else {
        ui.painter().text(
            pos2(rect.left() + 34.0, rect.center().y),
            Align2::LEFT_CENTER,
            truncate_name(title, 30),
            typo.font_id_medium(TextRole::BodyMedium),
            title_color,
        );
    }

    if locked {
        false
    } else {
        resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
    }
}

fn render_attachment_chip_strip(
    ui: &mut Ui,
    attachment_ids: &[AttachmentId],
    registry: &AttachmentRegistry,
    lang: Lang,
    colors: &Md3Colors,
    typo: Md3Typography,
    actions: &mut Vec<ComposerAction>,
) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);

        for &att_id in attachment_ids {
            let Some(item) = registry.get(att_id) else {
                continue;
            };

            let chip_fill = match &item.state {
                AttachmentState::Failed { .. } => colors.error_container,
                _ => colors.surface_container_high,
            };

            Frame::new()
                .fill(chip_fill)
                .stroke(Stroke::NONE)
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let thumb_size = Vec2::splat(40.0);
                        match &item.state {
                            AttachmentState::Ready { texture, .. } => {
                                let (rect, resp) =
                                    ui.allocate_exact_size(thumb_size, Sense::click());
                                paint_cover_image(ui, texture.id(), texture.resolution(), rect, 8.0);
                                if resp
                                    .on_hover_cursor(CursorIcon::PointingHand)
                                    .on_hover_text(t(lang, TextKey::ClickToEnlarge))
                                    .clicked()
                                {
                                    actions.push(ComposerAction::OpenLightbox {
                                        attachments: attachment_ids.to_vec(),
                                        selected: att_id,
                                    });
                                }
                            }
                            AttachmentState::Queued
                            | AttachmentState::Loading { .. }
                            | AttachmentState::Evicted { .. } => {
                                let (rect, _) =
                                    ui.allocate_exact_size(thumb_size, Sense::hover());
                                ui.painter().rect_filled(
                                    rect,
                                    CornerRadius::same(8),
                                    colors.surface,
                                );
                                ui.put(
                                    rect.shrink(10.0),
                                    egui::Spinner::new().color(colors.primary),
                                );
                            }
                            AttachmentState::Failed { .. } => {
                                let (rect, _) =
                                    ui.allocate_exact_size(thumb_size, Sense::hover());
                                ui.painter().rect_filled(
                                    rect,
                                    CornerRadius::same(8),
                                    Color32::from_rgba_unmultiplied(
                                        colors.error.r(),
                                        colors.error.g(),
                                        colors.error.b(),
                                        38,
                                    ),
                                );
                                ui.painter().text(
                                    rect.center(),
                                    Align2::CENTER_CENTER,
                                    "!",
                                    typo.font_id(TextRole::Title),
                                    colors.error,
                                );
                            }
                        }

                        ui.vertical(|ui| {
                            ui.set_max_width(136.0);
                            let name_color = if item.is_failed() {
                                colors.on_error_container
                            } else {
                                colors.on_surface
                            };
                            ui.add(
                                egui::Label::new(typo.text(
                                    TextRole::LabelSmall,
                                    truncate_name(&item.display_name, 18),
                                    name_color,
                                ))
                                .truncate(),
                            );

                            let sub_color = if item.is_failed() {
                                colors.error
                            } else {
                                colors.on_surface_muted
                            };
                            ui.add(
                                egui::Label::new(typo.text(
                                    TextRole::LabelSmall,
                                    truncate_name(&item.status_text(lang), 22),
                                    sub_color,
                                ))
                                .truncate(),
                            );

                            if let AttachmentState::Loading {
                                progress: Some(p), ..
                            } = &item.state
                            {
                                let (bar_rect, _) =
                                    ui.allocate_exact_size(Vec2::new(108.0, 3.0), Sense::hover());
                                ui.painter().rect_filled(
                                    bar_rect,
                                    CornerRadius::same(2),
                                    colors.surface,
                                );
                                let fill_w = bar_rect.width() * p.clamp(0.05, 1.0);
                                let fill_rect = Rect::from_min_size(
                                    bar_rect.min,
                                    Vec2::new(fill_w, bar_rect.height()),
                                );
                                ui.painter().rect_filled(
                                    fill_rect,
                                    CornerRadius::same(2),
                                    colors.primary,
                                );
                            }
                        });

                        if let AttachmentState::Failed {
                            can_retry: true,
                            reason,
                            ..
                        } = &item.state
                        {
                            let (r_rect, r_resp) =
                                ui.allocate_exact_size(Vec2::new(72.0, 24.0), Sense::click());
                            ui.painter().rect_filled(
                                r_rect,
                                CornerRadius::same(12),
                                Color32::from_rgba_unmultiplied(
                                    colors.error.r(),
                                    colors.error.g(),
                                    colors.error.b(),
                                    55,
                                ),
                            );
                            ui.painter().text(
                                r_rect.center(),
                                Align2::CENTER_CENTER,
                                t(lang, TextKey::Retry),
                                typo.font_id(TextRole::LabelSmall),
                                colors.on_error_container,
                            );
                            if r_resp
                                .on_hover_text(fmt_error_tooltip(lang, reason))
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .clicked()
                            {
                                actions.push(ComposerAction::RetryAttachment(att_id));
                            }
                        }

                        if icon_circle_button(
                            ui,
                            UiIcon::Close,
                            24.0,
                            colors.on_surface_muted,
                            colors.surface_container_highest,
                            None,
                            t(lang, TextKey::RemovePhotoTooltip),
                        )
                        .clicked()
                        {
                            actions.push(ComposerAction::RemoveAttachment(att_id));
                        }
                    });
                });
        }
    });
}

pub fn paint_cover_image(
    ui: &Ui,
    texture_id: egui::TextureId,
    tex_size: [usize; 2],
    rect: Rect,
    corner_radius: f32,
) {
    let tex_w = tex_size[0].max(1) as f32;
    let tex_h = tex_size[1].max(1) as f32;
    let tex_aspect = tex_w / tex_h;
    let dst_aspect = (rect.width() / rect.height().max(1.0)).max(0.01);

    let uv = if tex_aspect > dst_aspect {
        let keep = dst_aspect / tex_aspect;
        let pad = (1.0 - keep) * 0.5;
        Rect::from_min_max(pos2(pad, 0.0), pos2(1.0 - pad, 1.0))
    } else {
        let keep = tex_aspect / dst_aspect;
        let pad = (1.0 - keep) * 0.5;
        Rect::from_min_max(pos2(0.0, pad), pos2(1.0, 1.0 - pad))
    };

    let mut mesh = egui::Mesh::with_texture(texture_id);
    mesh.add_rect_with_uv(rect, uv, Color32::WHITE);
    ui.painter().add(egui::Shape::mesh(mesh));

    let _ = corner_radius;
}

pub fn render_drag_drop_overlay(
    ctx: &egui::Context,
    lang: Lang,
    colors: &Md3Colors,
    typo: Md3Typography,
    file_count: usize,
) {
    let screen_rect = ctx.content_rect();
    egui::Area::new(egui::Id::unique("drag_drop_overlay"))
        .order(Order::Foreground)
        .fixed_pos(screen_rect.min)
        .show(ctx, |ui| {
            ui.set_min_size(screen_rect.size());
            ui.painter().rect_filled(
                screen_rect,
                0.0,
                Color32::from_rgba_unmultiplied(15, 16, 20, 185),
            );

            let card_size = Vec2::new(400.0, 144.0);
            let card_rect = Rect::from_center_size(screen_rect.center(), card_size);
            ui.painter()
                .rect_filled(card_rect, CornerRadius::same(24), colors.surface_container);
            ui.painter().rect_stroke(
                card_rect,
                CornerRadius::same(24),
                Stroke::new(1.5, colors.primary),
                egui::StrokeKind::Inside,
            );

            let label = fmt_drop_photos(lang, file_count);
            ui.painter().text(
                card_rect.center() - Vec2::new(0.0, 12.0),
                Align2::CENTER_CENTER,
                label,
                typo.font_id(TextRole::Title),
                colors.on_surface,
            );
            ui.painter().text(
                card_rect.center() + Vec2::new(0.0, 18.0),
                Align2::CENTER_CENTER,
                t(lang, TextKey::SupportedFormatsHint),
                typo.font_id(TextRole::BodyMedium),
                colors.on_surface_variant,
            );
        });
}

fn truncate_name(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}
