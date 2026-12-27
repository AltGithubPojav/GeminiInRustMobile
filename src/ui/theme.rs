//! Orijinal Google Gemini web arayüzüne birebir uyumlu Material Design 3
//! renk paleti, kenarlıksız (borderless) modern `egui` stilleri, yüksek DPI
//! tipografi ölçeği ve vektörel Material Symbols ikon çizicileri.

use egui::epaint::text::VariationCoords;
use egui::epaint::FontColorTransferFunction;
use egui::{
    pos2, vec2, Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId,
    FontTweak, Pos2, Rect, RichText, Shadow, Stroke, Style, Ui, Vec2, Visuals,
};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;

mod embedded_fonts {
    include!(concat!(env!("OUT_DIR"), "/embedded_fonts.rs"));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

/// Orijinal Google Gemini tasarım token'ları.
#[derive(Debug, Clone, Copy)]
pub struct Md3Colors {
    /// Ana sohbet kanvası (`#131314`)
    pub surface: Color32,
    /// En derin yüzey (`#0F0F10`)
    pub surface_container_lowest: Color32,
    /// Sol menü (sidebar) ve alt yazma kutusu (`#1E1F20`)
    pub surface_container_low: Color32,
    /// Kart / composer / popover yüzeyi (`#1E1F20`)
    pub surface_container: Color32,
    /// Hover / aktif buton / hap (pill) yüzeyi (`#282A2C`)
    pub surface_container_high: Color32,
    /// İkinci kademe aktif/basılı yüzey (`#333537`)
    pub surface_container_highest: Color32,

    /// Ana metin (`#E3E3E3`)
    pub on_surface: Color32,
    /// İkincil metin (`#C4C7C5`)
    pub on_surface_variant: Color32,
    /// Soluk metin ve pasif ikonlar (`rgba(255,255,255,0.55)`)
    pub on_surface_muted: Color32,
    /// Çok ince ayırıcılar
    pub outline_variant: Color32,

    /// Vurgu mavisi (`#A8C7FA`)
    pub primary: Color32,
    pub on_primary: Color32,
    /// Kullanıcı mesaj baloncuğu (`#282A2C`)
    pub user_bubble: Color32,

    /// Semantik durum renkleri
    pub error: Color32,
    pub error_container: Color32,
    pub on_error_container: Color32,
    pub success: Color32,
    pub warning: Color32,

    /// Kod blokları
    pub code_bg: Color32,
    pub code_header_bg: Color32,
    pub inline_code_bg: Color32,

    /// LumaVeil geçiş tonları
    pub gemini_violet: Color32,
    pub gemini_magenta: Color32,
    pub gemini_cyan: Color32,
}

impl Md3Colors {
    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::dark(),
            ThemeMode::Light => Self::light(),
        }
    }

    /// Orijinal Google Gemini koyu tema paleti (`#131314`, `#1E1F20`, `#282A2C`, `#E3E3E3`, `#C4C7C5`, `#A8C7FA`).
    pub fn dark() -> Self {
        Self {
            surface: Color32::from_rgb(0x13, 0x13, 0x14),                  // #131314
            surface_container_lowest: Color32::from_rgb(0x0F, 0x0F, 0x10), // #0F0F10
            surface_container_low: Color32::from_rgb(0x1E, 0x1F, 0x20),    // #1E1F20 (sidebar)
            surface_container: Color32::from_rgb(0x1E, 0x1F, 0x20),        // #1E1F20 (composer & menu)
            surface_container_high: Color32::from_rgb(0x28, 0x2A, 0x2C),   // #282A2C (hover/pill)
            surface_container_highest: Color32::from_rgb(0x33, 0x35, 0x37),// #333537 (active)

            on_surface: Color32::from_rgb(0xEA, 0xEC, 0xF0),               // Keskin parlak beyaz-gri (DirectWrite eşdeğeri)
            on_surface_variant: Color32::from_rgb(0xCF, 0xD3, 0xD1),       // Okunaklı ikincil metin
            on_surface_muted: Color32::from_rgba_unmultiplied(255, 255, 255, 168), // Soluk ama net alt başlık/placeholder
            outline_variant: Color32::from_rgba_unmultiplied(255, 255, 255, 20),

            primary: Color32::from_rgb(0xA8, 0xC7, 0xFA),                  // #A8C7FA
            on_primary: Color32::from_rgb(0x06, 0x2E, 0x6F),               // #062E6F
            user_bubble: Color32::from_rgb(0x28, 0x2A, 0x2C),              // #282A2C

            error: Color32::from_rgb(0xF2, 0xB8, 0xB5),
            error_container: Color32::from_rgb(0x4E, 0x1F, 0x21),
            on_error_container: Color32::from_rgb(0xF9, 0xDE, 0xDC),
            success: Color32::from_rgb(0x81, 0xC9, 0x95),
            warning: Color32::from_rgb(0xFD, 0xD6, 0x63),

            code_bg: Color32::from_rgb(0x1A, 0x1B, 0x1D),
            code_header_bg: Color32::from_rgb(0x22, 0x23, 0x26),
            inline_code_bg: Color32::from_rgb(0x28, 0x2A, 0x2C),

            gemini_violet: Color32::from_rgb(0x9B, 0x8A, 0xFB),
            gemini_magenta: Color32::from_rgb(0xD5, 0x7E, 0xA8),
            gemini_cyan: Color32::from_rgb(0x6D, 0xD5, 0xFA),
        }
    }

    /// Temiz Material Design 3 açık tema paleti.
    pub fn light() -> Self {
        Self {
            surface: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            surface_container_lowest: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            surface_container_low: Color32::from_rgb(0xF0, 0xF4, 0xF9),
            surface_container: Color32::from_rgb(0xF0, 0xF4, 0xF9),
            surface_container_high: Color32::from_rgb(0xE9, 0xEE, 0xF6),
            surface_container_highest: Color32::from_rgb(0xDD, 0xE3, 0xEA),

            on_surface: Color32::from_rgb(0x1F, 0x1F, 0x1F),
            on_surface_variant: Color32::from_rgb(0x44, 0x47, 0x46),
            on_surface_muted: Color32::from_rgb(0x74, 0x77, 0x75),
            outline_variant: Color32::from_rgba_unmultiplied(0, 0, 0, 14),

            primary: Color32::from_rgb(0x0B, 0x57, 0xD0),
            on_primary: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            user_bubble: Color32::from_rgb(0xE9, 0xEE, 0xF6),

            error: Color32::from_rgb(0xB3, 0x26, 0x1E),
            error_container: Color32::from_rgb(0xF9, 0xDE, 0xDC),
            on_error_container: Color32::from_rgb(0x41, 0x0E, 0x0B),
            success: Color32::from_rgb(0x18, 0x80, 0x38),
            warning: Color32::from_rgb(0xB8, 0x6E, 0x00),

            code_bg: Color32::from_rgb(0xF4, 0xF6, 0xFA),
            code_header_bg: Color32::from_rgb(0xE8, 0xEE, 0xF6),
            inline_code_bg: Color32::from_rgb(0xE9, 0xEE, 0xF6),

            gemini_violet: Color32::from_rgb(0x8E, 0x66, 0xD6),
            gemini_magenta: Color32::from_rgb(0xD2, 0x56, 0x82),
            gemini_cyan: Color32::from_rgb(0x1E, 0xA7, 0xC9),
        }
    }
}

