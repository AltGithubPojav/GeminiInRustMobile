//! Kenarlıksız, modern Material Design 3 Markdown oluşturucu ve
//! kelime bazlı yumuşak belirme (smooth fade-in / fluid reveal) motoru.

use crate::backend::stream_parser::{parse_inline_spans, InlineSpan, MarkdownBlock};
use crate::state::chat_state::STREAM_REVEAL_FADE_CHARS;
use crate::ui::theme::{paint_icon, Md3Colors, Md3Typography, TextRole, UiIcon};
use crate::utils::i18n::{fmt_image_ref_label, t, Lang, TextKey};
use crate::utils::privacy::is_safe_external_url;
use egui::text::LayoutJob;
use egui::{
    Align, Color32, CornerRadius, CursorIcon, Frame, Layout, Margin, RichText, ScrollArea, Sense,
    Stroke, TextFormat, Ui, Vec2,
};
use std::collections::HashMap;
use std::time::Instant;

#[derive(Debug, Clone)]
pub enum MarkdownAction {
    CopyCode { block_key: String, code: String },
    OpenUrl(String),
}

#[derive(Default)]
pub struct MarkdownRenderCache {
    copied_until: HashMap<String, Instant>,
}

impl MarkdownRenderCache {
    pub fn mark_copied(&mut self, block_key: String) {
        self.copied_until
            .insert(block_key, Instant::now() + std::time::Duration::from_secs(2));
    }

    pub fn is_recently_copied(&self, block_key: &str) -> bool {
        self.copied_until
            .get(block_key)
            .map(|until| Instant::now() < *until)
            .unwrap_or(false)
    }

    pub fn any_copy_feedback_active(&self) -> bool {
        let now = Instant::now();
        self.copied_until.values().any(|until| now < *until)
    }

    pub fn prune_expired(&mut self) {
        let now = Instant::now();
        self.copied_until.retain(|_, until| now < *until);
    }
}

/// Akıcı yanıt yazımında karakter konumuna göre pürüzsüz smoothstep opaklık hesaplayıcısı.
struct RevealCursor {
    offset: f32,
    head: Option<f32>,
}

impl RevealCursor {
    fn new(head: Option<f32>) -> Self {
        Self { offset: 0.0, head }
    }

    /// Verilen karakter konumundaki opaklığı `[0.0, 1.0]` aralığında cubic ease-out eğrisiyle döndürür.
    fn alpha_at(&self, char_pos: f32) -> f32 {
        let Some(head) = self.head else {
            return 1.0;
        };
        let t = ((head - char_pos) / STREAM_REVEAL_FADE_CHARS).clamp(0.0, 1.0);
        // Cubic ease-out: ~180 ms içinde yumuşak ve net belirme
        1.0 - (1.0 - t).powi(3)
    }

    fn is_block_visible(&self) -> bool {
        match self.head {
            Some(head) => self.offset <= head + 1.0,
            None => true,
        }
    }

    fn advance(&mut self, chars: usize) {
        self.offset += chars as f32;
    }
}

fn scale_alpha(color: Color32, factor: f32) -> Color32 {
    if factor >= 0.995 {
        return color;
    }
    let a = ((color.a() as f32) * factor.clamp(0.0, 1.0)).round() as u8;
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), a)
}

