//! İzole `%LOCALAPPDATA%\gemini-desktop\` depolama, ayar kalıcılığı,
//! canlı kullanıcı profili, dinamik model listesi ve bellek içi çerez kasası.

use crate::ui::theme::ThemeMode;
use crate::utils::i18n::{t, Lang, LanguagePreference, TextKey};
use crate::utils::privacy::SensitiveString;
use crate::utils::tray::GlobalHotkey;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use url::Url;

/// `%LOCALAPPDATA%\gemini-desktop\` altındaki izole çalışma dizinleri.
#[derive(Debug, Clone)]
pub struct AppDirectories {
    pub root: PathBuf,
    pub webview2_profile: PathBuf,
    pub media_cache: PathBuf,
    pub config_file: PathBuf,
    /// DPAPI ile şifreli yerel sohbet geçmişi (`history\conversations.bin`).
    pub history_file: PathBuf,
    /// Eski düz metin geçmiş dosyası (`history\conversations.json`); ilk açılışta
    /// şifreli formata göçürülüp kalıcı olarak silinir.
    pub legacy_plaintext_history_file: PathBuf,
    pub logs_dir: PathBuf,
}

impl AppDirectories {
    pub fn resolve_and_create() -> io::Result<Self> {
        let base = resolve_local_app_data_root()?;
        Self::resolve_and_create_in(&base)
    }

    pub fn resolve_and_create_in(base: &Path) -> io::Result<Self> {
        let root = base.join("gemini-desktop");
        let webview2_profile = root.join("webview2");
        let media_cache = root.join("cache").join("media");
        let config_dir = root.join("config");
        let config_file = config_dir.join("settings.json");
        let history_dir = root.join("history");
        let history_file = history_dir.join("conversations.bin");
        let legacy_plaintext_history_file = history_dir.join("conversations.json");
        let logs_dir = root.join("logs");

        for dir in [
            &root,
            &webview2_profile,
            &media_cache,
            &config_dir,
            &history_dir,
            &logs_dir,
        ] {
            fs::create_dir_all(dir)?;
        }

        Ok(Self {
            root,
            webview2_profile,
            media_cache,
            config_file,
            history_file,
            legacy_plaintext_history_file,
            logs_dir,
        })
    }

    pub fn media_cache_bytes(&self) -> u64 {
        dir_size_bytes(&self.media_cache)
    }

    pub fn clear_media_cache(&self) -> io::Result<u64> {
        clear_files_in_dir(&self.media_cache)
    }

    pub fn clear_local_history_files(&self) -> u64 {
        let mut freed = 0u64;
        for p in [&self.history_file, &self.legacy_plaintext_history_file] {
            if let Ok(meta) = fs::metadata(p) {
                freed += meta.len();
            }
            let _ = fs::remove_file(p);
        }
        freed
    }

    pub fn clear_logs(&self) -> io::Result<u64> {
        clear_files_in_dir(&self.logs_dir)
    }

    /// Yerel şifreli/düz-metin geçmişi, medya önbelleğini ve tüm günlük dosyalarını kalıcı olarak siler.
    pub fn purge_all_local_data(&self) -> io::Result<u64> {
        let mut freed = self.clear_local_history_files();
        freed += self.clear_media_cache()?;
        freed += self.clear_logs()?;
        Ok(freed)
    }
}

fn clear_files_in_dir(dir: &Path) -> io::Result<u64> {
    let mut freed = 0u64;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    freed += meta.len();
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }
    Ok(freed)
}

fn resolve_local_app_data_root() -> io::Result<PathBuf> {
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        let path = PathBuf::from(local_app_data);
        if !path.as_os_str().is_empty() {
            return Ok(path);
        }
    }
    if let Some(user_profile) = std::env::var_os("USERPROFILE") {
        let path = PathBuf::from(user_profile).join("AppData").join("Local");
        return Ok(path);
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        return Ok(PathBuf::from(xdg));
    }
    if let Some(home) = std::env::var_os("HOME") {
        return Ok(PathBuf::from(home).join(".local").join("share"));
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "LOCALAPPDATA dizini bulunamadı",
    ))
}