/// Ayrı `Medium` font ailesi (sol üst "Gemini", "Yeni sohbet", sohbet başlıkları, butonlar, model seçici).
pub fn font_family_medium() -> FontFamily {
    FontFamily::Name("Medium".into())
}

/// Ayrı `Bold` font ailesi (Markdown `**kalın**` metinler, H1 başlıklar ve birincil aksiyonlar).
pub fn font_family_bold() -> FontFamily {
    FontFamily::Name("Bold".into())
}

/// Material Design 3 tipografi rolleri (Google Sans / Google Sans Text ölçeği).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextRole {
    Display,
    Headline,
    Title,
    BodyLarge,
    BodyMedium,
    LabelSmall,
    Code,
}

#[derive(Debug, Clone, Copy)]
pub struct Md3Typography {
    pub scale: f32,
}

impl Md3Typography {
    pub fn new(scale: f32) -> Self {
        Self {
            scale: scale.clamp(0.85, 1.35),
        }
    }

    pub fn size(self, role: TextRole) -> f32 {
        let base = match role {
            TextRole::Display => 35.0,
            TextRole::Headline => 23.5,
            TextRole::Title => 18.5,
            TextRole::BodyLarge => 16.0,
            TextRole::BodyMedium => 14.5,
            TextRole::LabelSmall => 12.5,
            TextRole::Code => 14.0,
        };
        (base * self.scale * 2.0).round() / 2.0
    }

    pub fn line_height(self, role: TextRole) -> f32 {
        let ratio = match role {
            TextRole::Display => 1.22,
            TextRole::Headline => 1.30,
            TextRole::Title => 1.34,
            TextRole::BodyLarge => 1.60,
            TextRole::BodyMedium => 1.44,
            TextRole::LabelSmall => 1.32,
            TextRole::Code => 1.50,
        };
        (self.size(role) * ratio).round()
    }

    pub fn font_id(self, role: TextRole) -> FontId {
        let family = match role {
            TextRole::Code => FontFamily::Monospace,
            TextRole::Headline => font_family_bold(),
            TextRole::Display | TextRole::Title => font_family_medium(),
            _ => FontFamily::Proportional,
        };
        FontId::new(self.size(role), family)
    }

    pub fn font_id_medium(self, role: TextRole) -> FontId {
        FontId::new(self.size(role), font_family_medium())
    }

    pub fn font_id_bold(self, role: TextRole) -> FontId {
        FontId::new(self.size(role), font_family_bold())
    }

    pub fn text(self, role: TextRole, content: impl Into<String>, color: Color32) -> RichText {
        RichText::new(content)
            .font(self.font_id(role))
            .line_height(Some(self.line_height(role)))
            .color(color)
    }

    pub fn text_medium(
        self,
        role: TextRole,
        content: impl Into<String>,
        color: Color32,
    ) -> RichText {
        RichText::new(content)
            .font(self.font_id_medium(role))
            .line_height(Some(self.line_height(role)))
            .color(color)
    }

    pub fn text_bold(self, role: TextRole, content: impl Into<String>, color: Color32) -> RichText {
        RichText::new(content)
            .font(self.font_id_bold(role))
            .line_height(Some(self.line_height(role)))
            .color(color)
    }
}