/// Metni kelime + boşluk parçalarına ayırır (satır kırılma düzenini bozmadan smooth fade-in için).
fn split_word_tokens(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut in_space = false;

    for (idx, ch) in text.char_indices() {
        let ws = ch.is_whitespace();
        if idx > start && ws != in_space {
            out.push(&text[start..idx]);
            start = idx;
        }
        in_space = ws;
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// `LayoutJob` içine ipeksi uyarlanabilir akış ekler:
/// - Zaten açılmış bölüm tek parçada (%100 opak, 0 ek maliyet) eklenir.
/// - Ön uçtaki son `STREAM_REVEAL_FADE_CHARS` (~32) karakterlik pencerede her karakter
///   çifti `smoothstep` opaklık eğrisiyle süzülerek belirir.
/// - Henüz sırası gelmeyen gelecek kelimeler düzen yüksekliğini zıplatmamak için
///   imleç ulaşana kadar eklenmez; yalnızca sınır kelimesi satır atlama titremesi
///   yapmaması için görünmez (`alpha = 0`) olarak korunur.
fn append_revealed_text(
    job: &mut LayoutJob,
    text: &str,
    base_format: &TextFormat,
    reveal: &mut RevealCursor,
) {
    let Some(head) = reveal.head else {
        job.append(text, 0.0, base_format.clone());
        return;
    };

    let fade_start = head - STREAM_REVEAL_FADE_CHARS;
    let total_chars = text.chars().count();
    let span_start = reveal.offset;
    let span_end = span_start + total_chars as f32;

    // 1. Hızlı yol: Bu parçanın tamamı zaten %100 görünür bölgede
    if span_end <= fade_start {
        job.append(text, 0.0, base_format.clone());
        reveal.advance(total_chars);
        return;
    }

    // 2. Bu parçanın tamamı henüz sırası gelmemiş bölgede
    if span_start > head + 0.5 {
        reveal.advance(total_chars);
        return;
    }

    let make_fmt = |alpha: f32| {
        let mut fmt = base_format.clone();
        fmt.color = scale_alpha(base_format.color, alpha);
        if base_format.background != Color32::TRANSPARENT {
            fmt.background = scale_alpha(base_format.background, alpha);
        }
        if base_format.underline.width > 0.0 {
            fmt.underline.color = scale_alpha(base_format.underline.color, alpha);
        }
        if base_format.strikethrough.width > 0.0 {
            fmt.strikethrough.color = scale_alpha(base_format.strikethrough.color, alpha);
        }
        fmt
    };

    for token in split_word_tokens(text) {
        let token_len = token.chars().count();
        let tok_start = reveal.offset;
        let tok_end = tok_start + token_len as f32;

        if tok_end <= fade_start {
            // Tamamen açılmış kelime -> tek parça %100 opak
            job.append(token, 0.0, base_format.clone());
        } else if tok_start > head + 0.5 {
            // Henüz sırası gelmeyen kelimeler -> blok blok yükseklik zıplaması yok
            reveal.advance(token_len);
            continue;
        } else {
            // Aktif ~32 karakterlik ön uç penceresi: karakter bazlı ipeksi smoothstep geçişi
            let mut local_idx = 0usize;
            let mut iter = token.char_indices().peekable();
            while let Some((b_start, _)) = iter.next() {
                // 2 karakterlik mikro-gruplar: görsel olarak piksel-pürüzsüz, CPU'da çok hafif
                let mut group_chars = 1usize;
                let mut b_end = iter.peek().map(|(i, _)| *i).unwrap_or(token.len());
                if group_chars < 2 && iter.peek().is_some() {
                    let _ = iter.next();
                    group_chars += 1;
                    b_end = iter.peek().map(|(i, _)| *i).unwrap_or(token.len());
                }

                let char_pos = tok_start + local_idx as f32 + (group_chars as f32 * 0.5);
                let alpha = reveal.alpha_at(char_pos);
                job.append(&token[b_start..b_end], 0.0, make_fmt(alpha));
                local_idx += group_chars;
            }
        }
        reveal.advance(token_len);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_markdown_blocks(
    ui: &mut Ui,
    message_id: &str,
    blocks: &[MarkdownBlock],
    lang: Lang,
    colors: &Md3Colors,
    typo: Md3Typography,
    cache: &MarkdownRenderCache,
    is_streaming: bool,
    reveal_head: Option<f32>,
) -> Vec<MarkdownAction> {
    let mut actions = Vec::new();
    let max_width = ui.available_width().max(120.0);
    let mut reveal = RevealCursor::new(reveal_head);

    for (idx, block) in blocks.iter().enumerate() {
        if !reveal.is_block_visible() {
            break;
        }

        if idx > 0 {
            ui.add_space(match block {
                MarkdownBlock::Heading { .. } => 14.0,
                MarkdownBlock::CodeBlock { .. } | MarkdownBlock::Table { .. } => 12.0,
                _ => 8.0,
            });
        }

        match block {
            MarkdownBlock::Heading { level, text } => {
                let role = match level {
                    1 => TextRole::Headline,
                    2 => TextRole::Title,
                    _ => TextRole::BodyLarge,
                };
                render_inline_rich(
                    ui,
                    text,
                    role,
                    colors.on_surface,
                    *level <= 1,
                    *level >= 2,
                    lang,
                    colors,
                    typo,
                    &mut reveal,
                    &mut actions,
                );
                reveal.advance(2);
            }

            MarkdownBlock::Paragraph { text } => {
                render_inline_rich(
                    ui,
                    text,
                    TextRole::BodyLarge,
                    colors.on_surface,
                    false,
                    false,
                    lang,
                    colors,
                    typo,
                    &mut reveal,
                    &mut actions,
                );
                reveal.advance(2);
            }

            MarkdownBlock::CodeBlock {
                language,
                code,
                closed,
            } => {
                let block_key = format!("{message_id}:code:{idx}");
                render_code_block(
                    ui,
                    &block_key,
                    language,
                    code,
                    *closed,
                    max_width,
                    lang,
                    colors,
                    typo,
                    cache,
                    &mut reveal,
                    &mut actions,
                );
                reveal.advance(4);
            }

            MarkdownBlock::BulletList { items } => {
                for item in items {
                    if !reveal.is_block_visible() {
                        break;
                    }
                    let bullet_alpha = reveal.alpha_at(reveal.offset);
                    ui.horizontal_top(|ui| {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("•")
                                .font(typo.font_id(TextRole::BodyLarge))
                                .color(scale_alpha(colors.on_surface_variant, bullet_alpha)),
                        );
                        ui.vertical(|ui| {
                            ui.set_max_width((max_width - 28.0).max(80.0));
                            render_inline_rich(
                                ui,
                                item,
                                TextRole::BodyLarge,
                                colors.on_surface,
                                false,
                                false,
                                lang,
                                colors,
                                typo,
                                &mut reveal,
                                &mut actions,
                            );
                        });
                    });
                    reveal.advance(2);
                    ui.add_space(4.0);
                }
            }

            MarkdownBlock::OrderedList { items } => {
                for (num, item) in items {
                    if !reveal.is_block_visible() {
                        break;
                    }
                    let num_alpha = reveal.alpha_at(reveal.offset);
                    ui.horizontal_top(|ui| {
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(format!("{num}."))
                                .font(typo.font_id_medium(TextRole::BodyMedium))
                                .color(scale_alpha(colors.on_surface_variant, num_alpha)),
                        );
                        ui.vertical(|ui| {
                            ui.set_max_width((max_width - 34.0).max(80.0));
                            render_inline_rich(
                                ui,
                                item,
                                TextRole::BodyLarge,
                                colors.on_surface,
                                false,
                                false,
                                lang,
                                colors,
                                typo,
                                &mut reveal,
                                &mut actions,
                            );
                        });
                    });
                    reveal.advance(2);
                    ui.add_space(4.0);
                }
            }

            MarkdownBlock::Blockquote { text } => {
                let bar_alpha = reveal.alpha_at(reveal.offset);
                let frame_resp = Frame::new()
                    .fill(scale_alpha(colors.surface_container, bar_alpha))
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin {
                        left: 16,
                        right: 14,
                        top: 10,
                        bottom: 10,
                    })
                    .show(ui, |ui| {
                        ui.set_max_width((max_width - 30.0).max(80.0));
                        render_inline_rich(
                            ui,
                            text,
                            TextRole::BodyMedium,
                            colors.on_surface_variant,
                            false,
                            false,
                            lang,
                            colors,
                            typo,
                            &mut reveal,
                            &mut actions,
                        );
                    });

                let bar = egui::Rect::from_min_max(
                    frame_resp.response.rect.left_top() + egui::vec2(3.0, 6.0),
                    egui::pos2(
                        frame_resp.response.rect.left() + 6.0,
                        frame_resp.response.rect.bottom() - 6.0,
                    ),
                );
                ui.painter()
                    .rect_filled(bar, 2.0, scale_alpha(colors.primary, bar_alpha));
                reveal.advance(2);
            }

            MarkdownBlock::Table { headers, rows } => {
                render_table(ui, message_id, idx, headers, rows, max_width, colors, typo);
                reveal.advance(24);
            }

            MarkdownBlock::HorizontalRule => {
                let hr_alpha = reveal.alpha_at(reveal.offset);
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(max_width, 12.0), Sense::hover());
                let y = rect.center().y;
                ui.painter().line_segment(
                    [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
                    Stroke::new(1.0, scale_alpha(colors.outline_variant, hr_alpha)),
                );
                reveal.advance(3);
            }

            MarkdownBlock::ImageRef { alt, url } => {
                if !alt.is_empty() {
                    let safe = is_safe_external_url(url);
                    let resp = ui.add(
                        egui::Label::new(typo.text(
                            TextRole::LabelSmall,
                            fmt_image_ref_label(lang, alt),
                            colors.on_surface_muted,
                        ))
                        .sense(if safe { Sense::click() } else { Sense::hover() }),
                    );
                    if safe && resp.clicked() {
                        actions.push(MarkdownAction::OpenUrl(url.clone()));
                    }
                }
                reveal.advance(4);
            }
        }
    }

    if is_streaming {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::new(7.0, 14.0), Sense::hover());
            let pulse = (ui.input(|i| i.time) * 4.5).sin() as f32 * 0.35 + 0.65;
            let caret_color = Color32::from_rgba_unmultiplied(
                colors.primary.r(),
                colors.primary.g(),
                colors.primary.b(),
                (pulse * 230.0) as u8,
            );
            ui.painter()
                .rect_filled(rect, CornerRadius::same(3), caret_color);
        });
    }

    actions
}