fn dir_size_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    total += meta.len();
                } else if meta.is_dir() {
                    total += dir_size_bytes(&entry.path());
                }
            }
        }
    }
    total
}

/// WebView2 oturumundan canlı çekilen Google abonelik planı.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SubscriptionTier {
    #[default]
    Free,
    Pro,
    Ultra,
}

impl SubscriptionTier {
    pub fn label(self, lang: Lang) -> &'static str {
        match self {
            Self::Free => t(lang, TextKey::PlanFree),
            Self::Pro => t(lang, TextKey::PlanPro),
            Self::Ultra => t(lang, TextKey::PlanUltra),
        }
    }

    pub fn from_detected_text(raw: &str) -> Self {
        let lower = raw.to_ascii_lowercase();
        if lower.contains("ultra") {
            Self::Ultra
        } else if lower.contains("pro") || lower.contains("advanced") {
            Self::Pro
        } else {
            Self::Free
        }
    }
}

/// WebView2 oturumundan canlı olarak çekilen kullanıcı profil bilgileri.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UserProfile {
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub plan: SubscriptionTier,
}

/// Türkçe karakter uyumlu küçük harfe çevirme (`İ` -> `i`, `I` -> `ı`).
pub fn tr_lower(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            'İ' => out.push('i'),
            'I' => out.push('ı'),
            other => {
                for lc in other.to_lowercase() {
                    out.push(lc);
                }
            }
        }
    }
    out
}

/// Sohbet 3-nokta bağlam menüsü veya sistem/hesap menüsü eylemlerini tespit eden kesin kara liste.
///
/// ÖNEMLİ: Gerçek Gemini model açıklamaları (ör. `"Günlük işlerde yardım"`, `"Help with everyday tasks"`)
/// içinde geçen `"yardım"` / `"help"` kelimelerini yanlışlıkla engellememek için tam ifade eşleşmesi kullanır.
pub fn is_disallowed_model_action(text: &str) -> bool {
    let norm = tr_lower(text.trim());
    if norm.is_empty() || norm.contains('@') {
        return true;
    }
    if norm.starts_with("google hesabı") || norm.starts_with("google account") {
        return true;
    }
    const EXACT_BLACKLIST: &[&str] = &[
        "paylaş",
        "sabitle",
        "sabitlemeyi kaldır",
        "yeniden adlandır",
        "okunmadı olarak işaretle",
        "okundu olarak işaretle",
        "sil",
        "sohbeti sil",
        "kopyala",
        "bağlantıyı kopyala",
        "bildir",
        "share",
        "pin",
        "unpin",
        "rename",
        "delete",
        "delete chat",
        "mark as unread",
        "mark as read",
        "copy link",
        "report",
        "поделиться",
        "закрепить",
        "открепить",
        "переименовать",
        "удалить",
        "удалить чат",
        "отметить как непрочитанное",
        "etkinlik",
        "activity",
        "ayarlar",
        "settings",
        "yardım",
        "yardım merkezi",
        "help",
        "help center",
        "справка",
        "помощь",
        "gizlilik",
        "privacy",
        "oturumu kapat",
        "çıkış yap",
        "sign out",
        "dosya yükle",
        "dosya yükleyin",
        "drive'dan ekle",
        "görüntü oluştur",
        "video oluştur",
        "diğer yüklemeler",
        "diğer araçlar",
        "google'da ara",
        "ekranı paylaş",
        "share screen",
        "поделиться экраном",
        "google hesabı",
        "google account",
        "kullanım sınırları",
        "aboneliği yönetin",
    ];
    EXACT_BLACKLIST.contains(&norm.as_str())
}

/// Model seçici etiketi olarak kabul edilebilir geçerli bir kısa model adı mı?
pub fn is_valid_model_label(label: &str) -> bool {
    let trimmed = label.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 48 {
        return false;
    }
    if trimmed.contains('@') {
        return false;
    }
    !is_disallowed_model_action(trimmed)
}

    /// Gelen canlı model listesini sohbet bağlam menüsü sızıntılarına ve bozuk tekrarlı
