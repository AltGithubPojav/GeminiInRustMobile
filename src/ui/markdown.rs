//! Kenarlıksız, modern Material Design 3 Markdown oluşturucu ve
//! kelime bazlı yumuşak belirme (smooth fade-in / fluid reveal) motoru.

use crate::backend::stream_parser::{parse_inline_spans, InlineSpan, MarkdownBlock};
use crate::ui::theme::{paint_icon, Md3Colors, Md3Typography, TextRole, UiIcon};
use crate::utils::i18n::{fmt_image_ref_label, t, Lang, TextKey};
use crate::utils::perf::StreamFadeBuffer;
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

fn push_inline_rendered_text(out: &mut String, text: &str) {
    for span in parse_inline_spans(text) {
        match span {
            InlineSpan::Text(s)
            | InlineSpan::Bold(s)
            | InlineSpan::Italic(s)
            | InlineSpan::BoldItalic(s)
            | InlineSpan::Strikethrough(s) => out.push_str(&s),
            InlineSpan::Code(s) => {
                out.push(' ');
                out.push_str(&s);
                out.push(' ');
            }
            InlineSpan::Link { label, .. } => out.push_str(&label),
        }
    }
}

fn push_code_rendered_text(out: &mut String, code: &str) {
    for (idx, line) in code.lines().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }
}

/// Tüm Markdown bloklarının `render_markdown_blocks` içindeki `FadeCursor` ile 1-1 karakter
/// eşleşen düz metnini üretir. Bloklar, liste öğeleri ve tablo satırları arasına `\n` ekler
/// (ancak son aktif bloğun sonuna yapay `\n` koymaz ki yarım cümle erken serbest bırakılmasın).
pub fn blocks_rendered_text(blocks: &[MarkdownBlock]) -> String {
    let mut out = String::new();
    for (idx, block) in blocks.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        match block {
            MarkdownBlock::Heading { text, .. }
            | MarkdownBlock::Paragraph { text }
            | MarkdownBlock::Blockquote { text } => {
                push_inline_rendered_text(&mut out, text);
            }
            MarkdownBlock::CodeBlock { code, .. } => {
                push_code_rendered_text(&mut out, code);
            }
            MarkdownBlock::BulletList { items } => {
                for (item_idx, item) in items.iter().enumerate() {
                    if item_idx > 0 {
                        out.push('\n');
                    }
                    push_inline_rendered_text(&mut out, item);
                }
            }
            MarkdownBlock::OrderedList { items } => {
                for (item_idx, (_, item)) in items.iter().enumerate() {
                    if item_idx > 0 {
                        out.push('\n');
                    }
                    push_inline_rendered_text(&mut out, item);
                }
            }
            MarkdownBlock::Table { headers, rows } => {
                for h in headers {
                    out.push_str(h);
                }
                for row in rows {
                    out.push('\n');
                    for col_i in 0..headers.len() {
                        if let Some(cell) = row.get(col_i) {
                            out.push_str(cell);
                        }
                    }
                }
            }
            MarkdownBlock::HorizontalRule => {
                out.push('\n');
            }
            MarkdownBlock::ImageRef { alt, .. } => {
                out.push_str(alt);
            }
        }
    }
    out
}

/// Tüm Markdown bloklarının `blocks_rendered_text` ve `FadeCursor` ile birebir örtüşen karakter uzunluğu.
pub fn blocks_rendered_char_len(blocks: &[MarkdownBlock]) -> usize {
    blocks_rendered_text(blocks).chars().count()
}

/// Canlı stream sırasında yalnızca yeni eklenen zaman damgalı aralıklarda opaklık (alpha)
/// modülasyonu yapan imleç; tamamlanmış mesajlarda `fade = None` ile 0 maliyetli hızlı yol izler.
struct FadeCursor<'a> {
    offset: usize,
    fade: Option<&'a StreamFadeBuffer>,
    now: Instant,
}

impl<'a> FadeCursor<'a> {
    fn new(fade: Option<&'a StreamFadeBuffer>, now: Instant) -> Self {
        Self {
            offset: 0,
            fade: fade.filter(|f| f.is_active()),
            now,
        }
    }

    fn alpha_at_current(&self) -> f32 {
        match self.fade {
            Some(f) => f.alpha_at(self.offset, self.now),
            None => 1.0,
        }
    }

    fn advance(&mut self, chars: usize) {
        self.offset = self.offset.saturating_add(chars);
    }
}