#[allow(clippy::too_many_arguments)]
fn render_inline_rich(
    ui: &mut Ui,
    text: &str,
    role: TextRole,
    base_color: Color32,
    force_bold: bool,
    force_medium: bool,
    lang: Lang,
    colors: &Md3Colors,
    typo: Md3Typography,
    reveal: &mut RevealCursor,
    actions: &mut Vec<MarkdownAction>,
) {
    let spans = parse_inline_spans(text);
    let has_links = spans.iter().any(|s| matches!(s, InlineSpan::Link { .. }));

    let base_font = if force_bold {
        typo.font_id_bold(role)
    } else if force_medium {
        typo.font_id_medium(role)
    } else {
        typo.font_id(role)
    };
    let bold_font = typo.font_id_bold(role);

    if !has_links {
        let mut job = LayoutJob::default();
        job.wrap.max_width = ui.available_width().max(80.0);
        let code_font = typo.font_id(TextRole::Code);
        let lh = Some(typo.line_height(role));

        for span in spans {
            match span {
                InlineSpan::Text(s) => {
                    let fmt = TextFormat {
                        font_id: base_font.clone(),
                        color: base_color,
                        line_height: lh,
                        ..Default::default()
                    };
                    append_revealed_text(&mut job, &s, &fmt, reveal);
                }
                InlineSpan::Bold(s) => {
                    let fmt = TextFormat {
                        font_id: bold_font.clone(),
                        color: colors.on_surface,
                        line_height: lh,
                        ..Default::default()
                    };
                    append_revealed_text(&mut job, &s, &fmt, reveal);
                }
                InlineSpan::Italic(s) => {
                    let fmt = TextFormat {
                        font_id: base_font.clone(),
                        color: colors.on_surface_variant,
                        italics: true,
                        line_height: lh,
                        ..Default::default()
                    };
                    append_revealed_text(&mut job, &s, &fmt, reveal);
                }
                InlineSpan::BoldItalic(s) => {
                    let fmt = TextFormat {
                        font_id: bold_font.clone(),
                        color: colors.on_surface,
                        italics: true,
                        line_height: lh,
                        ..Default::default()
                    };
                    append_revealed_text(&mut job, &s, &fmt, reveal);
                }
                InlineSpan::Strikethrough(s) => {
                    let fmt = TextFormat {
                        font_id: base_font.clone(),
                        color: colors.on_surface_muted,
                        strikethrough: Stroke::new(1.0, colors.on_surface_muted),
                        line_height: lh,
                        ..Default::default()
                    };
                    append_revealed_text(&mut job, &s, &fmt, reveal);
                }
                InlineSpan::Code(s) => {
                    let fmt = TextFormat {
                        font_id: code_font.clone(),
                        color: colors.primary,
                        background: colors.inline_code_bg,
                        line_height: lh,
                        ..Default::default()
                    };
                    let padded = format!(" {s} ");
                    append_revealed_text(&mut job, &padded, &fmt, reveal);
                }
                InlineSpan::Link { label, .. } => {
                    let fmt = TextFormat {
                        font_id: base_font.clone(),
                        color: colors.primary,
                        underline: Stroke::new(1.0, colors.primary),
                        line_height: lh,
                        ..Default::default()
                    };
                    append_revealed_text(&mut job, &label, &fmt, reveal);
                }
            }
        }

        ui.add(egui::Label::new(job).wrap().selectable(true));
        return;
    }

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(2.0, 4.0);
        for span in spans {
            let alpha = reveal.alpha_at(reveal.offset);
            match span {
                InlineSpan::Text(s) => {
                    reveal.advance(s.chars().count());
                    ui.label(typo.text(role, s, scale_alpha(base_color, alpha)));
                }
                InlineSpan::Bold(s) => {
                    reveal.advance(s.chars().count());
                    ui.label(typo.text_bold(role, s, scale_alpha(colors.on_surface, alpha)));
                }
                InlineSpan::Italic(s) => {
                    reveal.advance(s.chars().count());
                    ui.label(
                        typo.text(role, s, scale_alpha(colors.on_surface_variant, alpha))
                            .italics(),
                    );
                }
                InlineSpan::BoldItalic(s) => {
                    reveal.advance(s.chars().count());
                    ui.label(
                        typo.text_bold(role, s, scale_alpha(colors.on_surface, alpha))
                            .italics(),
                    );
                }
                InlineSpan::Strikethrough(s) => {
                    reveal.advance(s.chars().count());
                    ui.label(
                        typo.text(role, s, scale_alpha(colors.on_surface_muted, alpha))
                            .strikethrough(),
                    );
                }
                InlineSpan::Code(s) => {
                    reveal.advance(s.chars().count());
                    ui.label(
                        RichText::new(format!(" {s} "))
                            .font(typo.font_id(TextRole::Code))
                            .color(scale_alpha(colors.primary, alpha))
                            .background_color(scale_alpha(colors.inline_code_bg, alpha)),
                    );
                }
                InlineSpan::Link { label, url } => {
                    reveal.advance(label.chars().count());
                    if is_safe_external_url(&url) {
                        let resp = ui
                            .add(
                                egui::Label::new(
                                    typo.text(role, label, scale_alpha(colors.primary, alpha))
                                        .underline(),
                                )
                                .sense(Sense::click()),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .on_hover_text(&url);
                        if resp.clicked() {
                            actions.push(MarkdownAction::OpenUrl(url));
                        }
                    } else {
                        // Güvensiz şemalar (file://, javascript:, data:, ms-msdt:, UNC vb.) tıklanamaz
                        ui.add(egui::Label::new(typo.text(
                            role,
                            label,
                            scale_alpha(colors.on_surface_muted, alpha),
                        )))
                        .on_hover_text(t(lang, TextKey::UnsafeLinkBlockedTooltip));
                    }
                }
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn render_code_block(
    ui: &mut Ui,
    block_key: &str,
    language: &str,
    code: &str,
    closed: bool,
    max_width: f32,
    lang: Lang,
    colors: &Md3Colors,
    typo: Md3Typography,
    cache: &MarkdownRenderCache,
    reveal: &mut RevealCursor,
    actions: &mut Vec<MarkdownAction>,
) {
    let lang_label = if language.is_empty() {
        t(lang, TextKey::CodeFallbackLang)
    } else {
        language
    };
    let block_alpha = reveal.alpha_at(reveal.offset);

    Frame::new()
        .fill(scale_alpha(colors.code_bg, block_alpha))
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(16))
        .show(ui, |ui| {
            ui.set_width(max_width);

            Frame::new()
                .fill(scale_alpha(colors.code_header_bg, block_alpha))
                .stroke(Stroke::NONE)
                .corner_radius(CornerRadius {
                    nw: 16,
                    ne: 16,
                    sw: 0,
                    se: 0,
                })
                .inner_margin(Margin::symmetric(16, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(typo.text(
                            TextRole::LabelSmall,
                            lang_label.to_ascii_lowercase(),
                            scale_alpha(colors.on_surface_variant, block_alpha),
                        ));
                        if !closed {
                            ui.label(typo.text(
                                TextRole::LabelSmall,
                                t(lang, TextKey::WritingEllipsis),
                                scale_alpha(colors.primary, block_alpha),
                            ));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let copied = cache.is_recently_copied(block_key);
                            let label = if copied {
                                t(lang, TextKey::Copied)
                            } else {
                                t(lang, TextKey::Copy)
                            };
                            let fg = scale_alpha(
                                if copied {
                                    colors.success
                                } else {
                                    colors.on_surface_variant
                                },
                                block_alpha,
                            );

                            let pill_w = (label.chars().count() as f32 * 7.2 + 34.0).clamp(78.0, 128.0);
                            let (pill_rect, resp) =
                                ui.allocate_exact_size(Vec2::new(pill_w, 26.0), Sense::click());
                            if resp.hovered() {
                                ui.painter().rect_filled(
                                    pill_rect,
                                    CornerRadius::same(13),
                                    colors.surface_container_high,
                                );
                            }
                            paint_icon(
                                ui.painter(),
                                egui::pos2(pill_rect.left() + 14.0, pill_rect.center().y),
                                13.0,
                                if copied { UiIcon::Check } else { UiIcon::Copy },
                                fg,
                            );
                            ui.painter().text(
                                egui::pos2(pill_rect.left() + 26.0, pill_rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                label,
                                typo.font_id(TextRole::LabelSmall),
                                fg,
                            );

                            if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                                actions.push(MarkdownAction::CopyCode {
                                    block_key: block_key.to_owned(),
                                    code: code.to_owned(),
                                });
                            }
                        });
                    });
                });

            Frame::new()
                .inner_margin(Margin::symmetric(16, 14))
                .show(ui, |ui| {
                    ScrollArea::horizontal()
                        .id_salt(block_key)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            let job = highlight_code_job(code, language, colors, typo, reveal);
                            ui.add(egui::Label::new(job).selectable(true));
                        });
                });
        });
}