/// (`title == subtitle`) öğelere karşı doğrular.
/// Eğer listedeki HERHANGİ bir öğe sohbet/sistem eylemi içeriyorsa TÜM menüyü reddeder (`Vec::new()`).
pub fn sanitize_live_models(models: Vec<LiveModelOption>) -> Vec<LiveModelOption> {
    if models.is_empty() {
        return Vec::new();
    }

    // 1. Tüm menü kirlenme kontrolü: herhangi bir öğede Paylaş/Sabitle/Sil vb. varsa menünün tamamını reddet
    let contaminated = models.iter().any(|m| {
        is_disallowed_model_action(&m.title)
            || is_disallowed_model_action(&m.short_name)
            || (!m.subtitle.trim().is_empty() && is_disallowed_model_action(&m.subtitle))
    });
    if contaminated {
        return Vec::new();
    }

    let mut clean = Vec::with_capacity(models.len());
    for mut m in models {
        let title = m.title.trim();
        let subtitle = m.subtitle.trim();
        let short_name = m.short_name.trim();
        if title.is_empty() || short_name.is_empty() || !is_valid_model_label(short_name) {
            continue;
        }
        // Başlık ile alt açıklamanın birebir aynı olduğu (ör. "Paylaş / Paylaş") bozuk öğeleri ele;
        // ancak tek satırlı geçerli model adlarına (subtitle boş) izin ver.
        if !subtitle.is_empty() && tr_lower(title) == tr_lower(subtitle) {
            continue;
        }
        m.title = title.to_owned();
        m.subtitle = subtitle.to_owned();
        m.short_name = short_name.to_owned();
        clean.push(m);
    }
    clean
}

/// Geçerli bir Google Gemini uzak sohbet kimliği (`^[a-zA-Z0-9_-]{8,128}$`) olup olmadığını doğrular.
pub fn is_valid_remote_conversation_id(remote_id: &str) -> bool {
    let id = remote_id.trim();
    if !(8..=128).contains(&id.len()) {
        return false;
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return false;
    }
    let lower = id.to_ascii_lowercase();
    !matches!(
        lower.as_str(),
        "settings"
            | "activity"
            | "myactivity"
            | "accounts"
            | "account"
            | "profile"
            | "download"
            | "extensions"
            | "servicelogin"
            | "privacy"
            | "updates"
            | "helpcenter"
    )
}

/// Hesap, profil, konum veya sistem menüsü öğelerinin sohbet başlığı olarak sızmasını engeller.
pub fn is_disallowed_conversation_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.contains('@') {
        return true;
    }
    let norm = tr_lower(trimmed);
    const SUBSTRING_BLACKLIST: &[&str] = &[
        "google hesabı",
        "google account",
        "google hesabınızı",
        "manage your google",
        "ip adresinizden",
        "from your ip address",
        "accounts.google.com",
        "myactivity.google.com",
        "google ai ultra planına",
        "aboneliği yönetin",
    ];
    if SUBSTRING_BLACKLIST.iter().any(|s| norm.contains(s)) {
        return true;
    }
    const EXACT_BLACKLIST: &[&str] = &[
        "etkinlik",
        "activity",
        "ayarlar",
        "settings",
        "yardım",
        "help",
        "gizlilik",
        "privacy",
        "geri bildirim gönder",
        "send feedback",
        "yeni sohbet",
        "new chat",
        "yeni not defteri",
        "not defterleri",
        "daha fazla",
        "show more",
        "tümü",
        "all",
        "kullanım sınırları",
        "oturum aç",
        "sign in",
        "giriş yap",
    ];
    EXACT_BLACKLIST.contains(&norm.as_str())
}

/// Aktif Gemini web oturumundan dinamik olarak çekilen gerçek model seçeneği.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveModelOption {
    pub id: String,
    /// Yazma kutusundaki kısa model adı (ör. "Neon", "Pro", "Flash", "2.5 Pro")
    pub short_name: String,
    /// Menüdeki ana başlık
    pub title: String,
    /// Menüdeki alt açıklama / model etiketi
    pub subtitle: String,
    pub selected: bool,
    pub locked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThinkingLevel {
    Low,
    #[default]
    Medium,
    High,
}

