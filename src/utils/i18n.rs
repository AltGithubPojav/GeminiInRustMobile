//! Derleme zamanı güvenli, sıfır tahsisli merkezi yerelleştirme (i18n) motoru.
//!
//! Desteklenen diller:
//! - Türkçe (`Tr`)
//! - İngilizce (`En`)
//! - Rusça (`Ru`)
//!
//! `LanguagePreference::Auto` seçiliyken Windows sistem UI dilini
//! (`GetUserDefaultUILanguage`) okuyarak Türkçe -> `Tr`, Rusça -> `Ru`,
//! diğer tüm diller -> `En` olarak otomatik çözümler.

use serde::{Deserialize, Serialize};

/// Kullanıcının Ayarlar'da seçtiği dil tercihi (`settings.json` içine kaydedilir).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum LanguagePreference {
    #[default]
    Auto,
    Tr,
    En,
    Ru,
}

/// Çalışma zamanında çözümlenmiş etkin arayüz dili.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Lang {
    Tr,
    #[default]
    En,
    Ru,
}

impl LanguagePreference {
    pub fn resolve(self) -> Lang {
        match self {
            Self::Auto => detect_system_lang(),
            Self::Tr => Lang::Tr,
            Self::En => Lang::En,
            Self::Ru => Lang::Ru,
        }
    }
}

/// Windows `LANGID` değerinin birincil dil kimliğini (`lang_id & 0x03FF`) etkin dile dönüştürür.
/// - `0x1F` (`LANG_TURKISH`) -> `Lang::Tr`
/// - `0x19` (`LANG_RUSSIAN`) -> `Lang::Ru`
/// - Diğer tüm diller -> `Lang::En`
pub fn lang_from_windows_langid(lang_id: u16) -> Lang {
    match lang_id & 0x03FF {
        0x1F => Lang::Tr,
        0x19 => Lang::Ru,
        _ => Lang::En,
    }
}

/// İşletim sisteminin geçerli kullanıcı arayüzü dilini algılar.
pub fn detect_system_lang() -> Lang {
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::GetUserDefaultUILanguage;
        let lang_id = unsafe { GetUserDefaultUILanguage() };
        lang_from_windows_langid(lang_id)
    }
    #[cfg(not(windows))]
    {
        if let Ok(locale) = std::env::var("LC_ALL")
            .or_else(|_| std::env::var("LC_MESSAGES"))
            .or_else(|_| std::env::var("LANG"))
        {
            let lower = locale.to_ascii_lowercase();
            if lower.starts_with("tr") {
                return Lang::Tr;
            }
            if lower.starts_with("ru") {
                return Lang::Ru;
            }
        }
        Lang::En
    }
}

/// Tüm arayüz, sistem tepsisi ve uyarı metinlerinin derleme zamanı denetimli anahtarları.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextKey {
    // --- Kenar Çubuğu (Sidebar) ---
    NewChat,
    NewChatTooltip,
    CollapseSidebarTooltip,
    OpenSidebarTooltip,
    SearchChatsTooltip,
    SearchChatsPlaceholder,
    FilterAll,
    FilterPinned,
    ShowAllChatsTooltip,
    ShowPinnedOnlyTooltip,
    SyncHistoryNowTooltip,
    UnpinChat,
    PinChat,
    DeleteChat,
    EmptyPinned,
    EmptySearch,
    EmptyAuthRequired,
    EmptyLoadingHistory,
    LoadingOlderChats,
    NoMoreOlderChats,
    ProfileFallback,
    ProfileLoading,
    SignIn,
    GoogleSignIn,
    Connecting,
    VerifyingSession,
    Offline,
    SessionUnavailable,
    AccountAndSessionTooltip,
    SettingsTooltip,

    // --- Karşılama & Üst Şerit ---
    WelcomeHeading,
    SignInWithGoogleCta,
    PerfIdleSleep,
    PerfLowPower,

    // --- Yazma Kutusu (Composer) & Menüler ---
    AskGeminiPlaceholder,
    AttachFilesTooltip,
    PasteImageLabel,
    PasteImageTooltip,
    StopGenerationTooltip,
    SendTooltip,
    ModelFallbackLabel,
    ModelPickerTooltip,
    UploadFileOrPhoto,
    PastePhotoFromClipboard,
    LiveModelsSyncing,
    ModelsSyncFailedTitle,
    ModelsSwitching,
    ThinkingLevelUnavailable,
    ClickToRefresh,
    ThinkingLevel,
    ThinkingLowTitle,
    ThinkingLowSub,
    ThinkingMedTitle,
    ThinkingMedSub,
    ThinkingHighTitle,
    ThinkingHighSub,
    ClickToEnlarge,
    Retry,
    RemovePhotoTooltip,
    DropSinglePhoto,
    SupportedFormatsHint,

    // --- Sohbet Akışı, Yükleme & Lightbox ---
    LoadingHistoryTitle,
    LoadingHistorySubtitle,
    LoadHistoryFailedTitle,
    RetryButton,
    ThinkingEllipsis,
    GenerationStopped,
    CopyResponseTooltip,
    Stopped,
    ImageLoading,
    ImagePreparing,
    LightboxReset,
    LightboxCopy,
    LightboxSave,
    LightboxClose,

    // --- Markdown & Ek Durumları ---
    CodeFallbackLang,
    WritingEllipsis,
    Copied,
    Copy,
    UnsafeLinkBlockedTooltip,
    AttachQueued,
    AttachReading,
    AttachLoading,
    AttachDecoding,

    // --- Sistem Tepsisi (Tray) ---
    TrayOpenApp,
    TrayNewChat,
    TraySettings,
    TrayQuitCompletely,
    TrayTooltip,

    // --- Ayarlar Modalı Genel & Sekmeler ---
    SettingsTitle,
    CloseEscTooltip,
    TabAccount,
    TabAppearance,
    TabSystem,
    TabPrivacyData,

    // --- Ayarlar: Hesap ve Oturum ---
    GoogleUserFallback,
    NotSignedIn,
    PlanFree,
    PlanPro,
    PlanUltra,
    StatusActive,
    StatusWaitingLogin,
    StatusConnecting,
    StatusOffline,
    SessionMgmtTitle,
    SessionMgmtDesc,
    OpenAuthWindowBtn,
    RefreshSessionHistoryBtn,
    SignOutBtn,

    // --- Ayarlar: Görünüm ve Sohbet ---
    LanguageSectionTitle,
    LanguageDesc,
    LanguageAuto,
    ThemeContrastTitle,
    ThemeDark,
    ThemeLight,
    HighContrastCheckbox,
    ChatColumnWidthTitle,
    WidthNarrow,
    WidthStandard,
    WidthWide,
    StreamSpeedTitle,
    SpeedCalm,
    SpeedNormal,
    SpeedFast,
    SendOnEnterCheckbox,

    // --- Ayarlar: Sistem, Global Kısayol ve Arka Plan ---
    GlobalHotkeyTitle,
    GlobalHotkeyDesc,
    GlobalHotkeyEnableCheckbox,
    GlobalHotkeyToggleHideCheckbox,
    GlobalHotkeyPresetsLabel,
    GlobalHotkeyRecordBtn,
    GlobalHotkeyRecordingHint,
    GlobalHotkeyCancelRecordBtn,
    GlobalHotkeyStatusDisabled,
    GlobalHotkeyNeedModifier,
    HotkeyConflictTitle,
    HotkeyReservedTitle,
    BackgroundTrayTitle,
    MinimizeToTrayCheckbox,
    MinimizeToTrayDesc,
    LaunchAtStartupCheckbox,
    WindowAccessibilityTitle,
    RememberBoundsCheckbox,
    ReduceMotionCheckbox,

    // --- Ayarlar: Gizlilik ve Veri ---
    PrivacySecurityTitle,
    ZeroDiskTraceCheckbox,
    ZeroDiskTraceDesc,
    CaptureProtectionCheckbox,
    CaptureProtectionDesc,
    IsolatedDataTitle,
    HistoryRamOnly,
    HistoryDpapiEncrypted,
    OpenDataFolderBtn,
    ClearMediaCacheBtn,
    PurgeAllDataBtn,
    PurgeAllConfirmText,
    PurgeAllConfirmBtn,
    CancelBtn,
    PerfMediaEngineTitle,
    NativeHttpsFallbackCheckbox,
    ShowPerfBadgeCheckbox,
    AppSecuritySummaryTitle,
    GpuWgpuHardware,
    GpuProceduralMesh,

    // --- Bildirimler (Toasts), Dosya Diyalogları & Hata Kurtarma ---
    OpenSettingsBtn,
    UpdateNowBtn,
    DismissTooltip,
    ToastAuthRequired,
    ToastSignedOutCleaned,
    ToastPhotoAddedOne,
    ToastClipboardPasted,
    ToastClipboardEmpty,
    ToastSavedToDisk,
    ToastImageCopied,
    ToastClipboardError,
    ToastImageConvertError,
    ToastResponseCopied,
    ToastCodeCopied,
    ToastSyncingAll,
    ToastRefreshingSession,
    ToastUnsafeLinkBlocked,
    ToastAutostartEnabled,
    ToastAutostartDisabled,
    ToastZeroDiskEnabled,
    ToastZeroDiskDisabled,
    ToastCaptureEnabled,
    ToastCaptureFailed,
    ToastCaptureDisabled,
    FileDialogAttachTitle,
    FileDialogImagesFilter,
    FileDialogSaveTitle,
    PromptAuthRequiredMsg,
    HistoryTimeoutError,
}