/// Çoklu ağırlıklı `Google Sans` (`Regular`, `Google Sans Text`, `Medium`, `Bold`) fontlarını
/// `FontFamily::Proportional`, `FontFamily::Name("Medium")` ve `FontFamily::Name("Bold")`
/// ailelerine yerleştirir; eksik ağırlıklar için `SegUIVar.ttf` değişken ağırlık ekseni
/// (`wght=540` / `wght=680`) ve `Segoe UI Emoji` / `Segoe UI Symbol` yedeklerini bağlar.
pub fn build_font_definitions() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();

    // Google Sans optik yüksekliğini Chrome'daki Google Sans Flex dolgunluğuna dengeleyen ölçek
    let gs_tweak = FontTweak {
        scale: 1.06,
        ..Default::default()
    };

    let mut proportional_prefix: Vec<String> = Vec::new();
    let mut medium_prefix: Vec<String> = Vec::new();
    let mut bold_prefix: Vec<String> = Vec::new();

    // 1. Sohbet gövde metinleri: GoogleSansText-Regular varsa birincil, ardından GoogleSans-Regular
    if let Some(bytes) = embedded_fonts::GOOGLE_SANS_TEXT_REGULAR {
        fonts.font_data.insert(
            "google_sans_text_regular".to_owned(),
            Arc::new(FontData::from_static(bytes).tweak(gs_tweak.clone())),
        );
        proportional_prefix.push("google_sans_text_regular".to_owned());
    }

    if let Some(bytes) = embedded_fonts::GOOGLE_SANS_REGULAR {
        fonts.font_data.insert(
            "google_sans_regular".to_owned(),
            Arc::new(FontData::from_static(bytes).tweak(gs_tweak.clone())),
        );
        proportional_prefix.push("google_sans_regular".to_owned());
    }

    // 2. Medium ağırlığı: GoogleSans-Medium / GoogleSansText-Medium gömülüyse birincil
    if let Some(bytes) = embedded_fonts::GOOGLE_SANS_MEDIUM {
        fonts.font_data.insert(
            "google_sans_medium".to_owned(),
            Arc::new(FontData::from_static(bytes).tweak(gs_tweak.clone())),
        );
        medium_prefix.push("google_sans_medium".to_owned());
    }

    // 3. Bold ağırlığı: GoogleSans-Bold / GoogleSansText-Bold gömülüyse birincil
    if let Some(bytes) = embedded_fonts::GOOGLE_SANS_BOLD {
        fonts.font_data.insert(
            "google_sans_bold".to_owned(),
            Arc::new(FontData::from_static(bytes).tweak(gs_tweak)),
        );
        bold_prefix.push("google_sans_bold".to_owned());
    }

    // 4. Windows sistem fontları: değişken ağırlıklı SegUIVar.ttf (veya statik Semibold/Bold)
    //    - Medium/Bold Google Sans dosyaları henüz assets/fonts/ içinde yoksa bile arayüz
    //      başlıkları, kenar çubuğu, butonlar ve Markdown **kalın** metinler gerçek 540/680
    //      ağırlığıyla dolgun ve keskin görünür.
    let segui_var_blob: Option<Arc<dyn AsRef<[u8]> + Send + Sync>> =
        try_read_font(r"C:\Windows\Fonts\SegUIVar.ttf")
            .map(|b| Arc::new(b) as Arc<dyn AsRef<[u8]> + Send + Sync>);

    if let Some(blob) = &segui_var_blob {
        let reg_var = FontData::from_blob(Arc::clone(blob), 0).tweak(FontTweak {
            coords: VariationCoords::new([(b"wght", 430.0), (b"opsz", 16.0)]),
            ..Default::default()
        });
        fonts
            .font_data
            .insert("windows_ui_regular".to_owned(), Arc::new(reg_var));
        proportional_prefix.push("windows_ui_regular".to_owned());

        let med_var = FontData::from_blob(Arc::clone(blob), 0).tweak(FontTweak {
            scale: 1.02,
            coords: VariationCoords::new([(b"wght", 545.0), (b"opsz", 16.0)]),
            ..Default::default()
        });
        fonts
            .font_data
            .insert("windows_ui_medium".to_owned(), Arc::new(med_var));
        medium_prefix.push("windows_ui_medium".to_owned());

        let bold_var = FontData::from_blob(Arc::clone(blob), 0).tweak(FontTweak {
            scale: 1.02,
            coords: VariationCoords::new([(b"wght", 690.0), (b"opsz", 16.0)]),
            ..Default::default()
        });
        fonts
            .font_data
            .insert("windows_ui_bold".to_owned(), Arc::new(bold_var));
        bold_prefix.push("windows_ui_bold".to_owned());
    } else {
        if let Some(bytes) = try_read_font(r"C:\Windows\Fonts\segoeui.ttf") {
            fonts.font_data.insert(
                "windows_ui_regular".to_owned(),
                Arc::new(FontData::from_owned(bytes)),
            );
            proportional_prefix.push("windows_ui_regular".to_owned());
        }
        if let Some(bytes) = try_read_font(r"C:\Windows\Fonts\seguisb.ttf") {
            fonts.font_data.insert(
                "windows_ui_medium".to_owned(),
                Arc::new(FontData::from_owned(bytes)),
            );
            medium_prefix.push("windows_ui_medium".to_owned());
        }
        if let Some(bytes) = try_read_font(r"C:\Windows\Fonts\segoeuib.ttf") {
            fonts.font_data.insert(
                "windows_ui_bold".to_owned(),
                Arc::new(FontData::from_owned(bytes)),
            );
            bold_prefix.push("windows_ui_bold".to_owned());
        }
    }

    // Google Sans Regular'ı Medium/Bold yedek zincirinde de tut
    if fonts.font_data.contains_key("google_sans_regular") {
        if !medium_prefix.iter().any(|k| k == "google_sans_regular") {
            medium_prefix.push("google_sans_regular".to_owned());
        }
        if !bold_prefix.iter().any(|k| k == "google_sans_regular") {
            bold_prefix.push("google_sans_regular".to_owned());
        }
    }

    // 5. Emoji & özel sembol yedekleri (hiçbir karakter kutucuk çıkmasın)
    if let Some(bytes) = try_read_font(r"C:\Windows\Fonts\seguiemj.ttf") {
        fonts.font_data.insert(
            "windows_segoe_emoji".to_owned(),
            Arc::new(FontData::from_owned(bytes)),
        );
        proportional_prefix.push("windows_segoe_emoji".to_owned());
        medium_prefix.push("windows_segoe_emoji".to_owned());
        bold_prefix.push("windows_segoe_emoji".to_owned());
    }

    if let Some(bytes) = try_read_font(r"C:\Windows\Fonts\seguisym.ttf") {
        fonts.font_data.insert(
            "windows_segoe_symbol".to_owned(),
            Arc::new(FontData::from_owned(bytes)),
        );
        proportional_prefix.push("windows_segoe_symbol".to_owned());
        medium_prefix.push("windows_segoe_symbol".to_owned());
        bold_prefix.push("windows_segoe_symbol".to_owned());
    }

    let base_proportional = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();

    let mut final_proportional = proportional_prefix;
    final_proportional.extend(base_proportional.iter().cloned());
    fonts
        .families
        .insert(FontFamily::Proportional, final_proportional);

    let mut final_medium = medium_prefix;
    final_medium.extend(base_proportional.iter().cloned());
    fonts.families.insert(font_family_medium(), final_medium);

    let mut final_bold = bold_prefix;
    final_bold.extend(base_proportional);
    fonts.families.insert(font_family_bold(), final_bold);

    // 6. Kod blokları için keskin monospace fontu + emoji/sembol yedeği
    let mono_candidates = [
        r"C:\Windows\Fonts\CascadiaCode.ttf",
        r"C:\Windows\Fonts\CascadiaMono.ttf",
        r"C:\Windows\Fonts\JetBrainsMono-Regular.ttf",
        r"C:\Windows\Fonts\consola.ttf",
    ];
    let mut mono_prefix: Vec<String> = Vec::new();
    for candidate in mono_candidates {
        if let Some(bytes) = try_read_font(candidate) {
            fonts.font_data.insert(
                "windows_mono".to_owned(),
                Arc::new(FontData::from_owned(bytes)),
            );
            mono_prefix.push("windows_mono".to_owned());
            break;
        }
    }
    if fonts.font_data.contains_key("google_sans_regular") {
        mono_prefix.push("google_sans_regular".to_owned());
    }
    if fonts.font_data.contains_key("windows_ui_regular") {
        mono_prefix.push("windows_ui_regular".to_owned());
    }
    if fonts.font_data.contains_key("windows_segoe_emoji") {
        mono_prefix.push("windows_segoe_emoji".to_owned());
    }
    if fonts.font_data.contains_key("windows_segoe_symbol") {
        mono_prefix.push("windows_segoe_symbol".to_owned());
    }

    let base_mono = fonts
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();
    mono_prefix.extend(base_mono);
    fonts.families.insert(FontFamily::Monospace, mono_prefix);

    fonts
}