impl ThinkingLevel {
    pub fn as_key(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    pub fn from_detected_text(raw: &str) -> Option<Self> {
        let norm = tr_lower(raw.trim());
        if norm.is_empty() {
            return None;
        }
        if norm == "low"
            || norm.contains("düşük")
            || norm.contains("dusuk")
            || norm.contains("низк")
            || norm.contains("fast and efficient")
            || norm.contains("hızlı ve verimli")
        {
            Some(Self::Low)
        } else if norm == "medium"
            || norm.contains("orta")
            || norm.contains("средн")
            || norm.contains("balanced")
            || norm.contains("dengeli")
        {
            Some(Self::Medium)
        } else if norm == "high"
            || norm.contains("yüksek")
            || norm.contains("yuksek")
            || norm.contains("высок")
            || norm.contains("extra thorough")
            || norm.contains("ekstra kapsamlı")
        {
            Some(Self::High)
        } else {
            None
        }
    }

    pub fn title(self, lang: Lang) -> &'static str {
        match self {
            Self::Low => t(lang, TextKey::ThinkingLowTitle),
            Self::Medium => t(lang, TextKey::ThinkingMedTitle),
            Self::High => t(lang, TextKey::ThinkingHighTitle),
        }
    }

    pub fn subtitle(self, lang: Lang) -> &'static str {
        match self {
            Self::Low => t(lang, TextKey::ThinkingLowSub),
            Self::Medium => t(lang, TextKey::ThinkingMedSub),
            Self::High => t(lang, TextKey::ThinkingHighSub),
        }
    }
}

/// Sohbet sütunu genişlik tercihi (Ayarlar -> Görünüm ve Sohbet).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ChatColumnWidth {
    Narrow,
    #[default]
    Standard,
    Wide,
}

impl ChatColumnWidth {
    pub fn max_px(self) -> f32 {
        match self {
            Self::Narrow => 680.0,
            Self::Standard => 780.0,
            Self::Wide => 940.0,
        }
    }

    pub fn label(self, lang: Lang) -> &'static str {
        match self {
            Self::Narrow => t(lang, TextKey::WidthNarrow),
            Self::Standard => t(lang, TextKey::WidthStandard),
            Self::Wide => t(lang, TextKey::WidthWide),
        }
    }
}

/// Akıcı (smooth) yanıt yazım animasyon hızı.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StreamRevealSpeed {
    Calm,
    #[default]
    Normal,
    Fast,
}

impl StreamRevealSpeed {
    pub fn multiplier(self) -> f32 {
        match self {
            Self::Calm => 0.72,
            Self::Normal => 1.0,
            Self::Fast => 1.55,
        }
    }

    pub fn label(self, lang: Lang) -> &'static str {
        match self {
            Self::Calm => t(lang, TextKey::SpeedCalm),
            Self::Normal => t(lang, TextKey::SpeedNormal),
            Self::Fast => t(lang, TextKey::SpeedFast),
        }
    }
}