/// Anahtar tamlığı birim testi için tüm `TextKey` varyantlarının listesi.
#[cfg(test)]
pub const ALL_KEYS: &[TextKey] = &[
    TextKey::NewChat,
    TextKey::NewChatTooltip,
    TextKey::CollapseSidebarTooltip,
    TextKey::OpenSidebarTooltip,
    TextKey::SearchChatsTooltip,
    TextKey::SearchChatsPlaceholder,
    TextKey::FilterAll,
    TextKey::FilterPinned,
    TextKey::ShowAllChatsTooltip,
    TextKey::ShowPinnedOnlyTooltip,
    TextKey::SyncHistoryNowTooltip,
    TextKey::UnpinChat,
    TextKey::PinChat,
    TextKey::DeleteChat,
    TextKey::EmptyPinned,
    TextKey::EmptySearch,
    TextKey::EmptyAuthRequired,
    TextKey::EmptyLoadingHistory,
    TextKey::LoadingOlderChats,
    TextKey::NoMoreOlderChats,
    TextKey::ProfileFallback,
    TextKey::ProfileLoading,
    TextKey::SignIn,
    TextKey::GoogleSignIn,
    TextKey::Connecting,
    TextKey::VerifyingSession,
    TextKey::Offline,
    TextKey::SessionUnavailable,
    TextKey::AccountAndSessionTooltip,
    TextKey::SettingsTooltip,
    TextKey::WelcomeHeading,
    TextKey::SignInWithGoogleCta,
    TextKey::PerfIdleSleep,
    TextKey::PerfLowPower,
    TextKey::AskGeminiPlaceholder,
    TextKey::AttachFilesTooltip,
    TextKey::PasteImageLabel,
    TextKey::PasteImageTooltip,
    TextKey::StopGenerationTooltip,
    TextKey::SendTooltip,
    TextKey::ModelFallbackLabel,
    TextKey::ModelPickerTooltip,
    TextKey::UploadFileOrPhoto,
    TextKey::PastePhotoFromClipboard,
    TextKey::LiveModelsSyncing,
    TextKey::ModelsSyncFailedTitle,
    TextKey::ModelsSwitching,
    TextKey::ThinkingLevelUnavailable,
    TextKey::ClickToRefresh,
    TextKey::ThinkingLevel,
    TextKey::ThinkingLowTitle,
    TextKey::ThinkingLowSub,
    TextKey::ThinkingMedTitle,
    TextKey::ThinkingMedSub,
    TextKey::ThinkingHighTitle,
    TextKey::ThinkingHighSub,
    TextKey::ClickToEnlarge,
    TextKey::Retry,
    TextKey::RemovePhotoTooltip,
    TextKey::DropSinglePhoto,
    TextKey::SupportedFormatsHint,
    TextKey::LoadingHistoryTitle,
    TextKey::LoadingHistorySubtitle,
    TextKey::LoadHistoryFailedTitle,
    TextKey::RetryButton,
    TextKey::ThinkingEllipsis,
    TextKey::GenerationStopped,
    TextKey::CopyResponseTooltip,
    TextKey::Stopped,
    TextKey::ImageLoading,
    TextKey::ImagePreparing,
    TextKey::LightboxReset,
    TextKey::LightboxCopy,
    TextKey::LightboxSave,
    TextKey::LightboxClose,
    TextKey::CodeFallbackLang,
    TextKey::WritingEllipsis,
    TextKey::Copied,
    TextKey::Copy,
    TextKey::UnsafeLinkBlockedTooltip,
    TextKey::AttachQueued,
    TextKey::AttachReading,
    TextKey::AttachLoading,
    TextKey::AttachDecoding,
    TextKey::TrayOpenApp,
    TextKey::TrayNewChat,
    TextKey::TraySettings,
    TextKey::TrayQuitCompletely,
    TextKey::TrayTooltip,
    TextKey::SettingsTitle,
    TextKey::CloseEscTooltip,
    TextKey::TabAccount,
    TextKey::TabAppearance,
    TextKey::TabSystem,
    TextKey::TabPrivacyData,
    TextKey::GoogleUserFallback,
    TextKey::NotSignedIn,
    TextKey::PlanFree,
    TextKey::PlanPro,
    TextKey::PlanUltra,
    TextKey::StatusActive,
    TextKey::StatusWaitingLogin,
    TextKey::StatusConnecting,
    TextKey::StatusOffline,
    TextKey::SessionMgmtTitle,
    TextKey::SessionMgmtDesc,
    TextKey::OpenAuthWindowBtn,
    TextKey::RefreshSessionHistoryBtn,
    TextKey::SignOutBtn,
    TextKey::LanguageSectionTitle,
    TextKey::LanguageDesc,
    TextKey::LanguageAuto,
    TextKey::ThemeContrastTitle,
    TextKey::ThemeDark,
    TextKey::ThemeLight,
    TextKey::HighContrastCheckbox,
    TextKey::ChatColumnWidthTitle,
    TextKey::WidthNarrow,
    TextKey::WidthStandard,
    TextKey::WidthWide,
    TextKey::StreamSpeedTitle,
    TextKey::SpeedCalm,
    TextKey::SpeedNormal,
    TextKey::SpeedFast,
    TextKey::SendOnEnterCheckbox,
    TextKey::GlobalHotkeyTitle,
    TextKey::GlobalHotkeyDesc,
    TextKey::GlobalHotkeyEnableCheckbox,
    TextKey::GlobalHotkeyToggleHideCheckbox,
    TextKey::GlobalHotkeyPresetsLabel,
    TextKey::GlobalHotkeyRecordBtn,
    TextKey::GlobalHotkeyRecordingHint,
    TextKey::GlobalHotkeyCancelRecordBtn,
    TextKey::GlobalHotkeyStatusDisabled,
    TextKey::GlobalHotkeyNeedModifier,
    TextKey::HotkeyConflictTitle,
    TextKey::HotkeyReservedTitle,
    TextKey::BackgroundTrayTitle,
    TextKey::MinimizeToTrayCheckbox,
    TextKey::MinimizeToTrayDesc,
    TextKey::LaunchAtStartupCheckbox,
    TextKey::WindowAccessibilityTitle,
    TextKey::RememberBoundsCheckbox,
    TextKey::ReduceMotionCheckbox,
    TextKey::PrivacySecurityTitle,
    TextKey::ZeroDiskTraceCheckbox,
    TextKey::ZeroDiskTraceDesc,
    TextKey::CaptureProtectionCheckbox,
    TextKey::CaptureProtectionDesc,
    TextKey::IsolatedDataTitle,
    TextKey::HistoryRamOnly,
    TextKey::HistoryDpapiEncrypted,
    TextKey::OpenDataFolderBtn,
    TextKey::ClearMediaCacheBtn,
    TextKey::PurgeAllDataBtn,
    TextKey::PurgeAllConfirmText,
    TextKey::PurgeAllConfirmBtn,
    TextKey::CancelBtn,
    TextKey::PerfMediaEngineTitle,
    TextKey::NativeHttpsFallbackCheckbox,
    TextKey::ShowPerfBadgeCheckbox,
    TextKey::AppSecuritySummaryTitle,
    TextKey::GpuWgpuHardware,
    TextKey::GpuProceduralMesh,
    TextKey::OpenSettingsBtn,
    TextKey::UpdateNowBtn,
    TextKey::DismissTooltip,
    TextKey::ToastAuthRequired,
    TextKey::ToastSignedOutCleaned,
    TextKey::ToastPhotoAddedOne,
    TextKey::ToastClipboardPasted,
    TextKey::ToastClipboardEmpty,
    TextKey::ToastSavedToDisk,
    TextKey::ToastImageCopied,
    TextKey::ToastClipboardError,
    TextKey::ToastImageConvertError,
    TextKey::ToastResponseCopied,
    TextKey::ToastCodeCopied,
    TextKey::ToastSyncingAll,
    TextKey::ToastRefreshingSession,
    TextKey::ToastUnsafeLinkBlocked,
    TextKey::ToastAutostartEnabled,
    TextKey::ToastAutostartDisabled,
    TextKey::ToastZeroDiskEnabled,
    TextKey::ToastZeroDiskDisabled,
    TextKey::ToastCaptureEnabled,
    TextKey::ToastCaptureFailed,
    TextKey::ToastCaptureDisabled,
    TextKey::FileDialogAttachTitle,
    TextKey::FileDialogImagesFilter,
    TextKey::FileDialogSaveTitle,
    TextKey::PromptAuthRequiredMsg,
    TextKey::HistoryTimeoutError,
];

