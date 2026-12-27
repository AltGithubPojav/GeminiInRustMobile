//! Orijinal Google Gemini sol menüsü (sidebar).
//!
//! - Yüzey `#1E1F20`, kenarlık sıfır.
//! - Üstte gerçek SVG'den rasterize edilmiş pürüzsüz Gemini logosu + "Gemini".
//! - Sohbet başlıkları orijinalindeki gibi net parlak beyaz (`#E3E3E3` / seçili & hover `#FFFFFF`).
//! - Sol alt köşede gerçek kullanıcı adı, yuvarlak keskin Google profil fotoğrafı ve abonelik
//!   durumu (`Pro` / `Ultra` / `Ücretsiz`); sağdaki dişli çark doğrudan modern sekmeli Ayarlar'ı açar.

use crate::backend::session::{SubscriptionTier, UserProfile};
use crate::backend::webview_bridge::BridgeStatus;
use crate::state::chat_state::ChatState;
use crate::ui::theme::{
    icon_circle_button, paint_gemini_logo, paint_icon, Md3Colors, Md3Typography, TextRole,
    ThemeMode, UiIcon,
};
use crate::utils::i18n::{t, Lang, TextKey};
use egui::{
    pos2, Align, Align2, Color32, CornerRadius, CursorIcon, Frame, Layout, Margin, Pos2, Rect,
    ScrollArea, Sense, Stroke, TextEdit, TextureHandle, Ui, Vec2,
};

#[derive(Debug, Clone)]
pub enum SidebarAction {
    NewChat,
    SelectConversation(String),
    TogglePin(String),
    DeleteConversation(String),
    LoadMoreConversations,
    OpenSettings,
    ToggleAuthWindow,
    SyncAll,
    CollapseSidebar,
}

#[derive(Default)]
pub struct SidebarUiState {
    pub search_open: bool,
    pub pinned_only: bool,
}