/// `%LOCALAPPDATA%\gemini-desktop\config\settings.json` içine kaydedilen ayarlar.
/// Not: LumaVeil efekti her zaman varsayılan ve sabit açıktır.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub language: LanguagePreference,
    pub theme: ThemeMode,
    pub high_contrast: bool,
    pub font_scale: f32,
    pub chat_column_width: ChatColumnWidth,
    pub stream_reveal_speed: StreamRevealSpeed,
    pub sidebar_open: bool,
    pub sidebar_width: f32,
    pub luma_veil_intensity: f32,
    pub send_on_enter: bool,
    pub reduce_motion: bool,
    pub auto_native_media_fallback: bool,
    pub show_perf_badge: bool,
    pub minimize_to_tray: bool,
    pub launch_at_startup: bool,
    pub remember_window_bounds: bool,
    /// Sistem genelinde pencere çağırma kısayolu etkin mi (varsayılan açık: `Alt+Space`).
    pub global_hotkey_enabled: bool,
    /// Kayıtlı global kısayol kombinasyonu (varsayılan: `Alt+Space`).
    pub global_hotkey: GlobalHotkey,
    /// Pencere zaten görünür ve odaktayken kısayola tekrar basıldığında gizle.
    pub global_hotkey_toggle_hide: bool,
    /// Açıkken yerel sohbet önbelleği diske hiç yazılmaz (Sıfır Disk İzi Modu).
    pub disable_local_history_cache: bool,
    /// Açıkken `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` ile ekran görüntüsü/kaydından gizlenir.
    pub hide_from_screen_capture: bool,
    pub window_size: [f32; 2],
    pub window_pos: Option<[f32; 2]>,
    pub selected_model_name: String,
    pub thinking_level: ThinkingLevel,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            language: LanguagePreference::Auto,
            theme: ThemeMode::Dark,
            high_contrast: false,
            font_scale: 1.0,
            chat_column_width: ChatColumnWidth::Standard,
            stream_reveal_speed: StreamRevealSpeed::Normal,
            sidebar_open: true,
            sidebar_width: 280.0,
            luma_veil_intensity: 0.85,
            send_on_enter: true,
            reduce_motion: false,
            auto_native_media_fallback: true,
            show_perf_badge: false,
            minimize_to_tray: true,
            launch_at_startup: false,
            remember_window_bounds: true,
            global_hotkey_enabled: true,
            global_hotkey: GlobalHotkey::alt_space(),
            global_hotkey_toggle_hide: true,
            disable_local_history_cache: false,
            hide_from_screen_capture: false,
            window_size: [1240.0, 820.0],
            window_pos: None,
            selected_model_name: String::new(),
            thinking_level: ThinkingLevel::Medium,
        }
    }
}

impl AppSettings {
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut settings: Self = serde_json::from_str(&raw).unwrap_or_default();
        if !settings.selected_model_name.is_empty()
            && !is_valid_model_label(&settings.selected_model_name)
        {
            settings.selected_model_name.clear();
        }
        // Diskte manuel düzenlenmiş rezerve bir Windows kısayolu varsa güvenli varsayılana dön
        if settings.global_hotkey.validate().is_err() {
            settings.global_hotkey = GlobalHotkey::alt_space();
        }
        settings
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        atomic_write_string(path, &json)
    }
}

pub fn atomic_write_string(target: &Path, content: &str) -> io::Result<()> {
    atomic_write_bytes(target, content.as_bytes())
}

pub fn atomic_write_bytes(target: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = target.with_extension("tmp");
    fs::write(&tmp, data)?;
    if target.exists() {
        let _ = fs::remove_file(target);
    }
    fs::rename(&tmp, target)?;
    Ok(())
}

/// Yalnızca doğrulanmış Google medya/Gemini alan adlarına (`gemini.google.com`,
/// `*.googleusercontent.com`, `*.google.com`, `*.gstatic.com`) çerez gönderilmesine izin verir.
pub fn is_allowed_google_media_host(host: &str) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() {
        return false;
    }
    h == "gemini.google.com"
        || h == "google.com"
        || h.ends_with(".google.com")
        || h == "googleusercontent.com"
        || h.ends_with(".googleusercontent.com")
        || h == "gstatic.com"
        || h.ends_with(".gstatic.com")
}

/// WebView2 `ICoreWebView2CookieManager` üzerinden bellek içine aktarılan oturum çerezi.
#[derive(Debug, Clone)]
pub struct SessionCookie {
    pub name: String,
    pub value: SensitiveString,
    pub domain: String,
    pub path: String,
    pub is_secure: bool,
}

/// Yalnızca bellek içi tutulan, diske veya günlüklere asla yazılmayan çerez kasası.
#[derive(Debug, Clone, Default)]
pub struct CookieVault {
    inner: Arc<RwLock<Vec<SessionCookie>>>,
}

impl CookieVault {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn upsert_batch(&self, incoming: Vec<SessionCookie>) {
        let mut guard = self.inner.write();
        for cookie in incoming {
            if let Some(existing) = guard.iter_mut().find(|c| {
                c.name == cookie.name
                    && c.domain.eq_ignore_ascii_case(&cookie.domain)
                    && c.path == cookie.path
            }) {
                *existing = cookie;
            } else {
                guard.push(cookie);
            }
        }
    }