/// Verilen dil ve anahtar için sabit yerelleştirilmiş metni döndürür.
pub const fn t(lang: Lang, key: TextKey) -> &'static str {
    match key {
        // --- Kenar Çubuğu ---
        TextKey::NewChat => match lang {
            Lang::Tr => "Yeni sohbet",
            Lang::En => "New chat",
            Lang::Ru => "Новый чат",
        },
        TextKey::NewChatTooltip => match lang {
            Lang::Tr => "Yeni sohbet başlat (Ctrl+N)",
            Lang::En => "Start a new chat (Ctrl+N)",
            Lang::Ru => "Начать новый чат (Ctrl+N)",
        },
        TextKey::CollapseSidebarTooltip => match lang {
            Lang::Tr => "Kenar çubuğunu daralt (Ctrl+B)",
            Lang::En => "Collapse sidebar (Ctrl+B)",
            Lang::Ru => "Свернуть боковую панель (Ctrl+B)",
        },
        TextKey::OpenSidebarTooltip => match lang {
            Lang::Tr => "Kenar çubuğunu aç (Ctrl+B)",
            Lang::En => "Open sidebar (Ctrl+B)",
            Lang::Ru => "Открыть боковую панель (Ctrl+B)",
        },
        TextKey::SearchChatsTooltip => match lang {
            Lang::Tr => "Sohbetlerde ara",
            Lang::En => "Search chats",
            Lang::Ru => "Поиск по чатам",
        },
        TextKey::SearchChatsPlaceholder => match lang {
            Lang::Tr => "Sohbetlerde ara…",
            Lang::En => "Search chats…",
            Lang::Ru => "Поиск по чатам…",
        },
        TextKey::FilterAll => match lang {
            Lang::Tr => "Tümü",
            Lang::En => "All",
            Lang::Ru => "Все",
        },
        TextKey::FilterPinned => match lang {
            Lang::Tr => "Sabitlenenler",
            Lang::En => "Pinned",
            Lang::Ru => "Закреплённые",
        },
        TextKey::ShowAllChatsTooltip => match lang {
            Lang::Tr => "Tüm sohbetleri göster",
            Lang::En => "Show all chats",
            Lang::Ru => "Показать все чаты",
        },
        TextKey::ShowPinnedOnlyTooltip => match lang {
            Lang::Tr => "Yalnızca sabitlenenleri göster",
            Lang::En => "Show pinned chats only",
            Lang::Ru => "Показать только закреплённые",
        },
        TextKey::SyncHistoryNowTooltip => match lang {
            Lang::Tr => "Sohbet geçmişini şimdi eşitle",
            Lang::En => "Sync chat history now",
            Lang::Ru => "Синхронизировать историю сейчас",
        },
        TextKey::UnpinChat => match lang {
            Lang::Tr => "Sabitlemeyi kaldır",
            Lang::En => "Unpin chat",
            Lang::Ru => "Открепить чат",
        },
        TextKey::PinChat => match lang {
            Lang::Tr => "Sohbeti sabitle",
            Lang::En => "Pin chat",
            Lang::Ru => "Закрепить чат",
        },
        TextKey::DeleteChat => match lang {
            Lang::Tr => "Sohbeti sil",
            Lang::En => "Delete chat",
            Lang::Ru => "Удалить чат",
        },
        TextKey::EmptyPinned => match lang {
            Lang::Tr => "Sabitlenmiş sohbet yok",
            Lang::En => "No pinned chats",
            Lang::Ru => "Нет закреплённых чатов",
        },
        TextKey::EmptySearch => match lang {
            Lang::Tr => "Eşleşen sohbet bulunamadı",
            Lang::En => "No matching chats found",
            Lang::Ru => "Совпадающие чаты не найдены",
        },
        TextKey::EmptyAuthRequired => match lang {
            Lang::Tr => "Geçmiş için oturum açın",
            Lang::En => "Sign in to view history",
            Lang::Ru => "Войдите, чтобы увидеть историю",
        },
        TextKey::EmptyLoadingHistory => match lang {
            Lang::Tr => "Sohbet geçmişi yükleniyor…",
            Lang::En => "Loading chat history…",
            Lang::Ru => "Загрузка истории чатов…",
        },
        TextKey::LoadingOlderChats => match lang {
            Lang::Tr => "Daha eski sohbetler yükleniyor…",
            Lang::En => "Loading older chats…",
            Lang::Ru => "Загрузка старых чатов…",
        },
        TextKey::NoMoreOlderChats => match lang {
            Lang::Tr => "Tüm sohbetler yüklendi",
            Lang::En => "All chats loaded",
            Lang::Ru => "Все чаты загружены",
        },
        TextKey::ProfileFallback => match lang {
            Lang::Tr => "Profil",
            Lang::En => "Profile",
            Lang::Ru => "Профиль",
        },
        TextKey::ProfileLoading => match lang {
            Lang::Tr => "Profil yükleniyor…",
            Lang::En => "Loading profile…",
            Lang::Ru => "Загрузка профиля…",
        },
        TextKey::SignIn => match lang {
            Lang::Tr => "Oturum aç",
            Lang::En => "Sign in",
            Lang::Ru => "Войти",
        },
        TextKey::GoogleSignIn => match lang {
            Lang::Tr => "Google girişi",
            Lang::En => "Google sign-in",
            Lang::Ru => "Вход через Google",
        },
        TextKey::Connecting => match lang {
            Lang::Tr => "Bağlanıyor…",
            Lang::En => "Connecting…",
            Lang::Ru => "Подключение…",
        },
        TextKey::VerifyingSession => match lang {
            Lang::Tr => "Oturum doğrulanıyor",
            Lang::En => "Verifying session",
            Lang::Ru => "Проверка сессии",
        },
        TextKey::Offline => match lang {
            Lang::Tr => "Çevrimdışı",
            Lang::En => "Offline",
            Lang::Ru => "Не в сети",
        },
        TextKey::SessionUnavailable => match lang {
            Lang::Tr => "Oturum erişilemiyor",
            Lang::En => "Session unavailable",
            Lang::Ru => "Сессия недоступна",
        },
        TextKey::AccountAndSessionTooltip => match lang {
            Lang::Tr => "Hesap ve oturum ayarları",
            Lang::En => "Account and session settings",
            Lang::Ru => "Настройки аккаунта и сессии",
        },
        TextKey::SettingsTooltip => match lang {
            Lang::Tr => "Ayarlar (Ctrl+,)",
            Lang::En => "Settings (Ctrl+,)",
            Lang::Ru => "Настройки (Ctrl+,)",
        },

        // --- Karşılama & Üst Şerit ---
        TextKey::WelcomeHeading => match lang {
            Lang::Tr => "Nereden başlayalım?",
            Lang::En => "Where should we start?",
            Lang::Ru => "С чего начнём?",
        },
        TextKey::SignInWithGoogleCta => match lang {
            Lang::Tr => "Google hesabınızla oturum açın →",
            Lang::En => "Sign in with your Google account →",
            Lang::Ru => "Войдите в аккаунт Google →",
        },
        TextKey::PerfIdleSleep => match lang {
            Lang::Tr => "Boşta · 0 FPS",
            Lang::En => "Idle · 0 FPS",
            Lang::Ru => "Простой · 0 FPS",
        },
        TextKey::PerfLowPower => match lang {
            Lang::Tr => "Düşük Güç",
            Lang::En => "Low Power",
            Lang::Ru => "Энергосбережение",
        },

        // --- Yazma Kutusu (Composer) ---
        TextKey::AskGeminiPlaceholder => match lang {
            Lang::Tr => "Gemini'a sorun",
            Lang::En => "Ask Gemini",
            Lang::Ru => "Спросите Gemini",
        },
        TextKey::AttachFilesTooltip => match lang {
            Lang::Tr => "Dosya veya fotoğraf ekle",
            Lang::En => "Attach file or photo",
            Lang::Ru => "Прикрепить файл или фото",
        },
        TextKey::PasteImageLabel => match lang {
            Lang::Tr => "Görsel yapıştır",
            Lang::En => "Paste image",
            Lang::Ru => "Вставить фото",
        },
        TextKey::PasteImageTooltip => match lang {
            Lang::Tr => "Panodaki görseli yapıştır (Ctrl+V)",
            Lang::En => "Paste image from clipboard (Ctrl+V)",
            Lang::Ru => "Вставить изображение из буфера (Ctrl+V)",
        },
        TextKey::StopGenerationTooltip => match lang {
            Lang::Tr => "Yanıt üretimini durdur",
            Lang::En => "Stop generating",
            Lang::Ru => "Остановить генерацию",
        },
        TextKey::SendTooltip => match lang {
            Lang::Tr => "Gönder (Enter)",
            Lang::En => "Send (Enter)",
            Lang::Ru => "Отправить (Enter)",
        },
        TextKey::ModelFallbackLabel => match lang {
            Lang::Tr => "Model",
            Lang::En => "Model",
            Lang::Ru => "Модель",
        },
        TextKey::ModelPickerTooltip => match lang {
            Lang::Tr => "Aktif Gemini modelini ve düşünme düzeyini seçin",
            Lang::En => "Choose active Gemini model and thinking level",
            Lang::Ru => "Выберите модель Gemini и уровень размышления",
        },
        TextKey::UploadFileOrPhoto => match lang {
            Lang::Tr => "Dosya veya fotoğraf yükle",
            Lang::En => "Upload file or photo",
            Lang::Ru => "Загрузить файл или фото",
        },
        TextKey::PastePhotoFromClipboard => match lang {
            Lang::Tr => "Panodan fotoğraf yapıştır",
            Lang::En => "Paste photo from clipboard",
            Lang::Ru => "Вставить фото из буфера обмена",
        },
        TextKey::LiveModelsSyncing => match lang {
            Lang::Tr => "Canlı modeller senkronize ediliyor…",
            Lang::En => "Syncing live models…",
            Lang::Ru => "Синхронизация моделей…",
        },
        TextKey::ModelsSyncFailedTitle => match lang {
            Lang::Tr => "Canlı modeller okunamadı",
            Lang::En => "Could not load live models",
            Lang::Ru => "Не удалось загрузить модели",
        },
        TextKey::ModelsSwitching => match lang {
            Lang::Tr => "Değiştiriliyor…",
            Lang::En => "Switching…",
            Lang::Ru => "Переключение…",
        },
        TextKey::ThinkingLevelUnavailable => match lang {
            Lang::Tr => "Bu model için kullanılamıyor",
            Lang::En => "Unavailable for this model",
            Lang::Ru => "Недоступно для этой модели",
        },
        TextKey::ClickToRefresh => match lang {
            Lang::Tr => "Yenilemek için tıklayın",
            Lang::En => "Click to refresh",
            Lang::Ru => "Нажмите, чтобы обновить",
        },
        TextKey::ThinkingLevel => match lang {
            Lang::Tr => "Düşünme düzeyi",
            Lang::En => "Thinking level",
            Lang::Ru => "Уровень размышления",
        },
        TextKey::ThinkingLowTitle => match lang {
            Lang::Tr => "Düşük",
            Lang::En => "Low",
            Lang::Ru => "Низкий",
        },
        TextKey::ThinkingLowSub => match lang {
            Lang::Tr => "Hızlı ve verimli",
            Lang::En => "Fast and efficient",
            Lang::Ru => "Быстро и эффективно",
        },
        TextKey::ThinkingMedTitle => match lang {
            Lang::Tr => "Orta",
            Lang::En => "Medium",
            Lang::Ru => "Средний",
        },
        TextKey::ThinkingMedSub => match lang {
            Lang::Tr => "Dengeli derinlik",
            Lang::En => "Balanced depth",
            Lang::Ru => "Сбалансированная глубина",
        },
        TextKey::ThinkingHighTitle => match lang {
            Lang::Tr => "Yüksek",
            Lang::En => "High",
            Lang::Ru => "Высокий",
        },
        TextKey::ThinkingHighSub => match lang {
            Lang::Tr => "Ekstra kapsamlı",
            Lang::En => "Extra thorough",
            Lang::Ru => "Максимальная проработка",
        },
        TextKey::ClickToEnlarge => match lang {
            Lang::Tr => "Büyütmek için tıklayın",
            Lang::En => "Click to enlarge",
            Lang::Ru => "Нажмите, чтобы увеличить",
        },
        TextKey::Retry => match lang {
            Lang::Tr => "Tekrar dene",
            Lang::En => "Retry",
            Lang::Ru => "Повторить",
        },
        TextKey::RemovePhotoTooltip => match lang {
            Lang::Tr => "Fotoğrafı kaldır",
            Lang::En => "Remove photo",
            Lang::Ru => "Удалить фото",
        },
        TextKey::DropSinglePhoto => match lang {
            Lang::Tr => "Fotoğrafı eklemek için bırakın",
            Lang::En => "Drop to attach photo",
            Lang::Ru => "Отпустите, чтобы прикрепить фото",
        },
        TextKey::SupportedFormatsHint => match lang {
            Lang::Tr => "PNG · JPEG · WebP · GIF · BMP desteklenir",
            Lang::En => "Supports PNG · JPEG · WebP · GIF · BMP",
            Lang::Ru => "Поддерживаются PNG · JPEG · WebP · GIF · BMP",
        },

        // --- Sohbet Akışı & Lightbox ---
        TextKey::LoadingHistoryTitle => match lang {
            Lang::Tr => "Geçmiş yükleniyor...",
            Lang::En => "Loading history...",
            Lang::Ru => "Загрузка истории...",
        },
        TextKey::LoadingHistorySubtitle => match lang {
            Lang::Tr => "Sohbet akışı ve medyalar hazırlanıyor",
            Lang::En => "Preparing messages and media",
            Lang::Ru => "Подготовка сообщений и медиафайлов",
        },
        TextKey::LoadHistoryFailedTitle => match lang {
            Lang::Tr => "Sohbet yüklenemedi",
            Lang::En => "Could not load chat",
            Lang::Ru => "Не удалось загрузить чат",
        },
        TextKey::RetryButton => match lang {
            Lang::Tr => "Tekrar Dene",
            Lang::En => "Try Again",
            Lang::Ru => "Повторить",
        },
        TextKey::ThinkingEllipsis => match lang {
            Lang::Tr => "Düşünüyor…",
            Lang::En => "Thinking…",
            Lang::Ru => "Думает…",
        },
        TextKey::GenerationStopped => match lang {
            Lang::Tr => "Üretim durduruldu.",
            Lang::En => "Generation stopped.",
            Lang::Ru => "Генерация остановлена.",
        },
        TextKey::CopyResponseTooltip => match lang {
            Lang::Tr => "Yanıtı kopyala",
            Lang::En => "Copy response",
            Lang::Ru => "Копировать ответ",
        },
        TextKey::Stopped => match lang {
            Lang::Tr => "Durduruldu",
            Lang::En => "Stopped",
            Lang::Ru => "Остановлено",
        },
        TextKey::ImageLoading => match lang {
            Lang::Tr => "Görsel yükleniyor…",
            Lang::En => "Loading image…",
            Lang::Ru => "Загрузка изображения…",
        },
        TextKey::ImagePreparing => match lang {
            Lang::Tr => "Görsel hazırlanıyor…",
            Lang::En => "Preparing image…",
            Lang::Ru => "Подготовка изображения…",
        },
        TextKey::LightboxReset => match lang {
            Lang::Tr => "Sıfırla",
            Lang::En => "Reset",
            Lang::Ru => "Сброс",
        },
        TextKey::LightboxCopy => match lang {
            Lang::Tr => "Kopyala",
            Lang::En => "Copy",
            Lang::Ru => "Копировать",
        },
        TextKey::LightboxSave => match lang {
            Lang::Tr => "Kaydet",
            Lang::En => "Save",
            Lang::Ru => "Сохранить",
        },
        TextKey::LightboxClose => match lang {
            Lang::Tr => "Kapat",
            Lang::En => "Close",
            Lang::Ru => "Закрыть",
        },

        // --- Markdown & Ek Durumları ---
        TextKey::CodeFallbackLang => match lang {
            Lang::Tr => "kod",
            Lang::En => "code",
            Lang::Ru => "код",
        },
        TextKey::WritingEllipsis => match lang {
            Lang::Tr => "· yazılıyor…",
            Lang::En => "· writing…",
            Lang::Ru => "· печатает…",
        },
        TextKey::Copied => match lang {
            Lang::Tr => "Kopyalandı",
            Lang::En => "Copied",
            Lang::Ru => "Скопировано",
        },
        TextKey::Copy => match lang {
            Lang::Tr => "Kopyala",
            Lang::En => "Copy",
            Lang::Ru => "Копировать",
        },
        TextKey::UnsafeLinkBlockedTooltip => match lang {
            Lang::Tr => "Güvenlik nedeniyle engellenen bağlantı şeması",
            Lang::En => "Link scheme blocked for security",
            Lang::Ru => "Схема ссылки заблокирована в целях безопасности",
        },
        TextKey::AttachQueued => match lang {
            Lang::Tr => "Sırada",
            Lang::En => "Queued",
            Lang::Ru => "В очереди",
        },
        TextKey::AttachReading => match lang {
            Lang::Tr => "Okunuyor…",
            Lang::En => "Reading…",
            Lang::Ru => "Чтение…",
        },
        TextKey::AttachLoading => match lang {
            Lang::Tr => "Yükleniyor…",
            Lang::En => "Loading…",
            Lang::Ru => "Загрузка…",
        },
        TextKey::AttachDecoding => match lang {
            Lang::Tr => "Hazırlanıyor…",
            Lang::En => "Preparing…",
            Lang::Ru => "Подготовка…",
        },

        // --- Sistem Tepsisi ---
        TextKey::TrayOpenApp => match lang {
            Lang::Tr => "Uygulamayı Aç",
            Lang::En => "Open App",
            Lang::Ru => "Открыть приложение",
        },
        TextKey::TrayNewChat => match lang {
            Lang::Tr => "Yeni Sohbet",
            Lang::En => "New Chat",
            Lang::Ru => "Новый чат",
        },
        TextKey::TraySettings => match lang {
            Lang::Tr => "Ayarlar",
            Lang::En => "Settings",
            Lang::Ru => "Настройки",
        },
        TextKey::TrayQuitCompletely => match lang {
            Lang::Tr => "Tamamen Çıkış Yap",
            Lang::En => "Quit Completely",
            Lang::Ru => "Выйти полностью",
        },
        TextKey::TrayTooltip => match lang {
            Lang::Tr => "Gemini Desktop",
            Lang::En => "Gemini Desktop",
            Lang::Ru => "Gemini Desktop",
        },

        // --- Ayarlar Modalı ---
        TextKey::SettingsTitle => match lang {
            Lang::Tr => "Ayarlar",
            Lang::En => "Settings",
            Lang::Ru => "Настройки",
        },
        TextKey::CloseEscTooltip => match lang {
            Lang::Tr => "Kapat (Esc)",
            Lang::En => "Close (Esc)",
            Lang::Ru => "Закрыть (Esc)",
        },
        TextKey::TabAccount => match lang {
            Lang::Tr => "Hesap ve Oturum",
            Lang::En => "Account & Session",
            Lang::Ru => "Аккаунт и сессия",
        },
        TextKey::TabAppearance => match lang {
            Lang::Tr => "Görünüm ve Sohbet",
            Lang::En => "Appearance & Chat",
            Lang::Ru => "Вид и чат",
        },
        TextKey::TabSystem => match lang {
            Lang::Tr => "Sistem ve Arka Plan",
            Lang::En => "System & Background",
            Lang::Ru => "Система и фон",
        },
        TextKey::TabPrivacyData => match lang {
            Lang::Tr => "Gizlilik ve Veri",
            Lang::En => "Privacy & Data",
            Lang::Ru => "Приватность и данные",
        },

        // --- Ayarlar: Hesap ---
        TextKey::GoogleUserFallback => match lang {
            Lang::Tr => "Google Kullanıcısı",
            Lang::En => "Google User",
            Lang::Ru => "Пользователь Google",
        },
        TextKey::NotSignedIn => match lang {
            Lang::Tr => "Oturum açık değil",
            Lang::En => "Not signed in",
            Lang::Ru => "Вход не выполнен",
        },
        TextKey::PlanFree => match lang {
            Lang::Tr => "Ücretsiz",
            Lang::En => "Free",
            Lang::Ru => "Бесплатный",
        },
        TextKey::PlanPro => match lang {
            Lang::Tr => "Pro",
            Lang::En => "Pro",
            Lang::Ru => "Pro",
        },
        TextKey::PlanUltra => match lang {
            Lang::Tr => "Ultra",
            Lang::En => "Ultra",
            Lang::Ru => "Ultra",
        },
        TextKey::StatusActive => match lang {
            Lang::Tr => "Oturum aktif",
            Lang::En => "Session active",
            Lang::Ru => "Сессия активна",
        },
        TextKey::StatusWaitingLogin => match lang {
            Lang::Tr => "Giriş bekleniyor",
            Lang::En => "Waiting for sign-in",
            Lang::Ru => "Ожидание входа",
        },
        TextKey::StatusConnecting => match lang {
            Lang::Tr => "Bağlanıyor…",
            Lang::En => "Connecting…",
            Lang::Ru => "Подключение…",
        },
        TextKey::StatusOffline => match lang {
            Lang::Tr => "Çevrimdışı",
            Lang::En => "Offline",
            Lang::Ru => "Не в сети",
        },
        TextKey::SessionMgmtTitle => match lang {
            Lang::Tr => "Google Oturumu ve Geçmiş Yönetimi",
            Lang::En => "Google Session & History Management",
            Lang::Ru => "Сессия Google и управление историей",
        },
        TextKey::SessionMgmtDesc => match lang {
            Lang::Tr => "İzole WebView2 oturum penceresini açarak giriş yapabilir, sohbet geçmişini ve canlı modelleri zorla eşitleyebilir veya oturumdan çıkış yapabilirsiniz.",
            Lang::En => "Open the isolated WebView2 sign-in window, force-sync your chat history and live models, or sign out cleanly.",
            Lang::Ru => "Откройте изолированное окно входа WebView2, принудительно синхронизируйте историю чатов и модели или выйдите из аккаунта.",
        },
        TextKey::OpenAuthWindowBtn => match lang {
            Lang::Tr => "Google Oturum Penceresini Aç",
            Lang::En => "Open Google Sign-In Window",
            Lang::Ru => "Открыть окно входа Google",
        },
        TextKey::RefreshSessionHistoryBtn => match lang {
            Lang::Tr => "Oturumu ve Geçmişi Yenile",
            Lang::En => "Refresh Session & History",
            Lang::Ru => "Обновить сессию и историю",
        },
        TextKey::SignOutBtn => match lang {
            Lang::Tr => "Çıkış Yap",
            Lang::En => "Sign Out",
            Lang::Ru => "Выйти",
        },

        // --- Ayarlar: Görünüm ve Sohbet ---
        TextKey::LanguageSectionTitle => match lang {
            Lang::Tr => "Uygulama Dili",
            Lang::En => "App Language",
            Lang::Ru => "Язык интерфейса",
        },
        TextKey::LanguageDesc => match lang {
            Lang::Tr => "Değişiklik yeniden başlatma olmadan arayüze ve sistem tepsisi menüsüne anında uygulanır.",
            Lang::En => "Applies immediately to the entire UI and system tray menu without restarting.",
            Lang::Ru => "Применяется мгновенно ко всему интерфейсу и меню в трее без перезапуска.",
        },
        TextKey::LanguageAuto => match lang {
            Lang::Tr => "Sistem",
            Lang::En => "System",
            Lang::Ru => "Система",
        },
        TextKey::ThemeContrastTitle => match lang {
            Lang::Tr => "Tema ve Kontrast",
            Lang::En => "Theme & Contrast",
            Lang::Ru => "Тема и контраст",
        },
        TextKey::ThemeDark => match lang {
            Lang::Tr => "Koyu (Gemini)",
            Lang::En => "Dark (Gemini)",
            Lang::Ru => "Тёмная (Gemini)",
        },
        TextKey::ThemeLight => match lang {
            Lang::Tr => "Açık",
            Lang::En => "Light",
            Lang::Ru => "Светлая",
        },
        TextKey::HighContrastCheckbox => match lang {
            Lang::Tr => "Yüksek kontrastlı metin ve ayırıcılar",
            Lang::En => "High-contrast text and dividers",
            Lang::Ru => "Высококонтрастный текст и разделители",
        },
        TextKey::ChatColumnWidthTitle => match lang {
            Lang::Tr => "Sohbet sütun genişliği",
            Lang::En => "Chat column width",
            Lang::Ru => "Ширина колонки чата",
        },
        TextKey::WidthNarrow => match lang {
            Lang::Tr => "Dar",
            Lang::En => "Narrow",
            Lang::Ru => "Узкая",
        },
        TextKey::WidthStandard => match lang {
            Lang::Tr => "Standart",
            Lang::En => "Standard",
            Lang::Ru => "Стандартная",
        },
        TextKey::WidthWide => match lang {
            Lang::Tr => "Geniş",
            Lang::En => "Wide",
            Lang::Ru => "Широкая",
        },
        TextKey::StreamSpeedTitle => match lang {
            Lang::Tr => "Akıcı yanıt yazım hızı",
            Lang::En => "Smooth response reveal speed",
            Lang::Ru => "Скорость плавного вывода ответа",
        },
        TextKey::SpeedCalm => match lang {
            Lang::Tr => "Sakin",
            Lang::En => "Calm",
            Lang::Ru => "Спокойная",
        },
        TextKey::SpeedNormal => match lang {
            Lang::Tr => "Normal",
            Lang::En => "Normal",
            Lang::Ru => "Обычная",
        },
        TextKey::SpeedFast => match lang {
            Lang::Tr => "Hızlı",
            Lang::En => "Fast",
            Lang::Ru => "Быстрая",
        },
        TextKey::SendOnEnterCheckbox => match lang {
            Lang::Tr => "Enter ile gönder (yeni satır için Shift+Enter)",
            Lang::En => "Send with Enter (Shift+Enter for new line)",
            Lang::Ru => "Отправлять по Enter (Shift+Enter — новая строка)",
        },

        // --- Ayarlar: Sistem ve Global Kısayol ---
        TextKey::GlobalHotkeyTitle => match lang {
            Lang::Tr => "Global Çağırma Kısayolu",
            Lang::En => "Global Summon Shortcut",
            Lang::Ru => "Глобальная клавиша вызова",
        },
        TextKey::GlobalHotkeyDesc => match lang {
            Lang::Tr => "Herhangi bir uygulamadayken Gemini Desktop penceresini anında öne getirir ve yazma kutusuna odaklanır.",
            Lang::En => "Instantly brings Gemini Desktop to the front from any app and focuses the composer.",
            Lang::Ru => "Мгновенно выводит Gemini Desktop поверх других окон и переводит фокус в поле ввода.",
        },
        TextKey::GlobalHotkeyEnableCheckbox => match lang {
            Lang::Tr => "Sistem genelinde global kısayolu etkinleştir",
            Lang::En => "Enable system-wide global shortcut",
            Lang::Ru => "Включить глобальное сочетание клавиш",
        },
        TextKey::GlobalHotkeyToggleHideCheckbox => match lang {
            Lang::Tr => "Pencere zaten odaktayken kısayola tekrar basıldığında gizle",
            Lang::En => "Hide window when shortcut is pressed while already focused",
            Lang::Ru => "Скрывать окно при повторном нажатии, если оно уже в фокусе",
        },
        TextKey::GlobalHotkeyPresetsLabel => match lang {
            Lang::Tr => "Kısayol kombinasyonu:",
            Lang::En => "Shortcut combination:",
            Lang::Ru => "Сочетание клавиш:",
        },
        TextKey::GlobalHotkeyRecordBtn => match lang {
            Lang::Tr => "Özel Kısayol Kaydet…",
            Lang::En => "Record Custom…",
            Lang::Ru => "Записать своё…",
        },
        TextKey::GlobalHotkeyRecordingHint => match lang {
            Lang::Tr => "Yeni tuş kombinasyonuna basın (ör. Ctrl+Alt+G) · İptal için Esc",
            Lang::En => "Press a key combination (e.g. Ctrl+Alt+G) · Esc to cancel",
            Lang::Ru => "Нажмите сочетание (напр. Ctrl+Alt+G) · Esc для отмены",
        },
        TextKey::GlobalHotkeyCancelRecordBtn => match lang {
            Lang::Tr => "İptal",
            Lang::En => "Cancel",
            Lang::Ru => "Отмена",
        },
        TextKey::GlobalHotkeyStatusDisabled => match lang {
            Lang::Tr => "Global kısayol devre dışı.",
            Lang::En => "Global shortcut is disabled.",
            Lang::Ru => "Глобальное сочетание отключено.",
        },
        TextKey::GlobalHotkeyNeedModifier => match lang {
            Lang::Tr => "Lütfen en az bir değiştirici tuş (Ctrl, Alt veya Win) ile birlikte bir tuş seçin.",
            Lang::En => "Please include at least one modifier key (Ctrl, Alt, or Win) with a key.",
            Lang::Ru => "Используйте хотя бы одну клавишу-модификатор (Ctrl, Alt или Win) вместе с основной клавишей.",
        },
        TextKey::HotkeyConflictTitle => match lang {
            Lang::Tr => "Global Kısayol Çakışması",
            Lang::En => "Global Shortcut Conflict",
            Lang::Ru => "Конфликт глобального сочетания",
        },
        TextKey::HotkeyReservedTitle => match lang {
            Lang::Tr => "Windows Rezerve Kısayolu",
            Lang::En => "Windows Reserved Shortcut",
            Lang::Ru => "Зарезервированное сочетание Windows",
        },
        TextKey::BackgroundTrayTitle => match lang {
            Lang::Tr => "Arka Plan ve Sistem Tepsisi",
            Lang::En => "Background & System Tray",
            Lang::Ru => "Фоновый режим и системный трей",
        },
        TextKey::MinimizeToTrayCheckbox => match lang {
            Lang::Tr => "Pencere kapatıldığında (X) sistem tepsisine küçült ve arka planda çalış",
            Lang::En => "Minimize to system tray on close (X) and keep running in background",
            Lang::Ru => "Сворачивать в системный трей при закрытии (X) и работать в фоне",
        },
        TextKey::MinimizeToTrayDesc => match lang {
            Lang::Tr => "Tepsi ikonuna sol tıklayarak pencereyi anında öne getirebilir, sağ tıklayarak Tamamen Çıkış Yapabilirsiniz.",
            Lang::En => "Left-click the tray icon to bring the window to front, or right-click to Quit Completely.",
            Lang::Ru => "Нажмите ЛКМ по значку в трее, чтобы показать окно, или ПКМ для полного выхода.",
        },
        TextKey::LaunchAtStartupCheckbox => match lang {
            Lang::Tr => "Windows açıldığında otomatik başlat",
            Lang::En => "Launch automatically when Windows starts",
            Lang::Ru => "Запускать автоматически вместе с Windows",
        },
        TextKey::WindowAccessibilityTitle => match lang {
            Lang::Tr => "Pencere ve Erişilebilirlik",
            Lang::En => "Window & Accessibility",
            Lang::Ru => "Окно и доступность",
        },
        TextKey::RememberBoundsCheckbox => match lang {
            Lang::Tr => "Pencere konumunu ve boyutunu hatırla",
            Lang::En => "Remember window position and size",
            Lang::Ru => "Запоминать положение и размер окна",
        },
        TextKey::ReduceMotionCheckbox => match lang {
            Lang::Tr => "Hareketi azalt (anlık geçişler)",
            Lang::En => "Reduce motion (instant transitions)",
            Lang::Ru => "Уменьшить анимации (мгновенные переходы)",
        },

        // --- Ayarlar: Gizlilik ve Veri ---
        TextKey::PrivacySecurityTitle => match lang {
            Lang::Tr => "Gizlilik ve Güvenlik",
            Lang::En => "Privacy & Security",
            Lang::Ru => "Приватность и безопасность",
        },
        TextKey::ZeroDiskTraceCheckbox => match lang {
            Lang::Tr => "Yerel sohbet önbelleğini kapat (Sıfır Disk İzi Modu)",
            Lang::En => "Disable local chat cache (Zero-Disk-Trace Mode)",
            Lang::Ru => "Отключить локальный кэш чатов (режим нулевого следа)",
        },
        TextKey::ZeroDiskTraceDesc => match lang {
            Lang::Tr => "Açıldığında sohbet geçmişi diske hiç yazılmaz (yalnızca RAM'de tutulur). Kapalıyken Windows DPAPI ile yalnızca mevcut oturum kullanıcısına özel şifrelenir.",
            Lang::En => "When enabled, chat history is never written to disk (RAM only). When off, it is encrypted with user-scoped Windows DPAPI.",
            Lang::Ru => "При включении история чатов никогда не записывается на диск (только в ОЗУ). При выключении шифруется Windows DPAPI для текущего пользователя.",
        },
        TextKey::CaptureProtectionCheckbox => match lang {
            Lang::Tr => "Ekran görüntüsü ve kayıttan gizle",
            Lang::En => "Hide from screenshots & screen capture",
            Lang::Ru => "Скрыть от снимков и записи экрана",
        },
        TextKey::CaptureProtectionDesc => match lang {
            Lang::Tr => "Windows WDA_EXCLUDEFROMCAPTURE kullanarak pencereyi OBS, Discord ve ekran alıntısı araçlarından gizler.",
            Lang::En => "Uses Windows WDA_EXCLUDEFROMCAPTURE to hide this window from OBS, Discord, and snipping tools.",
            Lang::Ru => "Использует Windows WDA_EXCLUDEFROMCAPTURE для скрытия окна от OBS, Discord и инструментов захвата.",
        },
        TextKey::IsolatedDataTitle => match lang {
            Lang::Tr => "İzole Veri Klasörü ve Kalıcı Temizlik",
            Lang::En => "Isolated Data Folder & Permanent Wipe",
            Lang::Ru => "Изолированная папка данных и очистка",
        },
        TextKey::HistoryRamOnly => match lang {
            Lang::Tr => "Sıfır Disk İzi (RAM)",
            Lang::En => "Zero-Disk-Trace (RAM)",
            Lang::Ru => "Нулевой след (ОЗУ)",
        },
        TextKey::HistoryDpapiEncrypted => match lang {
            Lang::Tr => "DPAPI Şifreli",
            Lang::En => "DPAPI Encrypted",
            Lang::Ru => "Зашифровано DPAPI",
        },
        TextKey::OpenDataFolderBtn => match lang {
            Lang::Tr => "Veri Klasörünü Aç",
            Lang::En => "Open Data Folder",
            Lang::Ru => "Открыть папку данных",
        },
        TextKey::ClearMediaCacheBtn => match lang {
            Lang::Tr => "Medya Önbelleğini Temizle",
            Lang::En => "Clear Media Cache",
            Lang::Ru => "Очистить кэш медиа",
        },
        TextKey::PurgeAllDataBtn => match lang {
            Lang::Tr => "Tüm Yerel Verileri ve Önbelleği Kalıcı Sil",
            Lang::En => "Permanently Delete All Local Data & Cache",
            Lang::Ru => "Навсегда удалить все локальные данные и кэш",
        },
        TextKey::PurgeAllConfirmText => match lang {
            Lang::Tr => "Şifreli yerel sohbet geçmişi, medya önbelleği ve hata günlükleri kalıcı olarak silinecek (Google hesabınız etkilenmez).",
            Lang::En => "Encrypted local chat history, media cache, and crash logs will be permanently deleted (your Google account is unaffected).",
            Lang::Ru => "Зашифрованная локальная история чатов, кэш медиа и журналы сбоев будут безвозвратно удалены (аккаунт Google не пострадает).",
        },
        TextKey::PurgeAllConfirmBtn => match lang {
            Lang::Tr => "Onayla ve Kalıcı Sil",
            Lang::En => "Confirm Permanent Delete",
            Lang::Ru => "Подтвердить удаление",
        },
        TextKey::CancelBtn => match lang {
            Lang::Tr => "Vazgeç",
            Lang::En => "Cancel",
            Lang::Ru => "Отмена",
        },
        TextKey::PerfMediaEngineTitle => match lang {
            Lang::Tr => "Performans ve Medya Motoru",
            Lang::En => "Performance & Media Engine",
            Lang::Ru => "Производительность и медиа-движок",
        },
        TextKey::NativeHttpsFallbackCheckbox => match lang {
            Lang::Tr => "Otomatik yerel HTTPS medya yedeği (TLS 1.2+ / yönlendirme korumalı)",
            Lang::En => "Automatic native HTTPS media fallback (TLS 1.2+ / redirect-guarded)",
            Lang::Ru => "Автоматическая резервная загрузка медиа по HTTPS (TLS 1.2+)",
        },
        TextKey::ShowPerfBadgeCheckbox => match lang {
            Lang::Tr => "Sağ üstte canlı FPS / Boşta-Uyku göstergesini göster",
            Lang::En => "Show live FPS / Idle-Sleep badge in top-right corner",
            Lang::Ru => "Показывать индикатор FPS / простоя в правом верхнем углу",
        },
        TextKey::AppSecuritySummaryTitle => match lang {
            Lang::Tr => "Uygulama ve Güvenlik Özeti",
            Lang::En => "App & Security Summary",
            Lang::Ru => "Сводка о приложении и безопасности",
        },
        TextKey::GpuWgpuHardware => match lang {
            Lang::Tr => "wgpu WGSL Donanım",
            Lang::En => "wgpu WGSL Hardware",
            Lang::Ru => "Аппаратный wgpu WGSL",
        },
        TextKey::GpuProceduralMesh => match lang {
            Lang::Tr => "Prosedürel Mesh",
            Lang::En => "Procedural Mesh",
            Lang::Ru => "Процедурный Mesh",
        },

        // --- Bildirimler & Diyaloglar ---
        TextKey::OpenSettingsBtn => match lang {
            Lang::Tr => "Ayarlar'ı Aç",
            Lang::En => "Open Settings",
            Lang::Ru => "Открыть настройки",
        },
        TextKey::UpdateNowBtn => match lang {
            Lang::Tr => "Güncelleştir",
            Lang::En => "Update",
            Lang::Ru => "Обновить",
        },
        TextKey::DismissTooltip => match lang {
            Lang::Tr => "Kapat",
            Lang::En => "Dismiss",
            Lang::Ru => "Закрыть",
        },
        TextKey::ToastAuthRequired => match lang {
            Lang::Tr => "Google oturum açma gerekli",
            Lang::En => "Google sign-in required",
            Lang::Ru => "Требуется вход в аккаунт Google",
        },
        TextKey::ToastSignedOutCleaned => match lang {
            Lang::Tr => "Google oturumu kapatıldı ve yerel veriler temizlendi",
            Lang::En => "Signed out of Google and wiped local data",
            Lang::Ru => "Выход из Google выполнен, локальные данные очищены",
        },
        TextKey::ToastPhotoAddedOne => match lang {
            Lang::Tr => "1 fotoğraf eklendi",
            Lang::En => "1 photo attached",
            Lang::Ru => "Прикреплено 1 фото",
        },
        TextKey::ToastClipboardPasted => match lang {
            Lang::Tr => "Panodan fotoğraf yapıştırıldı",
            Lang::En => "Photo pasted from clipboard",
            Lang::Ru => "Фото вставлено из буфера обмена",
        },
        TextKey::ToastClipboardEmpty => match lang {
            Lang::Tr => "Panoda görsel bulunamadı",
            Lang::En => "No image found in clipboard",
            Lang::Ru => "В буфере обмена нет изображения",
        },
        TextKey::ToastSavedToDisk => match lang {
            Lang::Tr => "Görsel diske kaydedildi",
            Lang::En => "Image saved to disk",
            Lang::Ru => "Изображение сохранено на диск",
        },
        TextKey::ToastImageCopied => match lang {
            Lang::Tr => "Görsel panoya kopyalandı",
            Lang::En => "Image copied to clipboard",
            Lang::Ru => "Изображение скопировано в буфер",
        },
        TextKey::ToastClipboardError => match lang {
            Lang::Tr => "Sistem panosuna erişilemedi",
            Lang::En => "Could not access system clipboard",
            Lang::Ru => "Нет доступа к системному буферу обмена",
        },
        TextKey::ToastImageConvertError => match lang {
            Lang::Tr => "Görsel pano için dönüştürülemedi",
            Lang::En => "Could not convert image for clipboard",
            Lang::Ru => "Не удалось подготовить изображение для буфера",
        },
        TextKey::ToastResponseCopied => match lang {
            Lang::Tr => "Yanıt panoya kopyalandı",
            Lang::En => "Response copied to clipboard",
            Lang::Ru => "Ответ скопирован в буфер обмена",
        },
        TextKey::ToastCodeCopied => match lang {
            Lang::Tr => "Kod panoya kopyalandı",
            Lang::En => "Code copied to clipboard",
            Lang::Ru => "Код скопирован в буфер обмена",
        },
        TextKey::ToastSyncingAll => match lang {
            Lang::Tr => "Sohbet geçmişi, profil ve modeller eşitleniyor…",
            Lang::En => "Syncing chat history, profile, and models…",
            Lang::Ru => "Синхронизация истории, профиля и моделей…",
        },
        TextKey::ToastRefreshingSession => match lang {
            Lang::Tr => "Oturum ve sohbet geçmişi yenileniyor…",
            Lang::En => "Refreshing session and chat history…",
            Lang::Ru => "Обновление сессии и истории чатов…",
        },
        TextKey::ToastUnsafeLinkBlocked => match lang {
            Lang::Tr => "Güvenlik nedeniyle güvensiz bağlantı şeması engellendi",
            Lang::En => "Blocked unsafe link scheme for security",
            Lang::Ru => "Небезопасная схема ссылки заблокирована",
        },
        TextKey::ToastAutostartEnabled => match lang {
            Lang::Tr => "Windows otomatik başlatma etkinleştirildi",
            Lang::En => "Windows autostart enabled",
            Lang::Ru => "Автозапуск с Windows включён",
        },
        TextKey::ToastAutostartDisabled => match lang {
            Lang::Tr => "Windows otomatik başlatma kapatıldı",
            Lang::En => "Windows autostart disabled",
            Lang::Ru => "Автозапуск с Windows отключён",
        },
        TextKey::ToastZeroDiskEnabled => match lang {
            Lang::Tr => "Sıfır Disk İzi Modu açıldı — yerel sohbet geçmişi silindi",
            Lang::En => "Zero-Disk-Trace Mode enabled — local history deleted",
            Lang::Ru => "Режим нулевого следа включён — локальная история удалена",
        },
        TextKey::ToastZeroDiskDisabled => match lang {
            Lang::Tr => "DPAPI şifreli yerel sohbet önbelleği etkinleştirildi",
            Lang::En => "DPAPI-encrypted local chat cache enabled",
            Lang::Ru => "Локальный кэш чатов с шифрованием DPAPI включён",
        },
        TextKey::ToastCaptureEnabled => match lang {
            Lang::Tr => "Ekran görüntüsü ve kayıt koruması etkinleştirildi",
            Lang::En => "Screenshot & capture protection enabled",
            Lang::Ru => "Защита от снимков и записи экрана включена",
        },
        TextKey::ToastCaptureFailed => match lang {
            Lang::Tr => "Koruma pencereye uygulanamadı (Windows 10 2004+ gerekir)",
            Lang::En => "Could not apply capture protection (requires Windows 10 2004+)",
            Lang::Ru => "Не удалось включить защиту захвата (требуется Windows 10 2004+)",
        },
        TextKey::ToastCaptureDisabled => match lang {
            Lang::Tr => "Ekran görüntüsü koruması kapatıldı",
            Lang::En => "Screenshot protection disabled",
            Lang::Ru => "Защита от снимков экрана отключена",
        },
        TextKey::FileDialogAttachTitle => match lang {
            Lang::Tr => "Gemini'a Fotoğraf Ekle",
            Lang::En => "Attach Photos to Gemini",
            Lang::Ru => "Прикрепить фото для Gemini",
        },
        TextKey::FileDialogImagesFilter => match lang {
            Lang::Tr => "Görseller",
            Lang::En => "Images",
            Lang::Ru => "Изображения",
        },
        TextKey::FileDialogSaveTitle => match lang {
            Lang::Tr => "Görseli Kaydet",
            Lang::En => "Save Image",
            Lang::Ru => "Сохранить изображение",
        },
        TextKey::PromptAuthRequiredMsg => match lang {
            Lang::Tr => "Devam etmek için açılan izole WebView2 penceresinden Google hesabınızla oturum açın ve mesajınızı tekrar gönderin.",
            Lang::En => "Sign in with your Google account in the isolated WebView2 window and send your message again.",
            Lang::Ru => "Войдите в аккаунт Google в открывшемся изолированном окне WebView2 и отправьте сообщение снова.",
        },
        TextKey::HistoryTimeoutError => match lang {
            Lang::Tr => "Sohbet geçmişi zaman aşımına uğradı. Tekrar deneyebilirsiniz.",
            Lang::En => "Chat history timed out. You can try again.",
            Lang::Ru => "Превышено время ожидания загрузки истории чата. Попробуйте снова.",
        },
    }
}