#[allow(clippy::too_many_arguments)]
pub fn render_sidebar(
    ui: &mut Ui,
    chat: &mut ChatState,
    ui_state: &mut SidebarUiState,
    bridge_status: &BridgeStatus,
    profile: Option<&UserProfile>,
    avatar_texture: Option<&TextureHandle>,
    gemini_logo: Option<&TextureHandle>,
    lang: Lang,
    theme_mode: ThemeMode,
    colors: &Md3Colors,
    typo: Md3Typography,
) -> Vec<SidebarAction> {
    let mut actions = Vec::new();
    let full_w = ui.available_width();

    ui.set_min_height(ui.available_height());
    ui.vertical(|ui| {
        ui.add_space(4.0);

        // 1. Üst satır: Gerçek SVG Gemini logosu + başlık + dairesel Arama & Daralt ikonları
        ui.horizontal(|ui| {
            let (spark_rect, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
            paint_gemini_logo(ui.painter(), spark_rect.center(), 21.0, gemini_logo);
            ui.add_space(4.0);
            ui.label(typo.text_medium(TextRole::Title, "Gemini", colors.on_surface));

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_circle_button(
                    ui,
                    UiIcon::SideNav,
                    36.0,
                    colors.on_surface_muted,
                    colors.surface_container_high,
                    None,
                    t(lang, TextKey::CollapseSidebarTooltip),
                )
                .clicked()
                {
                    actions.push(SidebarAction::CollapseSidebar);
                }

                let search_active = if ui_state.search_open {
                    Some(colors.surface_container_high)
                } else {
                    None
                };
                if icon_circle_button(
                    ui,
                    UiIcon::Search,
                    36.0,
                    if ui_state.search_open {
                        colors.on_surface
                    } else {
                        colors.on_surface_muted
                    },
                    colors.surface_container_high,
                    search_active,
                    t(lang, TextKey::SearchChatsTooltip),
                )
                .clicked()
                {
                    ui_state.search_open = !ui_state.search_open;
                    if !ui_state.search_open {
                        chat.search_query.clear();
                    }
                }
            });
        });

        ui.add_space(10.0);

        if ui_state.search_open {
            Frame::new()
                .fill(colors.surface)
                .stroke(Stroke::NONE)
                .corner_radius(CornerRadius::same(18))
                .inner_margin(Margin::symmetric(12, 7))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (icon_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                        paint_icon(
                            ui.painter(),
                            icon_rect.center(),
                            14.0,
                            UiIcon::Search,
                            colors.on_surface_muted,
                        );
                        ui.add_space(4.0);
                        ui.add(
                            TextEdit::singleline(&mut chat.search_query)
                                .frame(Frame::NONE)
                                .hint_text(t(lang, TextKey::SearchChatsPlaceholder))
                                .font(typo.font_id(TextRole::BodyMedium))
                                .desired_width(ui.available_width()),
                        );
                    });
                });
            ui.add_space(8.0);
        }

        // 2. "Yeni sohbet" tam yuvarlak hap butonu
        let (new_rect, new_resp) =
            ui.allocate_exact_size(Vec2::new(full_w, 38.0), Sense::click());
        let new_bg = if new_resp.is_pointer_button_down_on() {
            colors.surface_container_highest
        } else if new_resp.hovered() {
            colors.surface_container_high
        } else {
            colors.surface
        };
        ui.painter()
            .rect_filled(new_rect, CornerRadius::same(19), new_bg);
        paint_icon(
            ui.painter(),
            pos2(new_rect.left() + 20.0, new_rect.center().y),
            16.0,
            UiIcon::NewChat,
            colors.on_surface,
        );
        ui.painter().text(
            pos2(new_rect.left() + 40.0, new_rect.center().y),
            Align2::LEFT_CENTER,
            t(lang, TextKey::NewChat),
            typo.font_id_medium(TextRole::BodyMedium),
            colors.on_surface,
        );
        if new_resp
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(t(lang, TextKey::NewChatTooltip))
            .clicked()
        {
            actions.push(SidebarAction::NewChat);
        }

        ui.add_space(14.0);

        // 3. Liste başlığı: "Tümü" / "Sabitlenenler" + filtre & eşitle
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            let filter_title = if ui_state.pinned_only {
                t(lang, TextKey::FilterPinned)
            } else {
                t(lang, TextKey::FilterAll)
            };
            ui.label(typo.text(
                TextRole::LabelSmall,
                filter_title,
                colors.on_surface_muted,
            ));

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let filter_active = if ui_state.pinned_only {
                    Some(colors.surface_container_high)
                } else {
                    None
                };
                if icon_circle_button(
                    ui,
                    UiIcon::Filter,
                    26.0,
                    if ui_state.pinned_only {
                        colors.primary
                    } else {
                        colors.on_surface_muted
                    },
                    colors.surface_container_high,
                    filter_active,
                    if ui_state.pinned_only {
                        t(lang, TextKey::ShowAllChatsTooltip)
                    } else {
                        t(lang, TextKey::ShowPinnedOnlyTooltip)
                    },
                )
                .clicked()
                {
                    ui_state.pinned_only = !ui_state.pinned_only;
                }

                if icon_circle_button(
                    ui,
                    UiIcon::Refresh,
                    26.0,
                    colors.on_surface_muted,
                    colors.surface_container_high,
                    None,
                    t(lang, TextKey::SyncHistoryNowTooltip),
                )
                .clicked()
                {
                    actions.push(SidebarAction::SyncAll);
                }
            });
        });

        ui.add_space(6.0);

        // 4. Parlak beyaz sohbet başlıkları listesi (`#E8EAED` normal, `#FFFFFF` seçili/hover)
        let footer_height = 60.0;
        let list_height = (ui.available_height() - footer_height).max(80.0);
        let query = chat.search_query.trim().to_ascii_lowercase();
        let active_id = chat.active_conversation_id.clone();

        let (item_bright_normal, item_bright_focus) = match theme_mode {
            ThemeMode::Dark => (Color32::from_rgb(0xF1, 0xF3, 0xF4), Color32::WHITE),
            ThemeMode::Light => (colors.on_surface, Color32::BLACK),
        };

        let mut visible_count = 0usize;
        let scroll_out = ScrollArea::vertical()
            .id_salt("sidebar_conversation_list")
            .max_height(list_height)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let row_w = ui.available_width();

                for conv in &chat.conversations {
                    if conv.summary.remote_id.is_none()
                        && conv.messages.is_empty()
                        && chat.conversations.len() > 1
                    {
                        continue;
                    }
                    if ui_state.pinned_only && !conv.summary.pinned {
                        continue;
                    }
                    if !query.is_empty()
                        && !conv.summary.title.to_ascii_lowercase().contains(&query)
                        && !conv.summary.preview.to_ascii_lowercase().contains(&query)
                    {
                        continue;
                    }
                    visible_count += 1;

                    let is_active = conv.summary.id == active_id;
                    let del_eased = conv.deleting_progress.map(|p| {
                        let t = p.clamp(0.0, 1.0);
                        1.0 - (1.0 - t).powi(3)
                    });
                    let is_deleting = del_eased.is_some();
                    let collapse = del_eased.unwrap_or(0.0);
                    let row_opacity = (1.0 - collapse).clamp(0.0, 1.0);
                    let row_h = (34.0 * row_opacity).max(0.0);
                    let slide_x = -20.0 * collapse;

                    if row_h <= 0.4 {
                        continue;
                    }

                    let (row_rect, row_resp) = ui.allocate_exact_size(
                        Vec2::new(row_w, row_h),
                        if is_deleting {
                            Sense::hover()
                        } else {
                            Sense::click()
                        },
                    );

                    let scale_col = |c: Color32| {
                        if row_opacity >= 0.995 {
                            c
                        } else {
                            Color32::from_rgba_unmultiplied(
                                c.r(),
                                c.g(),
                                c.b(),
                                ((c.a() as f32) * row_opacity).round() as u8,
                            )
                        }
                    };

                    let fill = if is_deleting {
                        scale_col(Color32::from_rgba_unmultiplied(
                            colors.error_container.r(),
                            colors.error_container.g(),
                            colors.error_container.b(),
                            110,
                        ))
                    } else if is_active {
                        colors.surface_container_high
                    } else if row_resp.hovered() {
                        Color32::from_rgba_unmultiplied(
                            colors.surface_container_high.r(),
                            colors.surface_container_high.g(),
                            colors.surface_container_high.b(),
                            185,
                        )
                    } else {
                        Color32::TRANSPARENT
                    };

                    let clipped = ui.painter().with_clip_rect(row_rect);
                    let shifted_rect = row_rect.translate(Vec2::new(slide_x, 0.0));
                    if fill != Color32::TRANSPARENT {
                        clipped.rect_filled(shifted_rect, CornerRadius::same(17), fill);
                    }

                    let text_color = scale_col(if is_active || (!is_deleting && row_resp.hovered()) {
                        item_bright_focus
                    } else {
                        item_bright_normal
                    });

                    let max_chars = if conv.summary.pinned { 24 } else { 28 };
                    clipped.text(
                        pos2(shifted_rect.left() + 12.0, shifted_rect.center().y),
                        Align2::LEFT_CENTER,
                        truncate_chars(&conv.summary.title, max_chars),
                        typo.font_id_medium(TextRole::BodyMedium),
                        text_color,
                    );

                    if conv.summary.pinned {
                        paint_icon(
                            &clipped,
                            pos2(shifted_rect.right() - 16.0, shifted_rect.center().y),
                            13.0,
                            UiIcon::Pin,
                            scale_col(colors.on_surface_variant),
                        );
                    }

                    if !is_deleting {
                        let row_resp = row_resp.on_hover_cursor(CursorIcon::PointingHand);
                        if row_resp.clicked() {
                            actions
                                .push(SidebarAction::SelectConversation(conv.summary.id.clone()));
                        }
                        row_resp.context_menu(|ui| {
                            let pin_label = if conv.summary.pinned {
                                t(lang, TextKey::UnpinChat)
                            } else {
                                t(lang, TextKey::PinChat)
                            };
                            if ui.button(pin_label).clicked() {
                                actions.push(SidebarAction::TogglePin(conv.summary.id.clone()));
                                ui.close();
                            }
                            if ui.button(t(lang, TextKey::DeleteChat)).clicked() {
                                actions.push(SidebarAction::DeleteConversation(
                                    conv.summary.id.clone(),
                                ));
                                ui.close();
                            }
                        });
                    }
                    ui.add_space(2.0 * row_opacity);
                }

                if visible_count == 0 {
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        let empty_msg = if ui_state.pinned_only {
                            t(lang, TextKey::EmptyPinned)
                        } else if !query.is_empty() {
                            t(lang, TextKey::EmptySearch)
                        } else if matches!(bridge_status, BridgeStatus::AuthRequired) {
                            t(lang, TextKey::EmptyAuthRequired)
                        } else {
                            t(lang, TextKey::EmptyLoadingHistory)
                        };
                        ui.label(typo.text(
                            TextRole::BodyMedium,
                            empty_msg,
                            colors.on_surface_muted,
                        ));
                    });
                } else if !ui_state.pinned_only && query.is_empty() {
                    if chat.loading_more_conversations {
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.add_space(14.0);
                            ui.add(egui::Spinner::new().size(14.0).color(colors.primary));
                            ui.add_space(6.0);
                            ui.label(typo.text(
                                TextRole::LabelSmall,
                                t(lang, TextKey::LoadingOlderChats),
                                colors.on_surface_muted,
                            ));
                        });
                        ui.add_space(8.0);
                    } else if !chat.has_more_conversations && visible_count >= 20 {
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.add_space(14.0);
                            ui.label(typo.text(
                                TextRole::LabelSmall,
                                t(lang, TextKey::NoMoreOlderChats),
                                colors.on_surface_muted,
                            ));
                        });
                        ui.add_space(6.0);
                    }
                }
            });

        // Sonsuz kaydırma (infinite scroll): kullanıcı liste sonuna yaklaştıkça eski sohbetleri iste
        if matches!(bridge_status, BridgeStatus::Authenticated)
            && !ui_state.pinned_only
            && query.is_empty()
            && visible_count > 0
            && !chat.loading_more_conversations
            && chat.has_more_conversations
        {
            let max_scroll =
                (scroll_out.content_size.y - scroll_out.inner_rect.height()).max(0.0);
            let near_bottom =
                max_scroll > 12.0 && (max_scroll - scroll_out.state.clamped_offset().y) <= 72.0;
            if near_bottom {
                actions.push(SidebarAction::LoadMoreConversations);
            }
        }

        // 5. Sol alt köşe: Gerçek kullanıcı adı, yuvarlak profil fotoğrafı, abonelik planı + Ayarlar dişlisi
        ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let profile_w = (full_w - 44.0).max(110.0);
                let (prof_rect, prof_resp) =
                    ui.allocate_exact_size(Vec2::new(profile_w, 46.0), Sense::click());
                if prof_resp.hovered() {
                    ui.painter().rect_filled(
                        prof_rect,
                        CornerRadius::same(14),
                        colors.surface_container_high,
                    );
                }

                let avatar_c = pos2(prof_rect.left() + 20.0, prof_rect.center().y);
                let avatar_r = 16.0;

                if let Some(tex) = avatar_texture {
                    let img_rect = Rect::from_center_size(avatar_c, Vec2::splat(avatar_r * 2.0));
                    ui.painter().image(
                        tex.id(),
                        img_rect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                } else if let Some(prof) = profile {
                    ui.painter()
                        .circle_filled(avatar_c, avatar_r, colors.surface_container_high);
                    let initial = prof
                        .display_name
                        .chars()
                        .next()
                        .unwrap_or('G')
                        .to_ascii_uppercase()
                        .to_string();
                    ui.painter().text(
                        avatar_c,
                        Align2::CENTER_CENTER,
                        initial,
                        typo.font_id(TextRole::BodyMedium),
                        colors.on_surface,
                    );
                } else {
                    ui.painter()
                        .circle_filled(avatar_c, avatar_r, colors.surface_container_high);
                    paint_icon(
                        ui.painter(),
                        avatar_c,
                        16.0,
                        UiIcon::UserCircle,
                        colors.on_surface_variant,
                    );
                }

                let (display_name, plan_label, plan_color) = match (bridge_status, profile) {
                    (BridgeStatus::Authenticated, Some(p)) => {
                        let name = if p.display_name.trim().is_empty() {
                            t(lang, TextKey::ProfileFallback).to_owned()
                        } else {
                            truncate_chars(&p.display_name, 19)
                        };
                        let p_color = match p.plan {
                            SubscriptionTier::Ultra => colors.primary,
                            SubscriptionTier::Pro => colors.on_surface_variant,
                            SubscriptionTier::Free => colors.on_surface_muted,
                        };
                        (name, p.plan.label(lang).to_owned(), p_color)
                    }
                    (BridgeStatus::Authenticated, None) => (
                        t(lang, TextKey::ProfileLoading).to_owned(),
                        SubscriptionTier::Free.label(lang).to_owned(),
                        colors.on_surface_muted,
                    ),
                    (BridgeStatus::AuthRequired, _) => (
                        t(lang, TextKey::SignIn).to_owned(),
                        t(lang, TextKey::GoogleSignIn).to_owned(),
                        colors.primary,
                    ),
                    (BridgeStatus::Starting | BridgeStatus::Connecting, _) => (
                        t(lang, TextKey::Connecting).to_owned(),
                        t(lang, TextKey::VerifyingSession).to_owned(),
                        colors.on_surface_muted,
                    ),
                    (BridgeStatus::Unavailable(_), _) => (
                        t(lang, TextKey::Offline).to_owned(),
                        t(lang, TextKey::SessionUnavailable).to_owned(),
                        colors.error,
                    ),
                };

                ui.painter().text(
                    pos2(prof_rect.left() + 44.0, prof_rect.center().y - 8.0),
                    Align2::LEFT_CENTER,
                    display_name,
                    typo.font_id_medium(TextRole::BodyMedium),
                    item_bright_focus,
                );
                ui.painter().text(
                    pos2(prof_rect.left() + 44.0, prof_rect.center().y + 9.0),
                    Align2::LEFT_CENTER,
                    plan_label,
                    typo.font_id(TextRole::LabelSmall),
                    plan_color,
                );

                if prof_resp
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text(t(lang, TextKey::AccountAndSessionTooltip))
                    .clicked()
                {
                    if matches!(bridge_status, BridgeStatus::AuthRequired) {
                        actions.push(SidebarAction::ToggleAuthWindow);
                    } else {
                        actions.push(SidebarAction::OpenSettings);
                    }
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_circle_button(
                        ui,
                        UiIcon::SettingsGear,
                        36.0,
                        colors.on_surface_muted,
                        colors.surface_container_high,
                        None,
                        t(lang, TextKey::SettingsTooltip),
                    )
                    .clicked()
                    {
                        actions.push(SidebarAction::OpenSettings);
                    }
                });
            });
        });
    });

    actions
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}