    pub fn clear(&self) {
        let mut guard = self.inner.write();
        guard.clear();
        guard.shrink_to_fit();
    }

    pub fn count(&self) -> usize {
        self.inner.read().len()
    }

    pub fn cookie_header_for_url(&self, url: &Url) -> Option<SensitiveString> {
        // Kesin HTTPS ve doğrulanmış Google alan adı koruması: çerezler asla HTTP veya 3. partiye gitmez
        let is_https = url.scheme().eq_ignore_ascii_case("https");
        if !is_https {
            return None;
        }
        let host = url.host_str()?.to_ascii_lowercase();
        if !is_allowed_google_media_host(&host) {
            return None;
        }
        let req_path = url.path();

        let guard = self.inner.read();
        let mut pairs: Vec<String> = Vec::new();

        for c in guard.iter() {
            if c.is_secure && !is_https {
                continue;
            }
            if !domain_matches(&host, &c.domain) {
                continue;
            }
            if !c.path.is_empty() && !req_path.starts_with(&c.path) {
                continue;
            }
            pairs.push(format!("{}={}", c.name, c.value.expose()));
        }

        if pairs.is_empty() {
            None
        } else {
            Some(SensitiveString::new(pairs.join("; ")))
        }
    }
}

fn domain_matches(host: &str, cookie_domain: &str) -> bool {
    let domain = cookie_domain.trim_start_matches('.').to_ascii_lowercase();
    if domain.is_empty() {
        return false;
    }
    host == domain || host.ends_with(&format!(".{domain}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_vault_matches_google_subdomains() {
        let vault = CookieVault::new();
        vault.upsert_batch(vec![
            SessionCookie {
                name: "__Secure-1PSID".into(),
                value: SensitiveString::new("secret_val"),
                domain: ".google.com".into(),
                path: "/".into(),
                is_secure: true,
            },
            SessionCookie {
                name: "OTHER".into(),
                value: SensitiveString::new("nope"),
                domain: "example.com".into(),
                path: "/".into(),
                is_secure: true,
            },
        ]);

        let url = Url::parse("https://gemini.google.com/u/0/media/123").unwrap();
        let header = vault.cookie_header_for_url(&url).unwrap();
        assert_eq!(header.expose(), "__Secure-1PSID=secret_val");
        assert_eq!(format!("{header:?}"), "[REDACTED]");

        let http_url = Url::parse("http://gemini.google.com/img").unwrap();
        assert!(vault.cookie_header_for_url(&http_url).is_none());

        // Google dışı alan adı ve sahte alt alan adı spoof girişimleri kesinlikle çerez alamaz
        let third_party = Url::parse("https://evil.example.com/img").unwrap();
        assert!(vault.cookie_header_for_url(&third_party).is_none());
        let spoof = Url::parse("https://google.com.evil.example/img").unwrap();
        assert!(vault.cookie_header_for_url(&spoof).is_none());
        assert!(is_allowed_google_media_host("lh3.googleusercontent.com"));
        assert!(is_allowed_google_media_host("ssl.gstatic.com"));
        assert!(!is_allowed_google_media_host("googleusercontent.com.attacker.invalid"));
    }

    #[test]
    fn context_menu_actions_cannot_overwrite_valid_model_list() {
        let leaked_context_menu = vec![
            LiveModelOption {
                id: "paylaş".into(),
                short_name: "Paylaş".into(),
                title: "Paylaş".into(),
                subtitle: "Paylaş".into(),
                selected: false,
                locked: false,
            },
            LiveModelOption {
                id: "sabitle".into(),
                short_name: "Sabitle".into(),
                title: "Sabitle".into(),
                subtitle: "Sabitle".into(),
                selected: false,
                locked: false,
            },
            LiveModelOption {
                id: "yeniden_adlandır".into(),
                short_name: "Yeniden adlandır".into(),
                title: "Yeniden adlandır".into(),
                subtitle: "Yeniden adlandır".into(),
                selected: false,
                locked: false,
            },
            LiveModelOption {
                id: "okunmadı".into(),
                short_name: "Okunmadı olarak işaretle".into(),
                title: "Okunmadı olarak işaretle".into(),
                subtitle: "Okunmadı olarak işaretle".into(),
                selected: false,
                locked: false,
            },
            LiveModelOption {
                id: "sil".into(),
                short_name: "Sil".into(),
                title: "Sil".into(),
                subtitle: "Sil".into(),
                selected: false,
                locked: false,
            },
        ];
        assert!(
            sanitize_live_models(leaked_context_menu).is_empty(),
            "Sohbet 3-nokta bağlam menüsü kesinlikle model listesi olarak reddedilmeli"
        );
        assert!(!is_valid_model_label("Paylaş"));
        assert!(!is_valid_model_label("Sil"));
        assert!(!is_valid_model_label("Mark as unread"));

        // Başlık ve alt açıklamanın birebir aynı olduğu bozuk öğe de elenmeli
        let duplicate_sub = vec![LiveModelOption {
            id: "dup".into(),
            short_name: "Garip".into(),
            title: "Garip".into(),
            subtitle: "Garip".into(),
            selected: false,
            locked: false,
        }];
        assert!(sanitize_live_models(duplicate_sub).is_empty());

        // Gerçek Gemini modelleri ("Günlük işlerde yardım" / Helium dahil) eksiksiz geçmeli
        let real_models = vec![
            LiveModelOption {
                id: "otomatik".into(),
                short_name: "Otomatik".into(),
                title: "Otomatik".into(),
                subtitle: "İhtiyaçlarınıza uyum sağlar".into(),
                selected: false,
                locked: false,
            },
            LiveModelOption {
                id: "helium".into(),
                short_name: "Helium".into(),
                title: "Günlük işlerde yardım".into(),
                subtitle: "Helium".into(),
                selected: false,
                locked: false,
            },
            LiveModelOption {
                id: "neon".into(),
                short_name: "Neon".into(),
                title: "Daha ayrıntılı analiz".into(),
                subtitle: "Neon".into(),
                selected: true,
                locked: false,
            },
            LiveModelOption {
                id: "carbon".into(),
                short_name: "Carbon".into(),
                title: "Kodlama ve karmaşık görevler".into(),
                subtitle: "Carbon".into(),
                selected: false,
                locked: true,
            },
        ];
        let sanitized = sanitize_live_models(real_models);
        assert_eq!(sanitized.len(), 4);
        assert_eq!(sanitized[1].short_name, "Helium");
        assert_eq!(sanitized[2].short_name, "Neon");
        assert!(is_valid_model_label("Neon"));
        assert!(is_valid_model_label("Helium"));
        assert!(!is_disallowed_model_action("Günlük işlerde yardım"));
        assert!(!is_disallowed_model_action("Help with everyday tasks"));
        assert!(is_disallowed_model_action("Yardım"));
        assert!(is_disallowed_model_action("Help"));
    }

    #[test]
    fn clean_machine_first_boot_is_strictly_isolated_and_empty() {
        let fake_local_app_data = std::env::temp_dir().join(format!(
            "gemini_desktop_clean_boot_{}",
            uuid::Uuid::new_v4()
        ));
        let dirs = AppDirectories::resolve_and_create_in(&fake_local_app_data)
            .expect("izole dizin oluşturulmalı");

        assert!(dirs.webview2_profile.starts_with(&dirs.root));
        assert!(dirs.media_cache.starts_with(&dirs.root));
        assert!(dirs.config_file.starts_with(&dirs.root));
        assert!(dirs.history_file.starts_with(&dirs.root));
        assert!(dirs.logs_dir.starts_with(&dirs.root));
        assert_eq!(dirs.media_cache_bytes(), 0);

        // Yeni bilgisayarda ayarlar, çerez kasası ve geçmiş tamamen temiz başlamalı
        let settings = AppSettings::load(&dirs.config_file);
        assert!(settings.selected_model_name.is_empty());
        let vault = CookieVault::new();
        assert_eq!(vault.count(), 0);

        let _ = fs::remove_dir_all(&fake_local_app_data);
    }
}