// =============================================================================
// Dinamik Yer Tutuculu Biçimlendirme Yardımcıları
// =============================================================================

/// Global kısayol çakışmasında (özellikle Win32 `ERROR_HOTKEY_ALREADY_REGISTERED` / 1409)
/// tüm bildirim kanallarında gösterilen standart yerelleştirilmiş uyarı metni.
pub fn hotkey_conflict_message(lang: Lang, hotkey: &str) -> String {
    match lang {
        Lang::Tr => format!(
            "Başka bir program şu an {hotkey} kısayolunu kullanıyor. Ayarlar'dan farklı bir kısayol seçebilirsiniz."
        ),
        Lang::En => format!(
            "Another program is currently using {hotkey}. You can choose a different shortcut in Settings."
        ),
        Lang::Ru => format!(
            "Другая программа сейчас использует {hotkey}. Вы можете выбрать другое сочетание в настройках."
        ),
    }
}

/// Windows çekirdeği tarafından rezerve edilen kısayollar (`Alt+Tab`, `Alt+F4`, `Ctrl+Alt+Del`,
/// `Win+L` vb.) seçilmeye çalışıldığında gösterilen uyarı metni.
pub fn hotkey_reserved_message(lang: Lang, hotkey: &str) -> String {
    match lang {
        Lang::Tr => format!(
            "{hotkey} kısayolu Windows tarafından rezerve edilmiştir ve kullanılamaz. Lütfen farklı bir kısayol seçin."
        ),
        Lang::En => format!(
            "{hotkey} is reserved by Windows and cannot be used. Please choose a different shortcut."
        ),
        Lang::Ru => format!(
            "Сочетание {hotkey} зарезервировано системой Windows и не может быть использовано. Выберите другое сочетание."
        ),
    }
}