pub fn configure_fonts(ctx: &Context) {
    ctx.set_fonts(build_font_definitions());
}

fn try_read_font(path: &str) -> Option<Vec<u8>> {
    let p = Path::new(path);
    if p.is_file() {
        std::fs::read(p).ok()
    } else {
        None
    }
}

/// Kenarlıksız (borderless), yuvarlatılmış, ferah orijinal Gemini `egui` stilini uygular.
pub fn apply_theme(
    ctx: &Context,
    mode: ThemeMode,
    font_scale: f32,
    high_contrast: bool,
) -> (Md3Colors, Md3Typography) {
    let mut colors = Md3Colors::for_mode(mode);
    if high_contrast {
        match mode {
            ThemeMode::Dark => {
                colors.on_surface = Color32::WHITE;
                colors.on_surface_variant = Color32::from_rgb(0xE0, 0xE3, 0xE6);
                colors.outline_variant = Color32::from_rgba_unmultiplied(255, 255, 255, 42);
            }
            ThemeMode::Light => {
                colors.on_surface = Color32::BLACK;
                colors.on_surface_variant = Color32::from_rgb(0x20, 0x21, 0x24);
                colors.outline_variant = Color32::from_rgba_unmultiplied(0, 0, 0, 36);
            }
        }
    }
    let typo = Md3Typography::new(font_scale);

    let mut visuals = match mode {
        ThemeMode::Dark => Visuals::dark(),
        ThemeMode::Light => Visuals::light(),
    };

    // Koyu temada sRGB harmanlama kaynaklı harf incelmesini gider (DirectWrite/Skia eşdeğeri dolgunluk)
    visuals.text_options.color_transfer_function = match mode {
        ThemeMode::Dark => FontColorTransferFunction::Gamma(0.36),
        ThemeMode::Light => FontColorTransferFunction::LIGHT_MODE_DEFAULT,
    };
    visuals.text_options.font_hinting = true;
    visuals.text_options.subpixel_binning = true;

    visuals.panel_fill = colors.surface;
    visuals.window_fill = colors.surface_container;
    visuals.extreme_bg_color = colors.surface_container_lowest;
    visuals.faint_bg_color = colors.surface_container_low;
    visuals.override_text_color = Some(colors.on_surface);
    visuals.hyperlink_color = colors.primary;
    visuals.error_fg_color = colors.error;
    visuals.warn_fg_color = colors.warning;

    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(
        colors.primary.r(),
        colors.primary.g(),
        colors.primary.b(),
        68,
    );
    visuals.selection.stroke = Stroke::NONE;

    visuals.window_corner_radius = CornerRadius::same(18);
    visuals.window_stroke = Stroke::new(1.0, colors.outline_variant);
    visuals.window_shadow = Shadow {
        offset: [0, 8],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(if mode == ThemeMode::Dark { 128 } else { 36 }),
    };
    visuals.popup_shadow = Shadow {
        offset: [0, 6],
        blur: 20,
        spread: 0,
        color: Color32::from_black_alpha(if mode == ThemeMode::Dark { 115 } else { 28 }),
    };

    // Klasik sert egui kenarlıklarını tamamen kaldırıyoruz (border: 0px none).
    visuals.widgets.noninteractive.bg_fill = colors.surface_container;
    visuals.widgets.noninteractive.weak_bg_fill = Color32::TRANSPARENT;
    visuals.widgets.noninteractive.bg_stroke = Stroke::NONE;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, colors.on_surface);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(14);

    visuals.widgets.inactive.bg_fill = Color32::TRANSPARENT;
    visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
    visuals.widgets.inactive.bg_stroke = Stroke::NONE;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, colors.on_surface);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(18);

    visuals.widgets.hovered.bg_fill = colors.surface_container_high;
    visuals.widgets.hovered.weak_bg_fill = colors.surface_container_high;
    visuals.widgets.hovered.bg_stroke = Stroke::NONE;
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, colors.on_surface);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(18);
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = colors.surface_container_highest;
    visuals.widgets.active.weak_bg_fill = colors.surface_container_highest;
    visuals.widgets.active.bg_stroke = Stroke::NONE;
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, colors.on_surface);
    visuals.widgets.active.corner_radius = CornerRadius::same(18);
    visuals.widgets.active.expansion = 0.0;

    visuals.widgets.open.bg_fill = colors.surface_container_high;
    visuals.widgets.open.bg_stroke = Stroke::NONE;
    visuals.widgets.open.fg_stroke = Stroke::new(1.0, colors.on_surface);
    visuals.widgets.open.corner_radius = CornerRadius::same(18);

    let mut style = Style {
        visuals,
        ..Default::default()
    };
    style.spacing.item_spacing = vec2(8.0, 6.0);
    style.spacing.button_padding = vec2(12.0, 7.0);
    style.spacing.window_margin = egui::Margin::same(16);
    style.spacing.scroll.bar_width = 6.0;
    style.spacing.scroll.floating = true;
    style.spacing.scroll.floating_width = 4.0;
    style.interaction.tooltip_delay = 0.4;

    use egui::TextStyle;
    style
        .text_styles
        .insert(TextStyle::Heading, typo.font_id(TextRole::Headline));
    style
        .text_styles
        .insert(TextStyle::Body, typo.font_id(TextRole::BodyLarge));
    style
        .text_styles
        .insert(TextStyle::Button, typo.font_id_medium(TextRole::BodyMedium));
    style
        .text_styles
        .insert(TextStyle::Small, typo.font_id(TextRole::LabelSmall));
    style
        .text_styles
        .insert(TextStyle::Monospace, typo.font_id(TextRole::Code));

    let egui_theme = match mode {
        ThemeMode::Dark => egui::Theme::Dark,
        ThemeMode::Light => egui::Theme::Light,
    };
    ctx.set_theme(egui_theme);
    ctx.set_style_of(egui_theme, style);
    (colors, typo)
}