fn scale_alpha(color: Color32, factor: f32) -> Color32 {
    if factor >= 0.995 {
        return color;
    }
    let a = ((color.a() as f32) * factor.clamp(0.0, 1.0)).round() as u8;
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), a)
}

fn format_with_alpha(base_format: &TextFormat, alpha: f32) -> TextFormat {
    if alpha >= 0.995 {
        return base_format.clone();
    }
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
}

fn slice_by_char_range(text: &str, start_char: usize, end_char: usize) -> &str {
    if start_char >= end_char || text.is_empty() {
        return "";
    }
    let mut start_byte = None;
    let mut end_byte = text.len();
    for (ci, (bi, _)) in text.char_indices().enumerate() {
        if ci == start_char {
            start_byte = Some(bi);
        }
        if ci == end_char {
            end_byte = bi;
            break;
        }
    }
    match start_byte {
        Some(sb) if sb <= end_byte => &text[sb..end_byte],
        _ => "",
    }
}

/// `LayoutJob` içine sıfır layout sıçramasıyla zaman damgalı yumuşak fade-in uygular:
/// - Tüm karakterler her zaman tam metrikleriyle `LayoutJob`'a eklenir (asla daktilo gibi
///   kelime gizleme veya satır atlama titremesi yapmaz).
/// - Yerleşmiş ön kısım tek parçada (%100 opak, 0 bölünme) eklenir.
/// - Yalnızca son ~220 ms içinde gelmiş taze aralıkların renk opaklığı `0.0 -> 1.0` modüle edilir.
fn append_faded_text(
    job: &mut LayoutJob,
    text: &str,
    base_format: &TextFormat,
    cursor: &mut FadeCursor<'_>,
) {
    let char_len = text.chars().count();
    if char_len == 0 {
        return;
    }

    let Some(fade) = cursor.fade else {
        job.append(text, 0.0, base_format.clone());
        cursor.advance(char_len);
        return;
    };

    let runs = fade.slice_alpha_runs(cursor.offset, char_len, cursor.now);
    if runs.len() == 1 && runs[0].2 >= 0.995 {
        job.append(text, 0.0, base_format.clone());
    } else {
        for (start_c, end_c, alpha) in runs {
            let slice = slice_by_char_range(text, start_c, end_c);
            if !slice.is_empty() {
                job.append(slice, 0.0, format_with_alpha(base_format, alpha));
            }
        }
    }
    cursor.advance(char_len);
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
    stream_fade: Option<&StreamFadeBuffer>,
) -> Vec<MarkdownAction> {
    let mut actions = Vec::new();
    let max_width = ui.available_width().max(120.0);
    let mut cursor = FadeCursor::new(stream_fade, Instant::now());

    for (idx, block) in blocks.iter().enumerate() {
        if idx > 0 {
            cursor.advance(1);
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
                    &mut cursor,
                    &mut actions,
                );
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
                    &mut cursor,
                    &mut actions,
                );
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
                    &mut cursor,
                    &mut actions,
                );
            }

            MarkdownBlock::BulletList { items } => {
                for (item_idx, item) in items.iter().enumerate() {
                    if item_idx > 0 {
                        cursor.advance(1);
                    }
                    let bullet_alpha = cursor.alpha_at_current();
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
                                &mut cursor,
                                &mut actions,
                            );
                        });
                    });
                    ui.add_space(4.0);
                }
            }

            MarkdownBlock::OrderedList { items } => {
                for (item_idx, (num, item)) in items.iter().enumerate() {
                    if item_idx > 0 {
                        cursor.advance(1);
                    }
                    let num_alpha = cursor.alpha_at_current();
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
                                &mut cursor,
                                &mut actions,
                            );
                        });
                    });
                    ui.add_space(4.0);
                }
            }

            MarkdownBlock::Blockquote { text } => {
                let bar_alpha = cursor.alpha_at_current();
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
                            &mut cursor,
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
            }

            MarkdownBlock::Table { headers, rows } => {
                render_table(
                    ui,
                    message_id,
                    idx,
                    headers,
                    rows,
                    max_width,
                    colors,
                    typo,
                    &mut cursor,
                );
            }

            MarkdownBlock::HorizontalRule => {
                let hr_alpha = cursor.alpha_at_current();
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(max_width, 12.0), Sense::hover());
                let y = rect.center().y;
                ui.painter().line_segment(
                    [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
                    Stroke::new(1.0, scale_alpha(colors.outline_variant, hr_alpha)),
                );
                cursor.advance(1);
            }

            MarkdownBlock::ImageRef { alt, url } => {
                let alpha = cursor.alpha_at_current();
                if !alt.is_empty() {
                    let safe = is_safe_external_url(url);
                    let resp = ui.add(
                        egui::Label::new(typo.text(
                            TextRole::LabelSmall,
                            fmt_image_ref_label(lang, alt),
                            scale_alpha(colors.on_surface_muted, alpha),
                        ))
                        .sense(if safe { Sense::click() } else { Sense::hover() }),
                    );
                    if safe && resp.clicked() {
                        actions.push(MarkdownAction::OpenUrl(url.clone()));
                    }
                }
                cursor.advance(alt.chars().count());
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
    cursor: &mut FadeCursor<'_>,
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
                    append_faded_text(&mut job, &s, &fmt, cursor);
                }
                InlineSpan::Bold(s) => {
                    let fmt = TextFormat {
                        font_id: bold_font.clone(),
                        color: colors.on_surface,
                        line_height: lh,
                        ..Default::default()
                    };
                    append_faded_text(&mut job, &s, &fmt, cursor);
                }
                InlineSpan::Italic(s) => {
                    let fmt = TextFormat {
                        font_id: base_font.clone(),
                        color: colors.on_surface_variant,
                        italics: true,
                        line_height: lh,
                        ..Default::default()
                    };
                    append_faded_text(&mut job, &s, &fmt, cursor);
                }
                InlineSpan::BoldItalic(s) => {
                    let fmt = TextFormat {
                        font_id: bold_font.clone(),
                        color: colors.on_surface,
                        italics: true,
                        line_height: lh,
                        ..Default::default()
                    };
                    append_faded_text(&mut job, &s, &fmt, cursor);
                }
                InlineSpan::Strikethrough(s) => {
                    let fmt = TextFormat {
                        font_id: base_font.clone(),
                        color: colors.on_surface_muted,
                        strikethrough: Stroke::new(1.0, colors.on_surface_muted),
                        line_height: lh,
                        ..Default::default()
                    };
                    append_faded_text(&mut job, &s, &fmt, cursor);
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
                    append_faded_text(&mut job, &padded, &fmt, cursor);
                }
                InlineSpan::Link { label, .. } => {
                    let fmt = TextFormat {
                        font_id: base_font.clone(),
                        color: colors.primary,
                        underline: Stroke::new(1.0, colors.primary),
                        line_height: lh,
                        ..Default::default()
                    };
                    append_faded_text(&mut job, &label, &fmt, cursor);
                }
            }
        }

        ui.add(egui::Label::new(job).wrap().selectable(true));
        return;
    }

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(2.0, 4.0);
        for span in spans {
            let alpha = cursor.alpha_at_current();
            match span {
                InlineSpan::Text(s) => {
                    cursor.advance(s.chars().count());
                    ui.label(typo.text(role, s, scale_alpha(base_color, alpha)));
                }
                InlineSpan::Bold(s) => {
                    cursor.advance(s.chars().count());
                    ui.label(typo.text_bold(role, s, scale_alpha(colors.on_surface, alpha)));
                }
                InlineSpan::Italic(s) => {
                    cursor.advance(s.chars().count());
                    ui.label(
                        typo.text(role, s, scale_alpha(colors.on_surface_variant, alpha))
                            .italics(),
                    );
                }
                InlineSpan::BoldItalic(s) => {
                    cursor.advance(s.chars().count());
                    ui.label(
                        typo.text_bold(role, s, scale_alpha(colors.on_surface, alpha))
                            .italics(),
                    );
                }
                InlineSpan::Strikethrough(s) => {
                    cursor.advance(s.chars().count());
                    ui.label(
                        typo.text(role, s, scale_alpha(colors.on_surface_muted, alpha))
                            .strikethrough(),
                    );
                }
                InlineSpan::Code(s) => {
                    cursor.advance(s.chars().count() + 2);
                    ui.label(
                        RichText::new(format!(" {s} "))
                            .font(typo.font_id(TextRole::Code))
                            .color(scale_alpha(colors.primary, alpha))
                            .background_color(scale_alpha(colors.inline_code_bg, alpha)),
                    );
                }
                InlineSpan::Link { label, url } => {
                    cursor.advance(label.chars().count());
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
    cursor: &mut FadeCursor<'_>,
    actions: &mut Vec<MarkdownAction>,
) {
    let lang_label = if language.is_empty() {
        t(lang, TextKey::CodeFallbackLang)
    } else {
        language
    };
    let block_alpha = cursor.alpha_at_current();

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
                            let job = highlight_code_job(code, language, colors, typo, cursor);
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
    cursor: &mut FadeCursor<'_>,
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
            let nl_fmt = TextFormat {
                font_id: font.clone(),
                color: plain_color,
                line_height: lh,
                ..Default::default()
            };
            append_faded_text(&mut job, "\n", &nl_fmt, cursor);
        }

        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || (is_hash_comment && trimmed.starts_with('#')) {
            let fmt = TextFormat {
                font_id: font.clone(),
                color: comment_color,
                italics: true,
                line_height: lh,
                ..Default::default()
            };
            append_faded_text(&mut job, line, &fmt, cursor);
            continue;
        }

        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if line[i..].starts_with("//") {
                let seg = &line[i..];
                let fmt = TextFormat {
                    font_id: font.clone(),
                    color: comment_color,
                    italics: true,
                    line_height: lh,
                    ..Default::default()
                };
                append_faded_text(&mut job, seg, &fmt, cursor);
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
                let fmt = TextFormat {
                    font_id: font.clone(),
                    color: str_color,
                    line_height: lh,
                    ..Default::default()
                };
                append_faded_text(&mut job, seg, &fmt, cursor);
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
                let fmt = TextFormat {
                    font_id: font.clone(),
                    color,
                    line_height: lh,
                    ..Default::default()
                };
                append_faded_text(&mut job, word, &fmt, cursor);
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
                let fmt = TextFormat {
                    font_id: font.clone(),
                    color: num_color,
                    line_height: lh,
                    ..Default::default()
                };
                append_faded_text(&mut job, seg, &fmt, cursor);
                continue;
            }

            let ch = line[i..].chars().next().unwrap();
            let next = i + ch.len_utf8();
            let fmt = TextFormat {
                font_id: font.clone(),
                color: plain_color,
                line_height: lh,
                ..Default::default()
            };
            append_faded_text(&mut job, &line[i..next], &fmt, cursor);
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
    cursor: &mut FadeCursor<'_>,
) {
    let table_alpha = cursor.alpha_at_current();
    Frame::new()
        .fill(scale_alpha(colors.surface_container, table_alpha))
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
                                let a = cursor.alpha_at_current();
                                cursor.advance(h.chars().count());
                                ui.label(
                                    typo.text(
                                        TextRole::BodyMedium,
                                        h,
                                        scale_alpha(colors.on_surface, a),
                                    )
                                    .strong(),
                                );
                            }
                            ui.end_row();
                            for row in rows {
                                cursor.advance(1);
                                for col_i in 0..headers.len() {
                                    let cell = row.get(col_i).map(String::as_str).unwrap_or("");
                                    let a = cursor.alpha_at_current();
                                    cursor.advance(cell.chars().count());
                                    ui.label(typo.text(
                                        TextRole::BodyMedium,
                                        cell,
                                        scale_alpha(colors.on_surface_variant, a),
                                    ));
                                }
                                ui.end_row();
                            }
                        });
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::stream_parser::StreamParser;

    #[test]
    fn markdown_rendered_char_len_tracks_formatted_blocks_and_slices_utf8_cleanly() {
        let mut p = StreamParser::new();
        p.reconcile_snapshot("## Başlık\n\nMerhaba **kalın** ve `kod`.\n\n- Öğe 1\n- Öğe 2");
        let text = blocks_rendered_text(p.blocks());
        assert_eq!(text, "Başlık\nMerhaba kalın ve  kod .\nÖğe 1\nÖğe 2");
        let len = blocks_rendered_char_len(p.blocks());
        // "Başlık"(6) + '\n'(1) + "Merhaba kalın ve  kod ."(23) + '\n'(1) + "Öğe 1"(5) + '\n'(1) + "Öğe 2"(5) = 42
        assert_eq!(len, 42);

        // Türkçe çok-baytlı UTF-8 karakterlerde panik olmadan doğru dilimleme
        assert_eq!(slice_by_char_range("Öğrenci Şehir", 0, 7), "Öğrenci");
        assert_eq!(slice_by_char_range("Öğrenci Şehir", 8, 13), "Şehir");
    }
}