pub fn hotkey_active_status(lang: Lang, hotkey: &str) -> String {
    match lang {
        Lang::Tr => format!("Etkin kısayol: {hotkey}"),
        Lang::En => format!("Active shortcut: {hotkey}"),
        Lang::Ru => format!("Активное сочетание: {hotkey}"),
    }
}

pub fn fmt_photos_added(lang: Lang, count: usize) -> String {
    if count == 1 {
        return t(lang, TextKey::ToastPhotoAddedOne).to_owned();
    }
    match lang {
        Lang::Tr => format!("{count} fotoğraf eklendi"),
        Lang::En => format!("{count} photos attached"),
        Lang::Ru => format!("Прикреплено фото: {count}"),
    }
}

pub fn fmt_drop_photos(lang: Lang, count: usize) -> String {
    if count <= 1 {
        return t(lang, TextKey::DropSinglePhoto).to_owned();
    }
    match lang {
        Lang::Tr => format!("{count} fotoğrafı eklemek için bırakın"),
        Lang::En => format!("Drop to attach {count} photos"),
        Lang::Ru => format!("Отпустите, чтобы прикрепить фото ({count})"),
    }
}

pub fn fmt_photos_ready(lang: Lang, ready: usize, total: usize, failed: usize) -> String {
    if failed > 0 {
        match lang {
            Lang::Tr => format!("{ready}/{total} hazır · {failed} hatalı"),
            Lang::En => format!("{ready}/{total} ready · {failed} failed"),
            Lang::Ru => format!("Готово {ready}/{total} · ошибок: {failed}"),
        }
    } else {
        match lang {
            Lang::Tr => format!("{ready}/{total} fotoğraf hazır"),
            Lang::En => format!("{ready}/{total} photos ready"),
            Lang::Ru => format!("Готово фото: {ready}/{total}"),
        }
    }
}