// ---------------------------------------------------------------------------
// Saf vektörel Material Symbols benzeri ikonlar (0 kaba ASCII / keskin çizgi)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum UiIcon {
    Search,
    SideNav,
    NewChat,
    Plus,
    Close,
    ChevronDown,
    ChevronRight,
    SendArrow,
    StopSquare,
    SettingsGear,
    Pin,
    Filter,
    Paperclip,
    ClipboardImage,
    Copy,
    Check,
    ThemeSunMoon,
    Refresh,
    UserCircle,
}

/// 36×36 (veya özel boyutlu) tam dairesel (`radius: 9999px`) kenarlıksız ikon butonu.
pub fn icon_circle_button(
    ui: &mut Ui,
    icon: UiIcon,
    size: f32,
    icon_color: Color32,
    hover_fill: Color32,
    active_fill: Option<Color32>,
    tooltip: &str,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::click());
    let bg = if let Some(active) = active_fill {
        active
    } else if resp.is_pointer_button_down_on() {
        Color32::from_rgba_unmultiplied(hover_fill.r(), hover_fill.g(), hover_fill.b(), 235)
    } else if resp.hovered() {
        hover_fill
    } else {
        Color32::TRANSPARENT
    };

    if bg != Color32::TRANSPARENT {
        ui.painter().circle_filled(rect.center(), size * 0.5, bg);
    }
    paint_icon(ui.painter(), rect.center(), size * 0.46, icon, icon_color);

    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tooltip)
}

/// `assets/Google_Gemini_icon_2025.svg` resmi Gemini simgesi (derleme zamanında gömülü).
const GEMINI_ICON_SVG_BYTES: &[u8] = include_bytes!("../../assets/Google_Gemini_icon_2025.svg");

/// Gerçek `Google_Gemini_icon_2025.svg` dosyasını `resvg` ile istenen piksel boyutunda
/// yüksek çözünürlüklü (supersampled) olarak rasterize eder.
/// Dönüş: `(premultiplied_rgba, unpremultiplied_rgba)`.
pub fn rasterize_gemini_svg(size_px: u32) -> Option<(Vec<u8>, Vec<u8>)> {
    let side = size_px.max(16);
    let opts = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(GEMINI_ICON_SVG_BYTES, &opts).ok()?;
    let tree_size = tree.size();
    if tree_size.width() <= 0.0 || tree_size.height() <= 0.0 {
        return None;
    }

    let mut pixmap = resvg::tiny_skia::Pixmap::new(side, side)?;
    let sx = side as f32 / tree_size.width();
    let sy = side as f32 / tree_size.height();
    let scale = sx.min(sy);
    let tx = (side as f32 - tree_size.width() * scale) * 0.5;
    let ty = (side as f32 - tree_size.height() * scale) * 0.5;
    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(tx, ty);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    let premul = pixmap.data().to_vec();
    let mut unpremul = vec![0u8; premul.len()];
    for (src, dst) in premul
        .as_chunks::<4>()
        .0
        .iter()
        .zip(unpremul.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = src[3];
        if a == 0 {
            *dst = [0, 0, 0, 0];
        } else if a == 255 {
            *dst = *src;
        } else {
            let af = a as f32 / 255.0;
            dst[0] = ((src[0] as f32 / af).min(255.0)).round() as u8;
            dst[1] = ((src[1] as f32 / af).min(255.0)).round() as u8;
            dst[2] = ((src[2] as f32 / af).min(255.0)).round() as u8;
            dst[3] = a;
        }
    }

    Some((premul, unpremul))
}