fn highlight_code_job(
    code: &str,
    language: &str,
    colors: &Md3Colors,
    typo: Md3Typography,
    reveal: &mut RevealCursor,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;

    let font = typo.font_id(TextRole::Code);
    let lh = Some(typo.line_height(TextRole::Code));
    let kw_color = colors.primary;
    let str_color = colors.success;
    let comment_color = colors.on_surface_muted;
    let num_color = colors.gemini_cyan;
    let plain_color = colors.on_surface;

    let is_hash_comment = matches!(
        language.to_ascii_lowercase().as_str(),
        "py" | "python" | "sh" | "bash" | "zsh" | "ps1" | "powershell" | "yaml" | "yml" | "toml"
    );

    let keywords: &[&str] = &[
        "fn", "let", "mut", "pub", "struct", "enum", "impl", "trait", "for", "while", "loop",
        "match", "if", "else", "return", "use", "mod", "async", "await", "const", "static",
        "where", "type", "def", "class", "import", "from", "with", "as", "try", "except",
        "function", "var", "export", "interface", "true", "false", "None", "Some", "Ok", "Err",
        "self", "Self", "null", "undefined", "SELECT", "FROM", "WHERE", "INSERT", "UPDATE",
    ];

    for (line_idx, line) in code.lines().enumerate() {
        if line_idx > 0 {
            job.append(
                "\n",
                0.0,
                TextFormat {
                    font_id: font.clone(),
                    color: plain_color,
                    line_height: lh,
                    ..Default::default()
                },
            );
            reveal.advance(1);
        }

        let line_alpha = reveal.alpha_at(reveal.offset + 2.0);
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || (is_hash_comment && trimmed.starts_with('#')) {
            job.append(
                line,
                0.0,
                TextFormat {
                    font_id: font.clone(),
                    color: scale_alpha(comment_color, line_alpha),
                    italics: true,
                    line_height: lh,
                    ..Default::default()
                },
            );
            reveal.advance(line.chars().count());
            continue;
        }

        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let tok_alpha = reveal.alpha_at(reveal.offset);
            if line[i..].starts_with("//") {
                let seg = &line[i..];
                job.append(
                    seg,
                    0.0,
                    TextFormat {
                        font_id: font.clone(),
                        color: scale_alpha(comment_color, tok_alpha),
                        italics: true,
                        line_height: lh,
                        ..Default::default()
                    },
                );
                reveal.advance(seg.chars().count());
                break;
            }

            if bytes[i] == b'"' || bytes[i] == b'\'' {
                let quote = bytes[i];
                let start = i;
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == quote {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                let seg = &line[start..i];
                job.append(
                    seg,
                    0.0,
                    TextFormat {
                        font_id: font.clone(),
                        color: scale_alpha(str_color, tok_alpha),
                        line_height: lh,
                        ..Default::default()
                    },
                );
                reveal.advance(seg.chars().count());
                continue;
            }

            if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let word = &line[start..i];
                let color = if keywords.contains(&word) {
                    kw_color
                } else {
                    plain_color
                };
                job.append(
                    word,
                    0.0,
                    TextFormat {
                        font_id: font.clone(),
                        color: scale_alpha(color, tok_alpha),
                        line_height: lh,
                        ..Default::default()
                    },
                );
                reveal.advance(word.chars().count());
                continue;
            }

            if bytes[i].is_ascii_digit() {
                let start = i;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'_')
                {
                    i += 1;
                }
                let seg = &line[start..i];
                job.append(
                    seg,
                    0.0,
                    TextFormat {
                        font_id: font.clone(),
                        color: scale_alpha(num_color, tok_alpha),
                        line_height: lh,
                        ..Default::default()
                    },
                );
                reveal.advance(seg.chars().count());
                continue;
            }

            let ch = line[i..].chars().next().unwrap();
            let next = i + ch.len_utf8();
            job.append(
                &line[i..next],
                0.0,
                TextFormat {
                    font_id: font.clone(),
                    color: scale_alpha(plain_color, tok_alpha),
                    line_height: lh,
                    ..Default::default()
                },
            );
            reveal.advance(1);
            i = next;
        }
    }

    job
}

#[allow(clippy::too_many_arguments)]
fn render_table(
    ui: &mut Ui,
    message_id: &str,
    idx: usize,
    headers: &[String],
    rows: &[Vec<String>],
    max_width: f32,
    colors: &Md3Colors,
    typo: Md3Typography,
) {
    Frame::new()
        .fill(colors.surface_container)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_max_width(max_width);
            ScrollArea::horizontal()
                .id_salt(format!("{message_id}:table:{idx}"))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    egui::Grid::new(format!("{message_id}:grid:{idx}"))
                        .striped(true)
                        .spacing([20.0, 10.0])
                        .show(ui, |ui| {
                            for h in headers {
                                ui.label(
                                    typo.text(TextRole::BodyMedium, h, colors.on_surface)
                                        .strong(),
                                );
                            }
                            ui.end_row();
                            for row in rows {
                                for col_i in 0..headers.len() {
                                    let cell = row.get(col_i).map(String::as_str).unwrap_or("");
                                    ui.label(typo.text(
                                        TextRole::BodyMedium,
                                        cell,
                                        colors.on_surface_variant,
                                    ));
                                }
                                ui.end_row();
                            }
                        });
                });
        });
}