pub fn fmt_thinking_seconds(lang: Lang, secs: f32) -> String {
    match lang {
        Lang::Tr => format!("Düşünüyor… {secs:.1} sn"),
        Lang::En => format!("Thinking… {secs:.1} s"),
        Lang::Ru => format!("Думает… {secs:.1} с"),
    }
}

pub fn fmt_tokens_per_sec(lang: Lang, tps: f32) -> String {
    match lang {
        Lang::Tr => format!("{tps:.0} tok/sn"),
        Lang::En => format!("{tps:.0} tok/s"),
        Lang::Ru => format!("{tps:.0} ток/с"),
    }
}

pub fn fmt_image_failed_attempts(lang: Lang, attempts: u8) -> String {
    match lang {
        Lang::Tr => format!("Görsel yüklenemedi ({attempts} deneme)"),
        Lang::En => format!("Image failed to load ({attempts} attempts)"),
        Lang::Ru => format!("Не удалось загрузить изображение (попыток: {attempts})"),
    }
}

pub fn fmt_image_ref_label(lang: Lang, alt: &str) -> String {
    match lang {
        Lang::Tr => format!("Görsel: {alt}"),
        Lang::En => format!("Image: {alt}"),
        Lang::Ru => format!("Изображение: {alt}"),
    }
}