/// 4x+ supersampling (256×256) ve trilinear mipmap ile jilet gibi pürüzsüz Gemini SVG dokusu yükler.
pub fn load_gemini_logo_texture(ctx: &Context) -> Option<egui::TextureHandle> {
    const TEX_SIZE: u32 = 256;
    let (premul, _) = rasterize_gemini_svg(TEX_SIZE)?;
    let image = egui::ColorImage::from_rgba_premultiplied([TEX_SIZE as usize, TEX_SIZE as usize], &premul);
    let options = egui::TextureOptions {
        magnification: egui::TextureFilter::Linear,
        minification: egui::TextureFilter::Linear,
        mipmap_mode: Some(egui::TextureFilter::Linear),
        ..Default::default()
    };
    Some(ctx.load_texture("gemini_official_svg_icon", image, options))
}

/// Gerçek SVG'den yüklenmiş yüksek çözünürlüklü Gemini yıldızını çizer.
pub fn paint_gemini_logo(
    painter: &egui::Painter,
    center: Pos2,
    size: f32,
    logo_texture: Option<&egui::TextureHandle>,
) {
    if let Some(tex) = logo_texture {
        let rect = Rect::from_center_size(center, Vec2::splat(size));
        painter.image(
            tex.id(),
            rect,
            Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        paint_gemini_sparkle_fallback(painter, center, size);
    }
}

/// Yalnızca SVG dokusu yüklenemezse kullanılan acil yedek yıldız çizici.
fn paint_gemini_sparkle_fallback(painter: &egui::Painter, center: Pos2, size: f32) {
    let r = size * 0.5;
    let inner = r * 0.26;

    // 8 dış/iç tepe noktası saat yönünde (üst -> sağ -> alt -> sol)
    let pts = [
        (pos2(center.x, center.y - r), Color32::from_rgb(0xEA, 0x43, 0x35)),            // Üst: Kırmızı
        (pos2(center.x + inner, center.y - inner), Color32::from_rgb(0x6D, 0x7A, 0xE8)), // Üst-sağ iç
        (pos2(center.x + r, center.y), Color32::from_rgb(0x42, 0x85, 0xF4)),            // Sağ: Mavi
        (pos2(center.x + inner, center.y + inner), Color32::from_rgb(0x36, 0x9A, 0xB8)), // Alt-sağ iç
        (pos2(center.x, center.y + r), Color32::from_rgb(0x34, 0xA8, 0x53)),            // Alt: Yeşil
        (pos2(center.x - inner, center.y + inner), Color32::from_rgb(0x95, 0xC6, 0x3B)), // Alt-sol iç
        (pos2(center.x - r, center.y), Color32::from_rgb(0xFB, 0xBC, 0x05)),            // Sol: Sarı
        (pos2(center.x - inner, center.y - inner), Color32::from_rgb(0xF2, 0x83, 0x22)), // Üst-sol iç
    ];

    let mut mesh = egui::Mesh::default();
    mesh.vertices.push(egui::epaint::Vertex {
        pos: center,
        uv: Pos2::ZERO,
        color: Color32::from_rgb(0x4E, 0x8F, 0xF5),
    });

    for &(pos, color) in &pts {
        mesh.vertices.push(egui::epaint::Vertex {
            pos,
            uv: Pos2::ZERO,
            color,
        });
    }

    for i in 0..8u32 {
        let next = if i == 7 { 1 } else { i + 2 };
        mesh.indices.extend_from_slice(&[0, i + 1, next]);
    }

    painter.add(egui::Shape::mesh(mesh));
}

/// Bir `ColorImage` profil fotoğrafını keskin, anti-aliased dairesel avatara dönüştürür.
pub fn make_circular_avatar(src: &egui::ColorImage) -> egui::ColorImage {
    let [w, h] = src.resolution();
    let src_pixels = src.pixels();
    let side = w.min(h).max(1);
    let x_off = (w - side) / 2;
    let y_off = (h - side) / 2;
    let center = (side as f32 - 1.0) * 0.5;
    let radius = side as f32 * 0.5 - 0.5;

    let mut rgba = Vec::with_capacity(side * side * 4);
    for y in 0..side {
        for x in 0..side {
            let p = src_pixels[(y + y_off) * w + (x + x_off)];
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let coverage = (radius + 0.6 - dist).clamp(0.0, 1.0);
            let alpha = ((p.a() as f32) * coverage).round() as u8;
            rgba.extend_from_slice(&[p.r(), p.g(), p.b(), alpha]);
        }
    }

    egui::ColorImage::from_rgba_unmultiplied([side, side], &rgba)
}

pub fn paint_icon(
    painter: &egui::Painter,
    c: Pos2,
    size: f32,
    icon: UiIcon,
    color: Color32,
) {
    let r = size * 0.5;
    let stroke = Stroke::new((size * 0.105).clamp(1.25, 1.85), color);

    match icon {
        UiIcon::Search => {
            let lens_c = pos2(c.x - r * 0.15, c.y - r * 0.15);
            let lens_r = r * 0.56;
            painter.circle_stroke(lens_c, lens_r, stroke);
            let handle_start = lens_c + vec2(lens_r * 0.72, lens_r * 0.72);
            let handle_end = pos2(c.x + r * 0.85, c.y + r * 0.85);
            painter.line_segment([handle_start, handle_end], stroke);
        }
        UiIcon::SideNav => {
            let box_rect = Rect::from_center_size(c, vec2(size * 0.96, size * 0.82));
            painter.rect_stroke(box_rect, CornerRadius::same(3), stroke, egui::StrokeKind::Middle);
            let divider_x = box_rect.left() + box_rect.width() * 0.34;
            painter.line_segment(
                [pos2(divider_x, box_rect.top()), pos2(divider_x, box_rect.bottom())],
                stroke,
            );
        }
        UiIcon::NewChat => {
            // Yuvarlatılmış kare + sağ üstte ince kalem çizgisi
            let b = Rect::from_center_size(c, vec2(size * 0.84, size * 0.84));
            painter.line_segment([pos2(b.left(), b.top() + r * 0.3), pos2(b.left(), b.bottom())], stroke);
            painter.line_segment([pos2(b.left(), b.bottom()), pos2(b.right() - r * 0.2, b.bottom())], stroke);
            painter.line_segment([pos2(b.left(), b.top() + r * 0.3), pos2(b.left() + r * 0.65, b.top() + r * 0.3)], stroke);
            painter.line_segment([pos2(b.right() - r * 0.2, b.bottom()), pos2(b.right() - r * 0.2, b.center().y)], stroke);
            painter.line_segment(
                [pos2(c.x - r * 0.1, c.y + r * 0.15), pos2(c.x + r * 0.82, c.y - r * 0.78)],
                stroke,
            );
        }
        UiIcon::Plus => {
            painter.line_segment([pos2(c.x - r * 0.78, c.y), pos2(c.x + r * 0.78, c.y)], stroke);
            painter.line_segment([pos2(c.x, c.y - r * 0.78), pos2(c.x, c.y + r * 0.78)], stroke);
        }
        UiIcon::Close => {
            let d = r * 0.62;
            painter.line_segment([pos2(c.x - d, c.y - d), pos2(c.x + d, c.y + d)], stroke);
            painter.line_segment([pos2(c.x + d, c.y - d), pos2(c.x - d, c.y + d)], stroke);
        }
        UiIcon::ChevronDown => {
            let w = r * 0.62;
            let h = r * 0.34;
            painter.line_segment([pos2(c.x - w, c.y - h), pos2(c.x, c.y + h)], stroke);
            painter.line_segment([pos2(c.x, c.y + h), pos2(c.x + w, c.y - h)], stroke);
        }
        UiIcon::ChevronRight => {
            let w = r * 0.32;
            let h = r * 0.56;
            painter.line_segment([pos2(c.x - w, c.y - h), pos2(c.x + w, c.y)], stroke);
            painter.line_segment([pos2(c.x + w, c.y), pos2(c.x - w, c.y + h)], stroke);
        }
        UiIcon::SendArrow => {
            // Zarif yukarı ok (modern Gemini gönder ikonu)
            let s = Stroke::new((size * 0.13).clamp(1.5, 2.1), color);
            painter.line_segment([pos2(c.x, c.y + r * 0.66), pos2(c.x, c.y - r * 0.62)], s);
            painter.line_segment([pos2(c.x - r * 0.52, c.y - r * 0.1), pos2(c.x, c.y - r * 0.64)], s);
            painter.line_segment([pos2(c.x + r * 0.52, c.y - r * 0.1), pos2(c.x, c.y - r * 0.64)], s);
        }
        UiIcon::StopSquare => {
            let sq = Rect::from_center_size(c, Vec2::splat(size * 0.52));
            painter.rect_filled(sq, CornerRadius::same(2), color);
        }
        UiIcon::SettingsGear => {
            painter.circle_stroke(c, r * 0.36, stroke);
            painter.circle_stroke(c, r * 0.72, Stroke::new(1.15, color));
            for i in 0..8 {
                let ang = (i as f32) * std::f32::consts::FRAC_PI_4;
                let dir = vec2(ang.cos(), ang.sin());
                painter.line_segment([c + dir * (r * 0.68), c + dir * (r * 0.94)], stroke);
            }
        }
        UiIcon::Pin => {
            painter.line_segment([pos2(c.x - r * 0.38, c.y - r * 0.62), pos2(c.x + r * 0.38, c.y - r * 0.62)], stroke);
            painter.line_segment([pos2(c.x - r * 0.26, c.y - r * 0.62), pos2(c.x - r * 0.36, c.y + r * 0.15)], stroke);
            painter.line_segment([pos2(c.x + r * 0.26, c.y - r * 0.62), pos2(c.x + r * 0.36, c.y + r * 0.15)], stroke);
            painter.line_segment([pos2(c.x - r * 0.52, c.y + r * 0.15), pos2(c.x + r * 0.52, c.y + r * 0.15)], stroke);
            painter.line_segment([pos2(c.x, c.y + r * 0.15), pos2(c.x, c.y + r * 0.80)], stroke);
        }
        UiIcon::Filter => {
            painter.line_segment([pos2(c.x - r * 0.72, c.y - r * 0.55), pos2(c.x + r * 0.72, c.y - r * 0.55)], stroke);
            painter.line_segment([pos2(c.x - r * 0.72, c.y - r * 0.55), pos2(c.x - r * 0.15, c.y + r * 0.1)], stroke);
            painter.line_segment([pos2(c.x + r * 0.72, c.y - r * 0.55), pos2(c.x + r * 0.15, c.y + r * 0.1)], stroke);
            painter.line_segment([pos2(c.x - r * 0.15, c.y + r * 0.1), pos2(c.x - r * 0.15, c.y + r * 0.7)], stroke);
            painter.line_segment([pos2(c.x + r * 0.15, c.y + r * 0.1), pos2(c.x + r * 0.15, c.y + r * 0.52)], stroke);
        }
        UiIcon::Paperclip => {
            let pill = Rect::from_center_size(c, vec2(size * 0.48, size * 0.90));
            painter.rect_stroke(pill, CornerRadius::same(8), stroke, egui::StrokeKind::Middle);
            let inner = Rect::from_center_size(c + vec2(0.0, r * 0.12), vec2(size * 0.24, size * 0.48));
            painter.rect_stroke(inner, CornerRadius::same(4), stroke, egui::StrokeKind::Middle);
        }
        UiIcon::ClipboardImage => {
            let frame = Rect::from_center_size(c, vec2(size * 0.88, size * 0.74));
            painter.rect_stroke(frame, CornerRadius::same(3), stroke, egui::StrokeKind::Middle);
            painter.circle_filled(pos2(frame.left() + size * 0.24, frame.top() + size * 0.24), size * 0.08, color);
            painter.line_segment(
                [pos2(frame.left() + size * 0.12, frame.bottom() - size * 0.12), pos2(frame.center().x - size * 0.05, frame.center().y)],
                stroke,
            );
            painter.line_segment(
                [pos2(frame.center().x - size * 0.05, frame.center().y), pos2(frame.right() - size * 0.12, frame.bottom() - size * 0.14)],
                stroke,
            );
        }
        UiIcon::Copy => {
            let back = Rect::from_center_size(c + vec2(-r * 0.18, -r * 0.18), vec2(size * 0.56, size * 0.66));
            let front = Rect::from_center_size(c + vec2(r * 0.18, r * 0.18), vec2(size * 0.56, size * 0.66));
            painter.rect_stroke(back, CornerRadius::same(2), stroke, egui::StrokeKind::Middle);
            painter.rect_stroke(front, CornerRadius::same(2), stroke, egui::StrokeKind::Middle);
        }
        UiIcon::Check => {
            painter.line_segment([pos2(c.x - r * 0.62, c.y + r * 0.02), pos2(c.x - r * 0.14, c.y + r * 0.52)], stroke);
            painter.line_segment([pos2(c.x - r * 0.14, c.y + r * 0.52), pos2(c.x + r * 0.68, c.y - r * 0.46)], stroke);
        }
        UiIcon::ThemeSunMoon => {
            painter.circle_stroke(c, r * 0.46, stroke);
            for i in 0..8 {
                let ang = (i as f32) * std::f32::consts::FRAC_PI_4;
                let dir = vec2(ang.cos(), ang.sin());
                painter.line_segment([c + dir * (r * 0.68), c + dir * (r * 0.90)], stroke);
            }
        }
        UiIcon::Refresh => {
            painter.circle_stroke(c, r * 0.62, stroke);
            painter.line_segment([pos2(c.x + r * 0.42, c.y - r * 0.56), pos2(c.x + r * 0.68, c.y - r * 0.18)], stroke);
        }
        UiIcon::UserCircle => {
            painter.circle_stroke(c, r * 0.84, stroke);
            painter.circle_stroke(pos2(c.x, c.y - r * 0.2), r * 0.26, stroke);
            painter.line_segment([pos2(c.x - r * 0.46, c.y + r * 0.54), pos2(c.x + r * 0.46, c.y + r * 0.54)], stroke);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_gemini_svg_rasterizes_cleanly() {
        let (premul, unpremul) =
            rasterize_gemini_svg(64).expect("Google_Gemini_icon_2025.svg rasterize edilmeli");
        assert_eq!(premul.len(), 64 * 64 * 4);
        assert_eq!(unpremul.len(), 64 * 64 * 4);
        let opaque_pixels = unpremul
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] > 200)
            .count();
        assert!(
            opaque_pixels > 500,
            "SVG yıldızının görünür pikselleri yeterli olmalı: {opaque_pixels}"
        );
    }

    #[test]
    fn google_sans_and_cyrillic_turkish_fallback_chain_is_valid() {
        let defs = build_font_definitions();
        let prop = defs
            .families
            .get(&FontFamily::Proportional)
            .expect("Proportional aile mevcut olmalı");
        assert!(!prop.is_empty(), "Proportional font listesi boş olmamalı");

        // İsteğe bağlı GoogleSans-Regular.ttf gömülüyse geçerli TTF olmalı ve listenin başında yer almalı;
        // herkese açık repoda telif tercihiyle kaldırılmışsa Segoe UI / sistem fontları sorunsuz devralmalı.
        if let Some(raw) = embedded_fonts::GOOGLE_SANS_REGULAR {
            assert!(raw.len() > 32_000, "Geçerli TTF boyutu bekleniyor");
            assert_eq!(
                &raw[0..4],
                &[0x00, 0x01, 0x00, 0x00],
                "Geçerli TrueType başlığı"
            );
            assert_eq!(
                prop.first().map(String::as_str),
                Some("google_sans_regular"),
                "Google Sans gömülüyken Proportional listenin en başında olmalı"
            );
        }

        // Kiril (А-Я, а-я, ё) ve Türkçe (ğ, ü, ş, ı, İ, ö, ç) karakterleri için Windows sistem
        // Segoe UI / SegUIVar yedeği tüm ağırlık ailelerinde hazır bulunmalı.
        #[cfg(windows)]
        {
            assert!(
                prop.iter().any(|k| k == "windows_ui_regular"),
                "Kiril/Türkçe yedek fontu (Segoe UI) Proportional zincirinde olmalı"
            );
            assert!(
                defs.families
                    .get(&font_family_medium())
                    .map(|v| v.iter().any(|k| k == "windows_ui_medium"))
                    .unwrap_or(false),
                "Kiril/Türkçe yedek fontu Medium zincirinde olmalı"
            );
            assert!(
                defs.families
                    .get(&font_family_bold())
                    .map(|v| v.iter().any(|k| k == "windows_ui_bold"))
                    .unwrap_or(false),
                "Kiril/Türkçe yedek fontu Bold zincirinde olmalı"
            );
        }

        assert!(
            defs.families
                .get(&font_family_medium())
                .map(|v| !v.is_empty())
                .unwrap_or(false),
            "Ayrı Medium font ailesi tanımlı olmalı"
        );
        assert!(
            defs.families
                .get(&font_family_bold())
                .map(|v| !v.is_empty())
                .unwrap_or(false),
            "Ayrı Bold font ailesi tanımlı olmalı"
        );
    }
}