pub fn fmt_error_tooltip(lang: Lang, reason: &str) -> String {
    match lang {
        Lang::Tr => format!("Hata: {reason}"),
        Lang::En => format!("Error: {reason}"),
        Lang::Ru => format!("Ошибка: {reason}"),
    }
}

pub fn fmt_plan_badge(lang: Lang, plan_label: &str) -> String {
    match lang {
        Lang::Tr => format!("Plan: {plan_label}"),
        Lang::En => format!("Plan: {plan_label}"),
        Lang::Ru => format!("Тариф: {plan_label}"),
    }
}

pub fn fmt_font_scale(lang: Lang, scale: f32) -> String {
    let pct = scale * 100.0;
    match lang {
        Lang::Tr => format!("Yazı boyutu ölçeği (%{pct:.0})"),
        Lang::En => format!("Font size scale ({pct:.0}%)"),
        Lang::Ru => format!("Масштаб шрифта ({pct:.0}%)"),
    }
}

pub fn fmt_location_line(lang: Lang, scrubbed_path: &str) -> String {
    match lang {
        Lang::Tr => format!("Konum: {scrubbed_path}"),
        Lang::En => format!("Location: {scrubbed_path}"),
        Lang::Ru => format!("Расположение: {scrubbed_path}"),
    }
}

pub fn fmt_cache_history_summary(lang: Lang, cache_size: &str, history_mode: &str) -> String {
    match lang {
        Lang::Tr => format!("Yerel medya önbelleği: {cache_size} · Geçmiş: {history_mode}"),
        Lang::En => format!("Local media cache: {cache_size} · History: {history_mode}"),
        Lang::Ru => format!("Локальный кэш медиа: {cache_size} · История: {history_mode}"),
    }
}

pub fn fmt_app_security_summary(
    lang: Lang,
    version: &str,
    gpu_label: &str,
    cookie_count: usize,
) -> String {
    match lang {
        Lang::Tr => format!(
            "gemini-desktop v{version} · {gpu_label} · RAM çerez kasası: {cookie_count} · DPAPI + HTTPS/TLS 1.2+ aktif"
        ),
        Lang::En => format!(
            "gemini-desktop v{version} · {gpu_label} · RAM cookie vault: {cookie_count} · DPAPI + HTTPS/TLS 1.2+ active"
        ),
        Lang::Ru => format!(
            "gemini-desktop v{version} · {gpu_label} · Хранилище cookie в ОЗУ: {cookie_count} · DPAPI + HTTPS/TLS 1.2+"
        ),
    }
}

pub fn fmt_webview_offline(lang: Lang, err: &str) -> String {
    match lang {
        Lang::Tr => format!("WebView2 çevrimdışı: {err}"),
        Lang::En => format!("WebView2 offline: {err}"),
        Lang::Ru => format!("WebView2 недоступен: {err}"),
    }
}

pub fn fmt_webview_unavailable_prompt(lang: Lang, reason: &str) -> String {
    match lang {
        Lang::Tr => format!(
            "WebView2 arka ucu şu anda kullanılamıyor ({reason}). Sisteminizde Microsoft Edge WebView2 Runtime kurulu olduğundan emin olun."
        ),
        Lang::En => format!(
            "WebView2 backend is currently unavailable ({reason}). Make sure Microsoft Edge WebView2 Runtime is installed."
        ),
        Lang::Ru => format!(
            "Движок WebView2 сейчас недоступен ({reason}). Убедитесь, что в системе установлен Microsoft Edge WebView2 Runtime."
        ),
    }
}

pub fn fmt_model_selected(lang: Lang, model: &str) -> String {
    match lang {
        Lang::Tr => format!("Model seçildi: {model}"),
        Lang::En => format!("Model selected: {model}"),
        Lang::Ru => format!("Выбрана модель: {model}"),
    }
}

pub fn fmt_thinking_level_selected(lang: Lang, level: &str) -> String {
    match lang {
        Lang::Tr => format!("Düşünme düzeyi doğrulandı: {level}"),
        Lang::En => format!("Thinking level verified: {level}"),
        Lang::Ru => format!("Уровень размышления подтверждён: {level}"),
    }
}

pub fn fmt_model_switch_failed(lang: Lang, requested: &str, actual: &str) -> String {
    if actual.trim().is_empty() {
        match lang {
            Lang::Tr => format!("Model '{requested}' seçilemedi. Lütfen tekrar deneyin."),
            Lang::En => format!("Could not switch to '{requested}'. Please try again."),
            Lang::Ru => format!("Не удалось переключиться на «{requested}». Попробуйте снова."),
        }
    } else {
        match lang {
            Lang::Tr => format!(
                "Model '{requested}' seçilemedi — aktif model hâlâ '{actual}'."
            ),
            Lang::En => format!(
                "Could not switch to '{requested}' — active model is still '{actual}'."
            ),
            Lang::Ru => format!(
                "Не удалось выбрать «{requested}» — активная модель по-прежнему «{actual}»."
            ),
        }
    }
}

pub fn fmt_thinking_switch_failed(
    lang: Lang,
    requested: &str,
    actual: Option<&str>,
) -> String {
    match actual {
        Some(real) => match lang {
            Lang::Tr => format!(
                "Düşünme düzeyi '{requested}' uygulanamadı — gerçek düzey: '{real}'."
            ),
            Lang::En => format!(
                "Could not apply thinking level '{requested}' — active level is '{real}'."
            ),
            Lang::Ru => format!(
                "Не удалось применить уровень «{requested}» — текущий уровень: «{real}»."
            ),
        },
        None => match lang {
            Lang::Tr => format!(
                "Düşünme düzeyi '{requested}' bu modelde uygulanamadı. Tekrar deneyebilirsiniz."
            ),
            Lang::En => format!(
                "Thinking level '{requested}' could not be applied for this model."
            ),
            Lang::Ru => format!(
                "Уровень размышления «{requested}» недоступен для текущей модели."
            ),
        },
    }
}

pub fn fmt_save_error(lang: Lang, err: &str) -> String {
    match lang {
        Lang::Tr => format!("Kaydetme hatası: {err}"),
        Lang::En => format!("Save error: {err}"),
        Lang::Ru => format!("Ошибка сохранения: {err}"),
    }
}

pub fn fmt_folder_open_error(lang: Lang, err: &str) -> String {
    match lang {
        Lang::Tr => format!("Klasör açılamadı: {err}"),
        Lang::En => format!("Could not open folder: {err}"),
        Lang::Ru => format!("Не удалось открыть папку: {err}"),
    }
}

pub fn fmt_cache_cleared(lang: Lang, freed: &str) -> String {
    match lang {
        Lang::Tr => format!("{freed} önbellek temizlendi"),
        Lang::En => format!("Cleared {freed} of cache"),
        Lang::Ru => format!("Очищено кэша: {freed}"),
    }
}

pub fn fmt_clear_error(lang: Lang, err: &str) -> String {
    match lang {
        Lang::Tr => format!("Temizleme hatası: {err}"),
        Lang::En => format!("Clear error: {err}"),
        Lang::Ru => format!("Ошибка очистки: {err}"),
    }
}

pub fn fmt_purge_all_success(lang: Lang, freed: &str) -> String {
    match lang {
        Lang::Tr => format!("Tüm yerel veriler ve {freed} önbellek kalıcı olarak silindi"),
        Lang::En => format!("All local data and {freed} of cache permanently deleted"),
        Lang::Ru => format!("Все локальные данные и {freed} кэша навсегда удалены"),
    }
}

pub fn fmt_zoom_pct(lang: Lang, zoom: f32) -> String {
    let pct = zoom * 100.0;
    match lang {
        Lang::Tr => format!("%{pct:.0}"),
        Lang::En | Lang::Ru => format!("{pct:.0}%"),
    }
}

pub fn fmt_update_available(lang: Lang, version_tag: &str) -> String {
    match lang {
        Lang::Tr => format!("Yeni sürüm mevcut: {version_tag}"),
        Lang::En => format!("New version available: {version_tag}"),
        Lang::Ru => format!("Доступна новая версия: {version_tag}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_i18n_keys_are_populated_in_tr_en_and_ru() {
        for &lang in &[Lang::Tr, Lang::En, Lang::Ru] {
            for &key in ALL_KEYS {
                let text = t(lang, key);
                assert!(
                    !text.trim().is_empty(),
                    "Eksik çeviri: lang={lang:?}, key={key:?}"
                );
                assert!(
                    !text.contains("{HOTKEY}"),
                    "Çözülmemiş yer tutucu tespit edildi: lang={lang:?}, key={key:?}"
                );
            }
        }
    }

    #[test]
    fn windows_langid_maps_tr_ru_and_fallback_en() {
        assert_eq!(lang_from_windows_langid(0x041F), Lang::Tr); // tr-TR
        assert_eq!(lang_from_windows_langid(0x0419), Lang::Ru); // ru-RU
        assert_eq!(lang_from_windows_langid(0x0409), Lang::En); // en-US
        assert_eq!(lang_from_windows_langid(0x0809), Lang::En); // en-GB
        assert_eq!(lang_from_windows_langid(0x0407), Lang::En); // de-DE -> fallback En
        assert_eq!(lang_from_windows_langid(0x0411), Lang::En); // ja-JP -> fallback En
    }

    #[test]
    fn hotkey_conflict_and_reserved_messages_match_spec_for_all_languages() {
        assert_eq!(
            hotkey_conflict_message(Lang::Tr, "Alt+Space"),
            "Başka bir program şu an Alt+Space kısayolunu kullanıyor. Ayarlar'dan farklı bir kısayol seçebilirsiniz."
        );
        assert_eq!(
            hotkey_conflict_message(Lang::En, "Alt+Space"),
            "Another program is currently using Alt+Space. You can choose a different shortcut in Settings."
        );
        assert_eq!(
            hotkey_conflict_message(Lang::Ru, "Alt+Space"),
            "Другая программа сейчас использует Alt+Space. Вы можете выбрать другое сочетание в настройках."
        );

        for &lang in &[Lang::Tr, Lang::En, Lang::Ru] {
            let reserved = hotkey_reserved_message(lang, "Alt+Tab");
            assert!(reserved.contains("Alt+Tab"));
            assert!(reserved.contains("Windows"));
        }
    }
}
