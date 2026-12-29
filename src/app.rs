//! Ana `eframe::App` durum makinesi, Windows sistem tepsisi arka plan çalışması,
//! gerçek SVG logo yönetimi, canlı WebView2 senkronizasyonu, modern sekmeli Ayarlar
//! penceresi ve sıkı boşta-uyku (0 FPS) yöneticisi.

use crate::backend::media_loader::{decode_data_uri, encode_rgba_to_png, MediaEvent, MediaLoader};
use crate::backend::session::{
    is_valid_model_label, sanitize_live_models, AppDirectories, AppSettings, ChatColumnWidth,
    CookieVault, LiveModelOption, StreamRevealSpeed, SubscriptionTier, ThinkingLevel, UserProfile,
};
use crate::backend::updater::{spawn_cold_start_update_check, UpdateAvailable};
use crate::backend::webview_bridge::{
    BridgeCommand, BridgeEvent, BridgeStatus, UploadAttachmentPayload, WebViewBridge,
};
use crate::state::attachment::{
    format_bytes, AttachmentId, AttachmentItem, AttachmentRegistry, AttachmentSource,
    MAX_INACTIVE_READY_TEXTURES, MAX_INACTIVE_TEXTURE_BYTES,
};
use crate::state::chat_state::ChatState;
use crate::ui::chat_view::{render_chat_view, render_lightbox, ChatViewAction, LightboxState};
use crate::ui::composer::{
    render_composer, render_composer_popovers, render_drag_drop_overlay, ComposerAction,
    ComposerUiState, ModelsUiStatus,
};
use crate::ui::luma_veil::{
    init_gpu_pipeline, inspect_gpu_backend, GpuBackendInfo, LumaVeilController, LumaVeilMode,
    WelcomeGlowController,
};
use crate::ui::markdown::{MarkdownAction, MarkdownRenderCache};
use crate::ui::sidebar::{render_sidebar, SidebarAction, SidebarUiState};
use crate::ui::theme::{
    apply_theme, configure_fonts, icon_circle_button, load_gemini_logo_texture,
    make_circular_avatar, paint_gemini_logo, paint_icon, rasterize_gemini_svg, Md3Colors,
    Md3Typography, TextRole, ThemeMode, UiIcon,
};
use crate::utils::i18n::{
    fmt_app_security_summary, fmt_cache_cleared, fmt_cache_history_summary, fmt_clear_error,
    fmt_folder_open_error, fmt_font_scale, fmt_location_line, fmt_model_selected,
    fmt_model_switch_failed, fmt_photos_added, fmt_plan_badge, fmt_purge_all_success,
    fmt_save_error, fmt_thinking_level_selected, fmt_thinking_switch_failed, fmt_update_available,
    fmt_webview_offline, fmt_webview_unavailable_prompt, hotkey_active_status,
    hotkey_conflict_message, hotkey_reserved_message, t, Lang, LanguagePreference, TextKey,
};
use crate::utils::perf::{
    BubbleSpringField, ChatTransitionChoreography, DeceleratingAutoScroll, FrameActivity,
    FrameGovernor, HeaderTitleTransition, PendingViewSwitch, RepaintMode, SpringValue,
    WelcomeToChatTransition, AUTO_SCROLL_STAGE_DELAY_SECS,
};
use crate::utils::privacy::{is_safe_external_url, sanitize_filename, scrub};
use crate::utils::tray::{
    is_main_window_hidden_or_minimized, is_main_window_visible_and_focused,
    is_windows_autostart_enabled, open_folder_in_explorer, restore_and_focus_main_window,
    set_main_window_capture_protection, set_windows_autostart, GlobalHotkey,
    HotkeyRegistrationStatus, HotkeyValidationError, SystemTrayHandle, TrayAction, TrayMenuLabels,
    WindowIconGuard,
};
use base64::Engine;
use crossbeam_channel::{unbounded, Receiver, Sender, TryRecvError};
use egui::{
    pos2, Align, Align2, Color32, CornerRadius, CursorIcon, Frame, Key, Layout, Margin, Modifiers,
    Order, Pos2, Rect, ScrollArea, Sense, Stroke, TextureHandle, TextureOptions, Ui, Vec2,
    ViewportCommand,
};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
enum SettingsTab {
    #[default]
    Account,
    Appearance,
    System,
    DataAndPerf,
}

impl SettingsTab {
    fn label(self, lang: Lang) -> &'static str {
        match self {
            Self::Account => t(lang, TextKey::TabAccount),
            Self::Appearance => t(lang, TextKey::TabAppearance),
            Self::System => t(lang, TextKey::TabSystem),
            Self::DataAndPerf => t(lang, TextKey::TabPrivacyData),
        }
    }

    fn icon(self) -> UiIcon {
        match self {
            Self::Account => UiIcon::UserCircle,
            Self::Appearance => UiIcon::ThemeSunMoon,
            Self::System => UiIcon::SettingsGear,
            Self::DataAndPerf => UiIcon::ClipboardImage,
        }
    }
}

enum ModelsSyncState {
    Idle,
    Syncing(Instant),
    Ready,
    Failed(String),
}

struct ToastMessage {
    text: String,
    is_error: bool,
    expires_at: Instant,
}

enum BackgroundUiResult {
    PickedFiles(Vec<PathBuf>),
    ClipboardImage { bytes: Vec<u8>, dimensions: [u32; 2] },
    ClipboardEmpty,
    SavedFile(Result<PathBuf, String>),
}

pub struct GeminiDesktopApp {
    dirs: AppDirectories,
    settings: AppSettings,
    lang: Lang,
    colors: Md3Colors,
    typo: Md3Typography,
    theme_dirty: bool,

    // Resmi SVG dokusu, Win32 WM_SETICON görev çubuğu ikonu, sistem tepsisi & global kısayol
    gemini_logo: Option<TextureHandle>,
    window_icon_guard: WindowIconGuard,
    icon_64_rgba: Vec<u8>,
    icon_32_rgba: Vec<u8>,
    tray: SystemTrayHandle,
    allow_real_exit: bool,
    hotkey_status: HotkeyRegistrationStatus,
    hotkey_banner_dismissed: bool,
    recording_hotkey: bool,
    reserved_hotkey_warning: Option<String>,

    // Asenkron çalışma zamanı, çerez kasası, WebView2 köprüsü ve medya motoru
    rt: tokio::runtime::Runtime,
    cookie_vault: CookieVault,
    bridge: WebViewBridge,
    bridge_status: BridgeStatus,
    auth_window_visible: bool,
    synced_cookie_count: usize,
    last_chat_nav_at: Option<Instant>,
    pending_auth_loss: Option<(Instant, bool)>,
    media_loader: MediaLoader,

    // Canlı kullanıcı profili & teyitli dinamik model / düşünme düzeyi durumu
    user_profile: Option<UserProfile>,
    avatar_attachment_id: Option<AttachmentId>,
    avatar_url_loaded: Option<String>,
    avatar_texture: Option<TextureHandle>,
    live_models: Vec<LiveModelOption>,
    active_model_name: String,
    models_sync_state: ModelsSyncState,
    thinking_level_available: bool,
    next_control_request_id: u64,
    pending_model_switch: Option<(u64, String, Instant)>,
    pending_thinking_switch: Option<(u64, ThinkingLevel, Instant)>,

    // Sohbet & arayüz durumları
    chat: ChatState,
    attachments: AttachmentRegistry,
    md_cache: MarkdownRenderCache,
    lightbox: Option<LightboxState>,
    sidebar_ui: SidebarUiState,
    composer_ui: ComposerUiState,

    // Sabit açık LumaVeil GPU shader, dithered mavi karşılama arka planı, Apple geçişi ve 0 FPS idle yöneticisi
    has_wgpu_pipeline: bool,
    gpu_info: GpuBackendInfo,
    luma_veil: LumaVeilController,
    welcome_glow: WelcomeGlowController,
    welcome_composer_center_y: f32,
    last_welcome_composer_top_y: f32,
    last_welcome_composer_height: f32,
    last_welcome_heading_center_y: f32,
    welcome_to_chat: WelcomeToChatTransition,
    choreography: ChatTransitionChoreography,
    auto_scroll: DeceleratingAutoScroll,
    bubble_springs: BubbleSpringField,
    header_title: HeaderTitleTransition,
    sidebar_spring: SpringValue,
    composer_focused: bool,
    composer_hovered: bool,
    composer_last_typed_at: Option<Instant>,
    frame_governor: FrameGovernor,

    // Modern sekmeli Ayarlar modalı, gizlilik koruması, cold-start güncelleme & bildirimler
    show_settings: bool,
    settings_tab: SettingsTab,
    capture_protection_applied: bool,
    confirm_purge_data: bool,
    cached_media_bytes: u64,
    toast: Option<ToastMessage>,
    update_rx: Option<Receiver<UpdateAvailable>>,
    available_update: Option<UpdateAvailable>,
    bg_tx: Sender<BackgroundUiResult>,
    bg_rx: Receiver<BackgroundUiResult>,
}

impl GeminiDesktopApp {
    pub fn new(cc: &eframe::CreationContext<'_>, dirs: AppDirectories) -> Self {
        configure_fonts(&cc.egui_ctx);

        let mut settings = AppSettings::load(&dirs.config_file);
        settings.launch_at_startup = is_windows_autostart_enabled();
        let lang = settings.language.resolve();

        let (colors, typo) = apply_theme(
            &cc.egui_ctx,
            settings.theme,
            settings.font_scale,
            settings.high_contrast,
        );
        let has_wgpu_pipeline = init_gpu_pipeline(cc.wgpu_render_state.as_ref());
        let gpu_info = inspect_gpu_backend(cc.wgpu_render_state.as_ref());
        tracing::info!(
            "GPU çizim motoru: {} (donanım hızlandırma: {})",
            gpu_info.summary(),
            gpu_info.hardware_accelerated
        );

        // Resmi SVG'den 4x supersampled pürüzsüz UI logosu + 64×64 / 32×32 Win32 pencere ve tepsi ikonları
        let gemini_logo = load_gemini_logo_texture(&cc.egui_ctx);
        let icon_64_rgba = match rasterize_gemini_svg(64) {
            Some((_, unpremul)) => unpremul,
            None => vec![0u8; 64 * 64 * 4],
        };
        let icon_32_rgba = match rasterize_gemini_svg(32) {
            Some((_, unpremul)) => unpremul,
            None => vec![0u8; 32 * 32 * 4],
        };
        let tray = SystemTrayHandle::start(
            icon_64_rgba.clone(),
            64,
            64,
            TrayMenuLabels::for_lang(lang),
            settings.global_hotkey_enabled,
            settings.global_hotkey.clone(),
            cc.egui_ctx.clone(),
        );

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("gemini-io")
            .enable_all()
            .build()
            .expect("tokio çalışma zamanı başlatılamadı");

        let cookie_vault = CookieVault::new();
        let bridge = WebViewBridge::start(
            dirs.webview2_profile.clone(),
            cookie_vault.clone(),
            cc.egui_ctx.clone(),
        );

        let media_loader = MediaLoader::new(
            rt.handle().clone(),
            cookie_vault.clone(),
            bridge.command_sender(),
            dirs.media_cache.clone(),
            cc.egui_ctx.clone(),
            settings.auto_native_media_fallback,
        );

        let mut chat = ChatState::new();
        chat.load_local_history(
            &dirs.history_file,
            &dirs.legacy_plaintext_history_file,
            !settings.disable_local_history_cache,
        );

        let initial_sidebar = if settings.sidebar_open {
            settings.sidebar_width
        } else {
            0.0
        };
        let mut sidebar_spring = SpringValue::new(initial_sidebar, 290.0, 32.0);
        sidebar_spring.epsilon = 0.25;
        sidebar_spring.snap(initial_sidebar);

        let active_model_name = settings.selected_model_name.clone();
        let cached_media_bytes = dirs.media_cache_bytes();
        // Yalnızca ilk açılışta (cold start) tek seferlik sessiz GitHub sürüm kontrolü
        let update_rx = spawn_cold_start_update_check(rt.handle(), cc.egui_ctx.clone());
        let (bg_tx, bg_rx) = unbounded();

        Self {
            dirs,
            settings,
            lang,
            colors,
            typo,
            theme_dirty: false,
            gemini_logo,
            window_icon_guard: WindowIconGuard::new(),
            icon_64_rgba,
            icon_32_rgba,
            tray,
            allow_real_exit: false,
            hotkey_status: HotkeyRegistrationStatus::Disabled,
            hotkey_banner_dismissed: false,
            recording_hotkey: false,
            reserved_hotkey_warning: None,
            rt,
            cookie_vault,
            bridge,
            bridge_status: BridgeStatus::Starting,
            auth_window_visible: false,
            synced_cookie_count: 0,
            last_chat_nav_at: None,
            pending_auth_loss: None,
            media_loader,
            user_profile: None,
            avatar_attachment_id: None,
            avatar_url_loaded: None,
            avatar_texture: None,
            live_models: Vec::new(),
            active_model_name,
            models_sync_state: ModelsSyncState::Idle,
            thinking_level_available: true,
            next_control_request_id: 0,
            pending_model_switch: None,
            pending_thinking_switch: None,
            chat,
            attachments: AttachmentRegistry::new(),
            md_cache: MarkdownRenderCache::default(),
            lightbox: None,
            sidebar_ui: SidebarUiState::default(),
            composer_ui: ComposerUiState::default(),
            has_wgpu_pipeline,
            gpu_info,
            luma_veil: LumaVeilController::new(),
            welcome_glow: WelcomeGlowController::new(),
            welcome_composer_center_y: 0.54,
            last_welcome_composer_top_y: 0.0,
            last_welcome_composer_height: 108.0,
            last_welcome_heading_center_y: 0.0,
            welcome_to_chat: WelcomeToChatTransition::settled(),
            choreography: ChatTransitionChoreography::settled(),
            auto_scroll: DeceleratingAutoScroll::idle(),
            bubble_springs: BubbleSpringField::new(),
            header_title: HeaderTitleTransition::new(),
            sidebar_spring,
            composer_focused: false,
            composer_hovered: false,
            composer_last_typed_at: None,
            frame_governor: FrameGovernor::new(),
            show_settings: false,
            settings_tab: SettingsTab::Account,
            capture_protection_applied: false,
            confirm_purge_data: false,
            cached_media_bytes,
            toast: None,
            update_rx,
            available_update: None,
            bg_tx,
            bg_rx,
        }
    }

    fn show_toast(&mut self, text: impl Into<String>, is_error: bool) {
        self.toast = Some(ToastMessage {
            text: text.into(),
            is_error,
            expires_at: Instant::now() + Duration::from_secs(3),
        });
    }

    fn save_settings(&self) {
        let _ = self.settings.save(&self.dirs.config_file);
    }

    fn save_history(&self) {
        self.chat.save_local_history(
            &self.dirs.history_file,
            &self.dirs.legacy_plaintext_history_file,
            !self.settings.disable_local_history_cache,
        );
    }

    fn capture_window_bounds(&mut self, ctx: &egui::Context) {
        if !self.settings.remember_window_bounds {
            return;
        }
        ctx.input(|i| {
            let vp = i.viewport();
            if let Some(inner) = vp.inner_rect {
                if inner.width() >= 700.0 && inner.height() >= 480.0 {
                    self.settings.window_size = [inner.width(), inner.height()];
                }
            }
            if let Some(outer) = vp.outer_rect {
                self.settings.window_pos = Some([outer.min.x, outer.min.y]);
            }
        });
    }

    /// Hem pencere görünürken hem de sistem tepsisinde gizliyken (`App::logic`) çalışarak
    /// tepsi tıklamalarını ve kapatma (`X`) -> tepsiye küçültme akışını anında yönetir.
    fn process_tray_and_close_policy(&mut self, ctx: &egui::Context) {
        for action in self.tray.drain_actions() {
            match action {
                TrayAction::ShowWindow => {
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                    restore_and_focus_main_window();
                }
                TrayAction::NewChat => {
                    self.request_new_chat();
                    self.show_settings = false;
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                    restore_and_focus_main_window();
                }
                TrayAction::OpenSettings => {
                    self.show_settings = true;
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                    restore_and_focus_main_window();
                }
                TrayAction::QuitCompletely => {
                    self.capture_window_bounds(ctx);
                    self.save_settings();
                    self.allow_real_exit = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                TrayAction::GlobalHotkeyPressed => {
                    if is_main_window_visible_and_focused() && self.settings.global_hotkey_toggle_hide
                    {
                        self.prune_and_restore_textures();
                        self.chat.compact_inactive_conversations(2);
                        if self.settings.minimize_to_tray {
                            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
                        } else {
                            ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                        }
                    } else {
                        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                        ctx.send_viewport_cmd(ViewportCommand::Focus);
                        restore_and_focus_main_window();
                        self.composer_ui.request_focus = true;
                    }
                }
                TrayAction::HotkeyStatusChanged(status) => {
                    let is_conflict = matches!(status, HotkeyRegistrationStatus::Conflict { .. });
                    let is_reserved = matches!(status, HotkeyRegistrationStatus::Reserved(_));
                    if let HotkeyRegistrationStatus::Conflict { ref hotkey, .. } = status {
                        self.hotkey_banner_dismissed = false;
                        self.reserved_hotkey_warning = None;
                        // Pencere tepside gizli veya simge durumundaysa sistem tepsisi balon bildirimi de göster
                        if is_main_window_hidden_or_minimized() {
                            self.tray.show_balloon_notification(
                                t(self.lang, TextKey::HotkeyConflictTitle).to_owned(),
                                hotkey_conflict_message(self.lang, &hotkey.display_label()),
                                true,
                            );
                        }
                    } else if let HotkeyRegistrationStatus::Reserved(ref hotkey) = status {
                        self.hotkey_banner_dismissed = false;
                        self.reserved_hotkey_warning = Some(hotkey.display_label());
                    } else if !is_conflict && !is_reserved {
                        self.reserved_hotkey_warning = None;
                    }
                    self.hotkey_status = status;
                }
            }
        }

        // Pencere kapatma (X) basıldığında: Ayar açıksa kapanmak yerine sistem tepsisine gizle
        if ctx.input(|i| i.viewport().close_requested()) {
            self.capture_window_bounds(ctx);
            self.save_settings();

            if !self.allow_real_exit && self.settings.minimize_to_tray {
                self.prune_and_restore_textures();
                self.chat.compact_inactive_conversations(2);
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            }
        }
    }

    fn toggle_sidebar(&mut self) {
        self.settings.sidebar_open = !self.settings.sidebar_open;
        let target = if self.settings.sidebar_open {
            self.settings.sidebar_width
        } else {
            0.0
        };
        self.sidebar_spring.set_target(target);
        self.save_settings();
    }

    fn enqueue_profile_avatar(&mut self, url: String) {
        if self.avatar_url_loaded.as_deref() == Some(url.as_str()) {
            return;
        }
        self.avatar_url_loaded = Some(url.clone());
        let id = AttachmentId::next();
        self.avatar_attachment_id = Some(id);
        let source = AttachmentSource::RemoteUrl { url };
        self.attachments.insert(AttachmentItem::new(
            id,
            "google-avatar.png",
            source.clone(),
            Some([128, 128]),
            None,
        ));
        self.media_loader.enqueue(id, source);
    }

    fn attach_local_files(&mut self, paths: Vec<PathBuf>) {
        let mut added = 0usize;
        for path in paths {
            if !is_supported_image_path(&path) {
                continue;
            }
            let raw_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "fotograf.png".to_owned());
            let display_name = sanitize_filename(&raw_name, "fotograf.png");
            let id = AttachmentId::next();
            let source = AttachmentSource::LocalFile { path };
            self.attachments.insert(AttachmentItem::new(
                id,
                display_name,
                source.clone(),
                None,
                None,
            ));
            self.chat.composer_attachments.push(id);
            self.media_loader.enqueue(id, source);
            added += 1;
        }
        if added > 0 {
            self.show_toast(fmt_photos_added(self.lang, added), false);
        }
    }

    fn spawn_file_picker(&self, ctx: &egui::Context) {
        let tx = self.bg_tx.clone();
        let ctx = ctx.clone();
        let title = t(self.lang, TextKey::FileDialogAttachTitle).to_owned();
        let filter = t(self.lang, TextKey::FileDialogImagesFilter).to_owned();
        std::thread::spawn(move || {
            let files = rfd::FileDialog::new()
                .set_title(&title)
                .add_filter(
                    &filter,
                    &["png", "jpg", "jpeg", "webp", "gif", "bmp", "ico"],
                )
                .pick_files();
            if let Some(paths) = files {
                let _ = tx.send(BackgroundUiResult::PickedFiles(paths));
                ctx.request_repaint();
            }
        });
    }

    fn spawn_clipboard_image_paste(&self, ctx: &egui::Context, silent_if_empty: bool) {
        let tx = self.bg_tx.clone();
        let ctx = ctx.clone();
        self.rt.spawn_blocking(move || {
            let Ok(mut cb) = arboard::Clipboard::new() else {
                if !silent_if_empty {
                    let _ = tx.send(BackgroundUiResult::ClipboardEmpty);
                    ctx.request_repaint();
                }
                return;
            };
            match cb.get_image() {
                Ok(img) if img.width > 0 && img.height > 0 => {
                    if let Ok(png_bytes) =
                        encode_rgba_to_png(img.width, img.height, img.bytes.as_ref())
                    {
                        let _ = tx.send(BackgroundUiResult::ClipboardImage {
                            bytes: png_bytes,
                            dimensions: [img.width as u32, img.height as u32],
                        });
                        ctx.request_repaint();
                    }
                }
                _ => {
                    if !silent_if_empty {
                        let _ = tx.send(BackgroundUiResult::ClipboardEmpty);
                        ctx.request_repaint();
                    }
                }
            }
        });
    }

    fn spawn_save_attachment(&self, att_id: AttachmentId, ctx: &egui::Context) {
        let Some(item) = self.attachments.get(att_id) else {
            return;
        };
        let Some(bytes) = item.load_encoded_bytes(&self.dirs.media_cache) else {
            return;
        };
        let fallback_name = format!("gemini-gorsel-{}.png", att_id.0);
        let default_name = sanitize_filename(&item.display_name, &fallback_name);
        let tx = self.bg_tx.clone();
        let ctx = ctx.clone();
        let dialog_title = t(self.lang, TextKey::FileDialogSaveTitle).to_owned();

        std::thread::spawn(move || {
            let dest = rfd::FileDialog::new()
                .set_title(&dialog_title)
                .set_file_name(&default_name)
                .save_file();
            if let Some(path) = dest {
                let res = std::fs::write(&path, &bytes)
                    .map(|_| path)
                    .map_err(|e| scrub(&e.to_string()));
                let _ = tx.send(BackgroundUiResult::SavedFile(res));
                ctx.request_repaint();
            }
        });
    }

    fn copy_attachment_image(&mut self, att_id: AttachmentId) {
        let Some(item) = self.attachments.get(att_id) else {
            return;
        };
        let Some(bytes) = item.load_encoded_bytes(&self.dirs.media_cache) else {
            return;
        };
        match image::load_from_memory(&bytes) {
            Ok(dyn_img) => {
                let rgba = dyn_img.to_rgba8();
                let img_data = arboard::ImageData {
                    width: rgba.width() as usize,
                    height: rgba.height() as usize,
                    bytes: std::borrow::Cow::Owned(rgba.into_raw()),
                };
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    if cb.set_image(img_data).is_ok() {
                        self.show_toast(t(self.lang, TextKey::ToastImageCopied), false);
                        return;
                    }
                }
                self.show_toast(t(self.lang, TextKey::ToastClipboardError), true);
            }
            Err(_) => {
                self.show_toast(t(self.lang, TextKey::ToastImageConvertError), true);
            }
        }
    }

    fn copy_text_to_clipboard(&mut self, ctx: &egui::Context, text: String, toast_msg: &str) {
        ctx.copy_text(text.clone());
        if let Ok(mut cb) = arboard::Clipboard::new() {
            let _ = cb.set_text(text);
        }
        self.show_toast(toast_msg, false);
    }

    /// Etkin sohbetteki boşaltılmış görselleri geri yükler ve silinmiş/eski sohbetlerin
    /// kullanılmayan GPU dokularını (LRU: en fazla 4 doku ve 16 MiB tahmini VRAM bütçesi) temizler;
    /// ayrıca disk yedeği bulunan gönderilmiş görsellerin yinelenen RAM baytlarını serbest bırakır.
    fn prune_and_restore_textures(&mut self) {
        let active_ids: Vec<AttachmentId> = self
            .chat
            .active_conversation()
            .messages
            .iter()
            .flat_map(|m| m.attachments.iter().copied())
            .collect();

        for (id, source) in self.attachments.restore_evicted(&active_ids) {
            self.media_loader.enqueue(id, source);
        }

        let composer_ids: std::collections::HashSet<AttachmentId> =
            self.chat.composer_attachments.iter().copied().collect();
        let mut protected = std::collections::HashSet::with_capacity(active_ids.len() + 8);
        for id in &active_ids {
            protected.insert(*id);
            self.attachments.touch(*id);
        }
        for &id in &composer_ids {
            protected.insert(id);
        }
        if let Some(lb) = &self.lightbox {
            for id in &lb.attachments {
                protected.insert(*id);
            }
        }
        if let Some(av_id) = self.avatar_attachment_id {
            protected.insert(av_id);
        }

        let mut referenced = protected.clone();
        for conv in &self.chat.conversations {
            for msg in &conv.messages {
                for id in &msg.attachments {
                    referenced.insert(*id);
                }
            }
        }

        let _ = self.attachments.evict_unused_textures(
            &referenced,
            &protected,
            &composer_ids,
            MAX_INACTIVE_READY_TEXTURES,
            MAX_INACTIVE_TEXTURE_BYTES,
            &self.dirs.media_cache,
        );
    }

    fn attach_incoming_images(&mut self, message_id: &str, images: Vec<(String, String)>) {
        for (alt, url) in images {
            if url.trim().is_empty() {
                continue;
            }
            if let Some(existing_id) = self.attachments.find_by_url(&url) {
                self.chat.attach_image_to_message(message_id, existing_id);
                continue;
            }

            let id = AttachmentId::next();
            let display_name = format!("gemini-gorsel-{}.png", id.0);
            let _ = alt; // Uzun prompt/alt-text metinleri görsel katmanına basılmaz

            let source = if let Some((mime, bytes)) = decode_data_uri(&url) {
                AttachmentSource::DataUri { bytes, mime }
            } else {
                AttachmentSource::RemoteUrl { url }
            };

            self.attachments.insert(AttachmentItem::new(
                id,
                display_name,
                source.clone(),
                None,
                None,
            ));
            self.chat.attach_image_to_message(message_id, id);
            self.media_loader.enqueue(id, source);
        }
    }

    fn is_currently_welcome_view(&self) -> bool {
        let active_conv = self.chat.active_conversation();
        active_conv.messages.is_empty()
            && !active_conv.should_show_history_loading()
            && active_conv.load_error.is_none()
            && active_conv.summary.remote_id.is_none()
    }

    fn request_new_chat(&mut self) {
        self.last_chat_nav_at = Some(Instant::now());
        self.pending_auth_loss = None;
        self.welcome_to_chat.cancel();
        self.auto_scroll.cancel();

        if self.is_currently_welcome_view() {
            self.commit_new_chat();
        } else if let Some(PendingViewSwitch::NewChat) = self
            .choreography
            .begin_exit_to(PendingViewSwitch::NewChat, self.settings.reduce_motion)
        {
            self.commit_new_chat();
        }
    }

    fn commit_new_chat(&mut self) {
        self.welcome_to_chat.cancel();
        self.auto_scroll.cancel();
        self.bubble_springs.clear();
        self.chat.create_new_conversation();
        self.prune_and_restore_textures();
        self.welcome_glow.restart();
        self.choreography
            .begin_simple_fade_in(0.22, self.settings.reduce_motion);
        self.bridge.send(BridgeCommand::NewChat);
    }

    fn request_select_conversation(&mut self, id: String) {
        if self.chat.active_conversation_id == id && !self.choreography.is_exiting() {
            return;
        }
        self.last_chat_nav_at = Some(Instant::now());
        self.pending_auth_loss = None;

        if self.is_currently_welcome_view() {
            // Ana başlangıç ekranından mevcut sohbete tıklayınca WelcomeToChatTransition'ı tetikle:
            // başlık -10px yukarı fade-out, WelcomeGlow yumuşak sönme, composer ortadan alta kayış.
            if self.last_welcome_composer_top_y > 1.0 && !self.settings.reduce_motion {
                self.welcome_to_chat.start(
                    self.last_welcome_composer_top_y,
                    self.last_welcome_heading_center_y,
                    false,
                );
                self.commit_select_conversation(&id, 0.085);
            } else {
                self.commit_select_conversation(&id, 0.0);
            }
        } else {
            // Sohbet A -> Sohbet B: Aşama 1 hızlı (~80 ms) çıkış sonrası hedefe geçip Aşama 2+3 başlat.
            self.welcome_to_chat.cancel();
            self.auto_scroll.cancel();
            if let Some(PendingViewSwitch::Conversation(target_id)) = self
                .choreography
                .begin_exit_to(PendingViewSwitch::Conversation(id), self.settings.reduce_motion)
            {
                self.commit_select_conversation(&target_id, 0.0);
            }
        }
    }

    fn commit_select_conversation(&mut self, id: &str, reveal_lead_delay: f32) {
        if let Some((request_id, remote_id)) = self.chat.begin_select_conversation(id) {
            self.bridge.send(BridgeCommand::SelectConversation {
                request_id,
                remote_id,
                force_navigate: false,
            });
        }
        self.prune_and_restore_textures();

        let (has_messages, title) = {
            let conv = self.chat.active_conversation();
            (!conv.messages.is_empty(), conv.summary.title.clone())
        };
        self.header_title
            .update_title(&title, self.settings.reduce_motion);

        if has_messages {
            // Aşama 2: Kademeli mesaj girişi (staggered reveal)
            self.choreography
                .begin_staggered_reveal(reveal_lead_delay, self.settings.reduce_motion);
            // Aşama 3: Aşama 2 başladıktan ~115 ms sonra frenleyerek yavaşlayan otomatik scroll
            if !self.settings.reduce_motion {
                self.chat.scroll_to_bottom_requested = false;
                self.auto_scroll.arm(
                    reveal_lead_delay + AUTO_SCROLL_STAGE_DELAY_SECS,
                    false,
                );
            } else {
                self.auto_scroll.cancel();
                self.chat.scroll_to_bottom_requested = true;
            }
        } else {
            self.auto_scroll.cancel();
            self.choreography
                .begin_simple_fade_in(0.18, self.settings.reduce_motion);
        }
    }

    fn submit_prompt(&mut self, override_prompt: Option<String>) {
        let prompt = match override_prompt {
            Some(p) => p,
            None => std::mem::take(&mut self.chat.composer_text),
        };
        let trimmed = prompt.trim().to_owned();

        let mut send_ids = Vec::new();
        let mut keep_ids = Vec::new();
        for id in self.chat.composer_attachments.drain(..) {
            if self
                .attachments
                .get(id)
                .map(|a| a.is_ready())
                .unwrap_or(false)
            {
                send_ids.push(id);
            } else {
                keep_ids.push(id);
            }
        }
        self.chat.composer_attachments = keep_ids;

        if trimmed.is_empty() && send_ids.is_empty() {
            return;
        }

        let mut upload_payloads = Vec::with_capacity(send_ids.len());
        for &id in &send_ids {
            if let Some(item) = self.attachments.get(id) {
                if let crate::state::attachment::AttachmentState::Ready { mime_type, .. } =
                    &item.state
                {
                    if let Some(raw_bytes) = item.load_encoded_bytes(&self.dirs.media_cache) {
                        upload_payloads.push(UploadAttachmentPayload {
                            filename: sanitize_filename(&item.display_name, "fotograf.png"),
                            mime_type: mime_type.clone(),
                            base64_data: base64::engine::general_purpose::STANDARD
                                .encode(&raw_bytes),
                        });
                    }
                }
            }
        }

        let started = self.chat.begin_user_turn(trimmed.clone(), send_ids);
        self.auto_scroll.cancel();
        // Yeni kullanıcı mesajı + Gemini yanıt balonu için underdamped ~3–5 px overshoot ve
        // hemen üstteki son görünür balonlara azalan şiddette yukarı yay zincir tepkisi başlat.
        self.bubble_springs
            .reset_for_conversation(&self.chat.active_conversation_id);
        let preceding_refs: Vec<&str> = started
            .preceding_msg_ids
            .iter()
            .map(String::as_str)
            .collect();
        self.bubble_springs.trigger_new_message(
            &started.user_msg_id,
            &preceding_refs,
            self.settings.reduce_motion,
        );
        self.bubble_springs.trigger_new_message(
            &started.assistant_msg_id,
            &[],
            self.settings.reduce_motion,
        );

        if started.is_new_chat {
            let title = self.chat.active_conversation().summary.title.clone();
            self.header_title
                .update_title(&title, self.settings.reduce_motion);
            if self.last_welcome_composer_top_y > 1.0 && !self.settings.reduce_motion {
                self.welcome_to_chat.start(
                    self.last_welcome_composer_top_y,
                    self.last_welcome_heading_center_y,
                    false,
                );
                self.choreography.begin_staggered_reveal(0.075, false);
            } else {
                self.choreography
                    .begin_staggered_reveal(0.0, self.settings.reduce_motion);
            }
        }

        match &self.bridge_status {
            BridgeStatus::Authenticated => {
                self.bridge.send(BridgeCommand::SendPrompt {
                    turn_id: started.turn_id,
                    is_new_chat: started.is_new_chat,
                    expected_remote_id: started.expected_remote_id,
                    prompt: trimmed,
                    attachments: upload_payloads,
                });
            }
            BridgeStatus::AuthRequired => {
                self.bridge.send(BridgeCommand::SetAuthWindowVisible(true));
                self.chat.fail_active_stream(
                    started.turn_id,
                    t(self.lang, TextKey::PromptAuthRequiredMsg).to_owned(),
                );
            }
            BridgeStatus::Starting | BridgeStatus::Connecting => {
                self.bridge.send(BridgeCommand::SendPrompt {
                    turn_id: started.turn_id,
                    is_new_chat: started.is_new_chat,
                    expected_remote_id: started.expected_remote_id,
                    prompt: trimmed,
                    attachments: upload_payloads,
                });
            }
            BridgeStatus::Unavailable(reason) => {
                self.chat.fail_active_stream(
                    started.turn_id,
                    fmt_webview_unavailable_prompt(self.lang, reason),
                );
            }
        }
    }

    fn drain_all_background_events(&mut self, ctx: &egui::Context) {
        for evt in self.bridge.drain_events() {
            match evt {
                BridgeEvent::AuthRedirectRequired => {
                    self.pending_auth_loss = None;
                    let prev = std::mem::replace(
                        &mut self.bridge_status,
                        BridgeStatus::AuthRequired,
                    );
                    if prev != BridgeStatus::AuthRequired {
                        self.models_sync_state = ModelsSyncState::Idle;
                        self.show_toast(t(self.lang, TextKey::ToastAuthRequired), false);
                    }
                }
                BridgeEvent::StatusChanged(status) => {
                    if matches!(status, BridgeStatus::Authenticated) {
                        self.pending_auth_loss = None;
                    }
                    // Oturum zaten doğrulanmışken sohbet değiştirme / SPA yüklemesi sırasında
                    // gelebilecek yumuşak `AuthRequired` bildirimini anında gösterme; 2.8 sn doğrula.
                    if matches!(status, BridgeStatus::AuthRequired)
                        && matches!(self.bridge_status, BridgeStatus::Authenticated)
                    {
                        let in_chat_transition = self.chat.active_load.is_some()
                            || self
                                .last_chat_nav_at
                                .map(|t| {
                                    t.elapsed()
                                        < crate::backend::webview_bridge::AUTH_LOSS_CONFIRM_DURATION
                                })
                                .unwrap_or(false);
                        if in_chat_transition {
                            self.pending_auth_loss
                                .get_or_insert((Instant::now(), false));
                            continue;
                        }
                    }

                    let prev = std::mem::replace(&mut self.bridge_status, status.clone());
                    if prev != status {
                        match &status {
                            BridgeStatus::Authenticated => {
                                self.models_sync_state = ModelsSyncState::Syncing(Instant::now());
                                self.chat.reset_pagination_state();
                                self.bridge.send(BridgeCommand::SyncAll);
                                self.bridge.send(BridgeCommand::RefreshModels);
                            }
                            BridgeStatus::AuthRequired => {
                                self.pending_auth_loss = None;
                                self.models_sync_state = ModelsSyncState::Idle;
                                self.show_toast(t(self.lang, TextKey::ToastAuthRequired), false);
                            }
                            BridgeStatus::Unavailable(err) => {
                                self.models_sync_state = ModelsSyncState::Failed(err.clone());
                                self.show_toast(fmt_webview_offline(self.lang, err), true);
                            }
                            _ => {}
                        }
                    }
                }
                BridgeEvent::AuthWindowVisibilityChanged(vis) => {
                    self.auth_window_visible = vis;
                }
                BridgeEvent::StreamStarted { .. } => {}
                BridgeEvent::ConversationBound {
                    turn_id,
                    remote_id,
                    title,
                } => {
                    if self
                        .chat
                        .reconcile_turn_remote(turn_id, &remote_id, title.as_deref())
                    {
                        self.save_history();
                    }
                }
                BridgeEvent::StreamSnapshot {
                    turn_id,
                    markdown,
                    image_urls,
                    remote_id,
                    remote_title,
                } => {
                    self.pending_auth_loss = None;
                    if let Some(rid) = remote_id {
                        self.chat
                            .reconcile_turn_remote(turn_id, &rid, remote_title.as_deref());
                    }
                    if let Some((msg_id, update)) =
                        self.chat.apply_stream_snapshot(turn_id, &markdown)
                    {
                        let mut combined_imgs = update.new_images;
                        combined_imgs.extend(image_urls);
                        if !combined_imgs.is_empty() {
                            self.attach_incoming_images(&msg_id, combined_imgs);
                        }
                    }
                }
                BridgeEvent::StreamCompleted {
                    turn_id,
                    final_markdown,
                    image_urls,
                    remote_id,
                    remote_title,
                } => {
                    if let Some(rid) = remote_id {
                        self.chat
                            .reconcile_turn_remote(turn_id, &rid, remote_title.as_deref());
                    }
                    if let Some((msg_id, update)) = self
                        .chat
                        .complete_active_stream(turn_id, final_markdown.as_deref())
                    {
                        let mut combined_imgs = update.new_images;
                        combined_imgs.extend(image_urls);
                        if !combined_imgs.is_empty() {
                            self.attach_incoming_images(&msg_id, combined_imgs);
                        }
                        self.prune_and_restore_textures();
                        self.save_history();
                    }
                }
                BridgeEvent::StreamError { turn_id, reason } => {
                    self.chat.fail_active_stream(turn_id, reason);
                }
                BridgeEvent::ConversationsSynced { items, has_more } => {
                    if !items.is_empty() {
                        self.pending_auth_loss = None;
                    }
                    self.chat.merge_remote_conversations(items);
                    if !self.chat.loading_more_conversations {
                        self.chat.has_more_conversations = has_more;
                    }
                    self.save_history();
                }
                BridgeEvent::ConversationsPageLoaded {
                    request_id,
                    items,
                    added_count,
                    has_more,
                } => {
                    if self.chat.accept_more_conversations_page(
                        request_id,
                        items,
                        added_count,
                        has_more,
                    ) {
                        self.save_history();
                    }
                }
                BridgeEvent::ConversationLoaded {
                    request_id,
                    remote_id,
                    title,
                    turns,
                } => {
                    self.pending_auth_loss = None;
                    if let Some(outcome) =
                        self.chat
                            .accept_loaded_conversation(request_id, &remote_id, title, turns)
                    {
                        for (msg_id, urls) in outcome.pending_images {
                            self.attach_incoming_images(&msg_id, urls);
                        }
                        if outcome.had_loading_screen {
                            let title = self.chat.active_conversation().summary.title.clone();
                            self.header_title
                                .update_title(&title, self.settings.reduce_motion);
                            self.choreography
                                .begin_staggered_reveal(0.0, self.settings.reduce_motion);
                            if !self.settings.reduce_motion {
                                self.chat.scroll_to_bottom_requested = false;
                                self.auto_scroll.arm(AUTO_SCROLL_STAGE_DELAY_SECS, false);
                            }
                        }
                        if outcome.content_changed || outcome.had_loading_screen {
                            self.save_history();
                        }
                        self.prune_and_restore_textures();
                    }
                }
                BridgeEvent::ConversationLoadFailed {
                    request_id,
                    remote_id,
                    reason,
                } => {
                    if let Some((new_req_id, rid, force_navigate)) =
                        self.chat.handle_load_failed(request_id, &remote_id, &reason)
                    {
                        self.bridge.send(BridgeCommand::SelectConversation {
                            request_id: new_req_id,
                            remote_id: rid,
                            force_navigate,
                        });
                    }
                }
                BridgeEvent::ConversationDeleteResult {
                    remote_id,
                    succeeded,
                    reason,
                } => {
                    if succeeded {
                        self.chat.confirm_remote_deleted(&remote_id);
                        self.save_history();
                    } else {
                        self.chat.revert_delete_tombstone(&remote_id);
                        let detail = reason.as_deref().unwrap_or("DOM");
                        let msg = match self.lang {
                            Lang::Tr => {
                                format!("Sohbet Gemini sunucusundan silinemedi ({detail})")
                            }
                            Lang::En => {
                                format!("Could not delete chat from Gemini ({detail})")
                            }
                            Lang::Ru => {
                                format!("Не удалось удалить чат в Gemini ({detail})")
                            }
                        };
                        self.show_toast(msg, true);
                        self.bridge.send(BridgeCommand::SyncAll);
                    }
                }
                BridgeEvent::ProfileSynced(profile) => {
                    let avatar_url = profile.avatar_url.clone();
                    self.user_profile = Some(profile);
                    if let Some(url) = avatar_url {
                        self.enqueue_profile_avatar(url);
                    }
                }
                BridgeEvent::ModelsSynced {
                    active_model,
                    models,
                    thinking_level,
                    thinking_available,
                } => {
                    let clean_models = sanitize_live_models(models);
                    // Bağlam menüsü (Paylaş/Sabitle/Sil vb.) sızdıysa mevcut geçerli model listesini koru!
                    if clean_models.is_empty() {
                        continue;
                    }
                    self.live_models = clean_models;
                    self.models_sync_state = ModelsSyncState::Ready;
                    self.thinking_level_available = thinking_available;
                    if is_valid_model_label(&active_model) {
                        self.active_model_name = active_model.clone();
                        self.settings.selected_model_name = active_model;
                    }
                    if let Some(real_lvl) = thinking_level {
                        self.settings.thinking_level = real_lvl;
                    }
                    self.save_settings();
                }
                BridgeEvent::ModelsSyncFailed {
                    reason,
                    active_model,
                } => {
                    if let Some(act) = active_model {
                        if is_valid_model_label(&act) {
                            self.active_model_name = act.clone();
                            self.settings.selected_model_name = act;
                            self.save_settings();
                        }
                    }
                    if self.live_models.is_empty() {
                        self.models_sync_state = ModelsSyncState::Failed(reason.clone());
                    } else {
                        self.models_sync_state = ModelsSyncState::Ready;
                    }
                    if self.composer_ui.model_menu_open {
                        self.show_toast(reason, true);
                    }
                }
                BridgeEvent::ModelSelectionVerified {
                    request_id,
                    requested_model,
                    actual_model,
                    succeeded,
                    models,
                    thinking_level,
                    thinking_available,
                    reason,
                } => {
                    // Eskimiş (stale) model değiştirme yanıtını yoksay
                    if let Some((pending_id, _, _)) = &self.pending_model_switch {
                        if request_id != 0 && request_id != *pending_id {
                            continue;
                        }
                    }
                    self.pending_model_switch = None;

                    let clean_models = sanitize_live_models(models);
                    if !clean_models.is_empty() {
                        self.live_models = clean_models;
                        self.models_sync_state = ModelsSyncState::Ready;
                    }
                    self.thinking_level_available = thinking_available;
                    if let Some(real_lvl) = thinking_level {
                        self.settings.thinking_level = real_lvl;
                    }

                    // Yalnızca WebView2 DOM'undan geri okunan gerçek aktif modeli yansıt
                    if is_valid_model_label(&actual_model) {
                        self.active_model_name = actual_model.clone();
                        self.settings.selected_model_name = actual_model.clone();
                        for m in &mut self.live_models {
                            m.selected = m.short_name.eq_ignore_ascii_case(&actual_model);
                        }
                    }
                    self.save_settings();

                    if succeeded {
                        let verified_name = if self.active_model_name.is_empty() {
                            requested_model
                        } else {
                            self.active_model_name.clone()
                        };
                        self.show_toast(fmt_model_selected(self.lang, &verified_name), false);
                    } else {
                        let fallback_msg = fmt_model_switch_failed(
                            self.lang,
                            &requested_model,
                            &self.active_model_name,
                        );
                        let msg = match reason {
                            Some(r) if !r.trim().is_empty() => format!("{fallback_msg} ({r})"),
                            _ => fallback_msg,
                        };
                        self.show_toast(msg, true);
                    }
                }
                BridgeEvent::ThinkingLevelVerified {
                    request_id,
                    requested_level,
                    actual_level,
                    succeeded,
                    reason,
                } => {
                    if let Some((pending_id, _, _)) = &self.pending_thinking_switch {
                        if request_id != 0 && request_id != *pending_id {
                            continue;
                        }
                    }
                    self.pending_thinking_switch = None;

                    if let Some(real_lvl) = actual_level {
                        self.settings.thinking_level = real_lvl;
                        self.save_settings();
                    }

                    if succeeded {
                        let shown = actual_level.unwrap_or(requested_level);
                        self.show_toast(
                            fmt_thinking_level_selected(self.lang, shown.title(self.lang)),
                            false,
                        );
                    } else {
                        let actual_label = actual_level.map(|l| l.title(self.lang));
                        let base = fmt_thinking_switch_failed(
                            self.lang,
                            requested_level.title(self.lang),
                            actual_label,
                        );
                        let msg = match reason {
                            Some(r) if !r.trim().is_empty() => format!("{base} ({r})"),
                            _ => base,
                        };
                        self.show_toast(msg, true);
                    }
                }
                BridgeEvent::MediaFetchSuccess {
                    request_id,
                    bytes,
                    mime_type,
                } => {
                    self.media_loader
                        .resolve_webview_fetch_ok(request_id, bytes, mime_type);
                }
                BridgeEvent::MediaFetchFailed { request_id, reason } => {
                    self.media_loader
                        .resolve_webview_fetch_err(request_id, reason);
                }
                BridgeEvent::CookiesSynced { count } => {
                    self.synced_cookie_count = count;
                }
                BridgeEvent::SignedOut => {
                    // Tam çıkış temizliği: RAM çerez kasası (zeroize), bellek içi sohbetler,
                    // diskteki şifreli geçmiş, medya önbelleği ve hata günlükleri temizlenir.
                    self.pending_auth_loss = None;
                    self.last_chat_nav_at = None;
                    self.choreography.cancel();
                    self.auto_scroll.cancel();
                    self.bubble_springs.clear();
                    self.welcome_to_chat.cancel();
                    self.bridge_status = BridgeStatus::AuthRequired;
                    self.cookie_vault.clear();
                    self.chat.clear_all_conversations();
                    self.attachments = AttachmentRegistry::new();
                    let _ = self.dirs.purge_all_local_data();
                    self.cached_media_bytes = 0;
                    self.user_profile = None;
                    self.avatar_texture = None;
                    self.avatar_url_loaded = None;
                    self.avatar_attachment_id = None;
                    self.live_models.clear();
                    self.active_model_name.clear();
                    self.models_sync_state = ModelsSyncState::Idle;
                    self.pending_model_switch = None;
                    self.pending_thinking_switch = None;
                    self.thinking_level_available = true;
                    self.chat.reset_pagination_state();
                    self.synced_cookie_count = 0;
                    self.show_toast(t(self.lang, TextKey::ToastSignedOutCleaned), false);
                }
            }
        }

        for evt in self.media_loader.drain_events() {
            match evt {
                MediaEvent::KnownDimensions { id, dimensions } => {
                    self.attachments.set_known_dimensions(id, dimensions);
                }
                MediaEvent::StageUpdate {
                    id,
                    attempt,
                    max_attempts,
                    stage,
                    progress,
                } => {
                    self.attachments
                        .mark_loading(id, attempt, max_attempts, stage, progress);
                }
                MediaEvent::Decoded {
                    id,
                    color_image,
                    dimensions,
                    origin,
                    mime_type,
                    raw_bytes,
                } => {
                    if self.avatar_attachment_id == Some(id) {
                        let circular = make_circular_avatar(&color_image);
                        let avatar_handle = ctx.load_texture(
                            "google_user_avatar_circular",
                            circular,
                            TextureOptions::LINEAR,
                        );
                        self.avatar_texture = Some(avatar_handle);
                        self.attachments.remove(id);
                    } else {
                        let tex_name = format!("gemini_photo_{}", id.0);
                        let handle =
                            ctx.load_texture(tex_name, color_image, TextureOptions::LINEAR);
                        self.attachments.mark_ready(
                            id,
                            handle,
                            dimensions,
                            origin,
                            mime_type,
                            raw_bytes,
                        );
                    }
                    self.cached_media_bytes = self.dirs.media_cache_bytes();
                }
                MediaEvent::Failed {
                    id,
                    reason,
                    attempts_made,
                    can_retry,
                } => {
                    if self.avatar_attachment_id == Some(id) {
                        self.attachments.remove(id);
                    } else {
                        self.attachments
                            .mark_failed(id, reason, attempts_made, can_retry);
                    }
                }
            }
        }

        while let Ok(res) = self.bg_rx.try_recv() {
            match res {
                BackgroundUiResult::PickedFiles(paths) => {
                    self.attach_local_files(paths);
                }
                BackgroundUiResult::ClipboardImage { bytes, dimensions } => {
                    let id = AttachmentId::next();
                    let name = format!("pano-{}.png", id.0);
                    let source = AttachmentSource::ClipboardBytes {
                        bytes,
                        mime: "image/png".to_owned(),
                    };
                    self.attachments.insert(AttachmentItem::new(
                        id,
                        name,
                        source.clone(),
                        Some(dimensions),
                        None,
                    ));
                    self.chat.composer_attachments.push(id);
                    self.media_loader.enqueue(id, source);
                    self.show_toast(t(self.lang, TextKey::ToastClipboardPasted), false);
                }
                BackgroundUiResult::ClipboardEmpty => {
                    self.show_toast(t(self.lang, TextKey::ToastClipboardEmpty), false);
                }
                BackgroundUiResult::SavedFile(Ok(_)) => {
                    self.show_toast(t(self.lang, TextKey::ToastSavedToDisk), false);
                }
                BackgroundUiResult::SavedFile(Err(err)) => {
                    self.show_toast(fmt_save_error(self.lang, &err), true);
                }
            }
        }

        if let Some(rx) = &self.update_rx {
            match rx.try_recv() {
                Ok(update) => {
                    self.available_update = Some(update);
                    self.update_rx = None;
                }
                Err(TryRecvError::Disconnected) => {
                    self.update_rx = None;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
    }

    fn handle_global_shortcuts_and_drops(&mut self, ctx: &egui::Context) {
        if self.lightbox.is_some() || self.recording_hotkey {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::B)) {
            self.toggle_sidebar();
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::N)) {
            self.request_new_chat();
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Comma)) {
            self.show_settings = !self.show_settings;
        }
        if ctx.input(|i| i.modifiers.command && i.key_pressed(Key::V)) {
            self.spawn_clipboard_image_paste(ctx, true);
        }

        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if !dropped.is_empty() {
            let paths: Vec<PathBuf> = dropped
                .into_iter()
                .map(|file| file.path().to_path_buf())
                .collect();
            if !paths.is_empty() {
                self.attach_local_files(paths);
            }
        }
    }

    fn render_minimal_top_bar(&mut self, ui: &mut egui::Ui, is_welcome_view: bool) {
        let bar_rect = ui.max_rect();

        if self.luma_veil.is_awake() {
            let ribbon_rect = Rect::from_min_size(bar_rect.min, Vec2::new(bar_rect.width(), 12.0));
            self.luma_veil.paint(
                ui,
                ribbon_rect,
                LumaVeilMode::HeaderRibbon,
                0.0,
                self.settings.theme,
                &self.colors,
                self.has_wgpu_pipeline,
            );
        }

        Frame::new()
            .fill(Color32::TRANSPARENT)
            .inner_margin(Margin::symmetric(16, 10))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if !self.settings.sidebar_open {
                        if icon_circle_button(
                            ui,
                            UiIcon::SideNav,
                            36.0,
                            self.colors.on_surface_muted,
                            self.colors.surface_container_high,
                            None,
                            t(self.lang, TextKey::OpenSidebarTooltip),
                        )
                        .clicked()
                        {
                            self.toggle_sidebar();
                        }
                        ui.add_space(4.0);
                        let (lr, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                        paint_gemini_logo(ui.painter(), lr.center(), 20.0, self.gemini_logo.as_ref());
                        ui.add_space(2.0);
                        ui.label(
                            self.typo
                                .text_medium(TextRole::Title, "Gemini", self.colors.on_surface),
                        );
                    } else if !is_welcome_view {
                        let title = self.chat.active_conversation().summary.title.clone();
                        self.header_title
                            .update_title(&title, self.settings.reduce_motion);
                        let reserved_right = if self.available_update.is_some() {
                            390.0
                        } else {
                            96.0
                        };
                        let max_title_w = (ui.available_width() - reserved_right).clamp(80.0, 520.0);
                        let (title_rect, _) = ui.allocate_exact_size(
                            Vec2::new(max_title_w, 24.0),
                            Sense::hover(),
                        );
                        let clipped = ui.painter().with_clip_rect(title_rect.expand2(Vec2::new(0.0, 6.0)));
                        let font_id = self.typo.font_id(TextRole::BodyMedium);
                        let base_col = self.colors.on_surface_variant;

                        if let Some((old_text, old_alpha, old_dy)) =
                            self.header_title.outgoing_state()
                        {
                            if old_alpha > 0.01 {
                                let col = Color32::from_rgba_unmultiplied(
                                    base_col.r(),
                                    base_col.g(),
                                    base_col.b(),
                                    (base_col.a() as f32 * old_alpha).round() as u8,
                                );
                                clipped.text(
                                    pos2(title_rect.left(), title_rect.center().y + old_dy),
                                    Align2::LEFT_CENTER,
                                    old_text,
                                    font_id.clone(),
                                    col,
                                );
                            }
                        }

                        let (in_alpha, in_dy) = self.header_title.incoming_state();
                        if in_alpha > 0.01 {
                            let col = Color32::from_rgba_unmultiplied(
                                base_col.r(),
                                base_col.g(),
                                base_col.b(),
                                (base_col.a() as f32 * in_alpha).round() as u8,
                            );
                            clipped.text(
                                pos2(title_rect.left(), title_rect.center().y + in_dy),
                                Align2::LEFT_CENTER,
                                title,
                                font_id,
                                col,
                            );
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_circle_button(
                            ui,
                            UiIcon::NewChat,
                            36.0,
                            self.colors.on_surface_muted,
                            self.colors.surface_container_high,
                            None,
                            t(self.lang, TextKey::NewChatTooltip),
                        )
                        .clicked()
                        {
                            self.request_new_chat();
                        }

                        if self.settings.show_perf_badge {
                            let label = match self.frame_governor.mode() {
                                RepaintMode::IdleSleep => {
                                    t(self.lang, TextKey::PerfIdleSleep).to_owned()
                                }
                                RepaintMode::LowPowerTick(_) => {
                                    t(self.lang, TextKey::PerfLowPower).to_owned()
                                }
                                RepaintMode::HighRefresh => {
                                    format!(
                                        "{:.0} FPS · {:.1} ms",
                                        self.frame_governor.fps(),
                                        self.frame_governor.ema_frame_ms()
                                    )
                                }
                            };
                            Frame::new()
                                .fill(self.colors.surface_container)
                                .stroke(Stroke::NONE)
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(Margin::symmetric(10, 4))
                                .show(ui, |ui| {
                                    ui.label(self.typo.text(
                                        TextRole::LabelSmall,
                                        label,
                                        self.colors.on_surface_muted,
                                    ));
                                });
                        }

                        if let Some(update) = self.available_update.clone() {
                            let mut open_release_url: Option<String> = None;
                            let mut dismiss_update = false;
                            let pill_bg = match self.settings.theme {
                                ThemeMode::Dark => self.colors.surface_container_high,
                                ThemeMode::Light => self.colors.surface_container,
                            };
                            let pill_border = Color32::from_rgba_unmultiplied(
                                self.colors.primary.r(),
                                self.colors.primary.g(),
                                self.colors.primary.b(),
                                78,
                            );
                            Frame::new()
                                .fill(pill_bg)
                                .stroke(Stroke::new(1.0, pill_border))
                                .corner_radius(CornerRadius::same(16))
                                .inner_margin(Margin {
                                    left: 11,
                                    right: 5,
                                    top: 4,
                                    bottom: 4,
                                })
                                .show(ui, |ui| {
                                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;

                                        // Statik vurgu noktası (0 FPS IdleSleep — animasyon/yanıp sönme yok)
                                        let (dot_rect, _) = ui.allocate_exact_size(
                                            Vec2::splat(7.0),
                                            Sense::hover(),
                                        );
                                        ui.painter().circle_filled(
                                            dot_rect.center(),
                                            3.5,
                                            self.colors.primary,
                                        );

                                        ui.label(self.typo.text_medium(
                                            TextRole::LabelSmall,
                                            fmt_update_available(self.lang, &update.display_tag),
                                            self.colors.on_surface,
                                        ));

                                        let update_btn = egui::Button::new(self.typo.text_bold(
                                            TextRole::LabelSmall,
                                            t(self.lang, TextKey::UpdateNowBtn),
                                            self.colors.on_primary,
                                        ))
                                        .fill(self.colors.primary)
                                        .stroke(Stroke::NONE)
                                        .corner_radius(CornerRadius::same(12))
                                        .min_size(Vec2::new(0.0, 24.0));
                                        if ui
                                            .add(update_btn)
                                            .on_hover_cursor(CursorIcon::PointingHand)
                                            .clicked()
                                        {
                                            open_release_url = Some(update.release_url.clone());
                                        }

                                        if icon_circle_button(
                                            ui,
                                            UiIcon::Close,
                                            24.0,
                                            self.colors.on_surface_muted,
                                            self.colors.surface_container_highest,
                                            None,
                                            t(self.lang, TextKey::DismissTooltip),
                                        )
                                        .clicked()
                                        {
                                            dismiss_update = true;
                                        }
                                    });
                                });

                            if let Some(url) = open_release_url {
                                if is_safe_external_url(&url) {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                                }
                            }
                            if dismiss_update {
                                self.available_update = None;
                            }
                        }
                    });
                });
            });
    }

    /// Modern, kesin iki sütunlu ve kırpılmış (`clip_rect`) sekmeli Ayarlar modalı.
    /// Sol navigasyon (~220 px) ve sağ içerik sütunu dıştan `horizontal` sarmadan
    /// birbirinden tamamen bağımsız `Layout::top_down(Align::Min)` alt-dikdörtgenlerinde çizilir.
    fn render_modern_settings_modal(&mut self, ctx: &egui::Context) {
        if !self.recording_hotkey && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.show_settings = false;
            self.confirm_purge_data = false;
            return;
        }

        // Özel kısayol kaydı aktifken tuş kombinasyonunu yakala ve Windows rezerve korumasından geçir
        if self.recording_hotkey {
            let captured: Option<(egui::Modifiers, Key)> = ctx.input(|i| {
                for ev in &i.events {
                    if let egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } = ev
                    {
                        return Some((*modifiers, *key));
                    }
                }
                None
            });
            if let Some((mods, key)) = captured {
                if key == Key::Escape && !mods.alt && !mods.ctrl && !mods.shift && !mods.mac_cmd {
                    self.recording_hotkey = false;
                } else if let Some(candidate) = GlobalHotkey::from_egui_key(mods, key) {
                    match candidate.validate() {
                        Ok(()) => {
                            self.settings.global_hotkey = candidate.clone();
                            self.settings.global_hotkey_enabled = true;
                            self.reserved_hotkey_warning = None;
                            self.recording_hotkey = false;
                            self.save_settings();
                            self.tray.apply_hotkey(true, candidate);
                        }
                        Err(HotkeyValidationError::WindowsReserved(label)) => {
                            self.recording_hotkey = false;
                            self.reserved_hotkey_warning = Some(label.clone());
                            self.hotkey_banner_dismissed = false;
                            self.show_toast(hotkey_reserved_message(self.lang, &label), true);
                        }
                        Err(HotkeyValidationError::MissingModifier) => {
                            self.show_toast(
                                t(self.lang, TextKey::GlobalHotkeyNeedModifier),
                                true,
                            );
                        }
                    }
                }
            }
        }

        let screen = ctx.content_rect();
        let modal_w = (screen.width() - 48.0)
            .clamp(500.0, 780.0)
            .min((screen.width() - 16.0).max(320.0));
        let modal_h = (screen.height() - 48.0)
            .clamp(400.0, 560.0)
            .min((screen.height() - 16.0).max(280.0));
        let modal_rect = Rect::from_center_size(screen.center(), Vec2::new(modal_w, modal_h));

        let nav_w = 224.0_f32.min(modal_w * 0.34);
        let nav_rect = Rect::from_min_max(
            modal_rect.min,
            pos2(modal_rect.left() + nav_w, modal_rect.bottom()),
        );
        let right_rect = Rect::from_min_max(
            pos2(modal_rect.left() + nav_w, modal_rect.top()),
            modal_rect.max,
        );
        let header_h = 60.0;
        let header_rect = Rect::from_min_max(
            right_rect.min,
            pos2(right_rect.right(), right_rect.top() + header_h),
        );
        let body_rect = Rect::from_min_max(
            pos2(right_rect.left(), right_rect.top() + header_h),
            right_rect.max,
        );

        let mut close_requested = false;
        let mut settings_changed = false;
        let mut toast_to_show: Option<(String, bool)> = None;

        egui::Area::new(egui::Id::unique("gemini_modern_settings_modal"))
            .order(Order::Foreground)
            .interactable(true)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                ui.set_min_size(screen.size());
                ui.set_max_size(screen.size());

                // 1. Tam ekran koyu yarı-saydam perde + tıklama bariyeri
                ui.painter()
                    .rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(8, 9, 12, 175));
                let bg_resp = ui.interact(
                    screen,
                    egui::Id::unique("settings_modal_backdrop"),
                    Sense::click(),
                );
                if bg_resp.clicked() {
                    if let Some(p) = ctx.input(|i| i.pointer.interact_pos()) {
                        if !modal_rect.contains(p) {
                            close_requested = true;
                        }
                    }
                }

                // 2. Modal dış gölgesi, ana yüzey, sol navigasyon paneli ve ayırıcı çizgiler
                let shadow = egui::Shadow {
                    offset: [0, 14],
                    blur: 40,
                    spread: 2,
                    color: Color32::from_black_alpha(175),
                };
                ui.painter()
                    .add(shadow.as_shape(modal_rect, CornerRadius::same(22)));
                ui.painter().rect_filled(
                    modal_rect,
                    CornerRadius::same(22),
                    self.colors.surface_container,
                );
                ui.painter().rect_filled(
                    nav_rect,
                    CornerRadius {
                        nw: 22,
                        ne: 0,
                        sw: 22,
                        se: 0,
                    },
                    self.colors.surface,
                );
                ui.painter().line_segment(
                    [pos2(nav_rect.right(), modal_rect.top()), pos2(nav_rect.right(), modal_rect.bottom())],
                    Stroke::new(1.0, self.colors.outline_variant),
                );
                ui.painter().line_segment(
                    [pos2(right_rect.left(), header_rect.bottom()), pos2(right_rect.right(), header_rect.bottom())],
                    Stroke::new(1.0, self.colors.outline_variant),
                );
                ui.painter().rect_stroke(
                    modal_rect,
                    CornerRadius::same(22),
                    Stroke::new(1.0, self.colors.outline_variant),
                    egui::StrokeKind::Inside,
                );

                // Modal gövdesinin arka plan tıklamalarını yutması için bariyer
                let _ = ui.interact(
                    modal_rect,
                    egui::Id::unique("settings_modal_card_barrier"),
                    Sense::click(),
                );

                // 3. SOL NAVİGASYON SÜTUNU (kesin dikey Layout::top_down + clip_rect)
                let nav_inner = nav_rect.shrink2(Vec2::new(14.0, 18.0));
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(nav_inner)
                        .layout(Layout::top_down(Align::Min)),
                    |ui| {
                        ui.set_clip_rect(nav_rect);
                        ui.set_width(nav_inner.width());

                        // Üst başlık: SVG Gemini logosu + "Ayarlar"
                        ui.horizontal(|ui| {
                            ui.add_space(4.0);
                            let (lr, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
                            paint_gemini_logo(
                                ui.painter(),
                                lr.center(),
                                21.0,
                                self.gemini_logo.as_ref(),
                            );
                            ui.add_space(6.0);
                            ui.label(self.typo.text(
                                TextRole::Title,
                                t(self.lang, TextKey::SettingsTitle),
                                self.colors.on_surface,
                            ));
                        });

                        ui.add_space(20.0);

                        for tab in [
                            SettingsTab::Account,
                            SettingsTab::Appearance,
                            SettingsTab::System,
                            SettingsTab::DataAndPerf,
                        ] {
                            let active = self.settings_tab == tab;
                            let (r, resp) = ui.allocate_exact_size(
                                Vec2::new(nav_inner.width(), 40.0),
                                Sense::click(),
                            );
                            let bg = if active {
                                self.colors.surface_container_high
                            } else if resp.hovered() {
                                Color32::from_rgba_unmultiplied(
                                    self.colors.surface_container_high.r(),
                                    self.colors.surface_container_high.g(),
                                    self.colors.surface_container_high.b(),
                                    145,
                                )
                            } else {
                                Color32::TRANSPARENT
                            };
                            if bg != Color32::TRANSPARENT {
                                ui.painter().rect_filled(r, CornerRadius::same(14), bg);
                            }
                            paint_icon(
                                ui.painter(),
                                pos2(r.left() + 18.0, r.center().y),
                                16.0,
                                tab.icon(),
                                if active {
                                    self.colors.primary
                                } else {
                                    self.colors.on_surface_variant
                                },
                            );
                            ui.painter().text(
                                pos2(r.left() + 38.0, r.center().y),
                                Align2::LEFT_CENTER,
                                tab.label(self.lang),
                                self.typo.font_id_medium(TextRole::BodyMedium),
                                if active {
                                    self.colors.on_surface
                                } else {
                                    self.colors.on_surface_variant
                                },
                            );
                            if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                                self.settings_tab = tab;
                                self.confirm_purge_data = false;
                                self.recording_hotkey = false;
                            }
                            ui.add_space(6.0);
                        }
                    },
                );

                // 4. SAĞ ÜST BAŞLIK ŞERİDİ (aktif sekme başlığı solda + × kapatma en sağda)
                let header_inner = header_rect.shrink2(Vec2::new(24.0, 0.0));
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(header_inner)
                        .layout(Layout::left_to_right(Align::Center)),
                    |ui| {
                        ui.set_clip_rect(header_rect);
                        ui.label(self.typo.text(
                            TextRole::Headline,
                            self.settings_tab.label(self.lang),
                            self.colors.on_surface,
                        ));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if icon_circle_button(
                                ui,
                                UiIcon::Close,
                                34.0,
                                self.colors.on_surface_muted,
                                self.colors.surface_container_high,
                                None,
                                t(self.lang, TextKey::CloseEscTooltip),
                            )
                            .clicked()
                            {
                                close_requested = true;
                            }
                        });
                    },
                );

                // 5. SAĞ İÇERİK SÜTUNU (bağımsız dikey Layout::top_down + ScrollArea + clip_rect)
                let body_inner = Rect::from_min_max(
                    pos2(body_rect.left() + 24.0, body_rect.top() + 16.0),
                    pos2(body_rect.right() - 18.0, body_rect.bottom() - 18.0),
                );
                let scroll_content_w = (body_inner.width() - 10.0).max(220.0);

                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(body_inner)
                        .layout(Layout::top_down(Align::Min)),
                    |ui| {
                        ui.set_clip_rect(body_rect);
                        ScrollArea::vertical()
                            .id_salt(("settings_modal_body_scroll", self.settings_tab))
                            .max_height(body_inner.height())
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_width(scroll_content_w);
                                ui.set_max_width(scroll_content_w);
                                match self.settings_tab {
                                    SettingsTab::Account => {
                                        self.render_settings_tab_account(ui, &mut toast_to_show);
                                    }
                                    SettingsTab::Appearance => {
                                        if self.render_settings_tab_appearance(ui) {
                                            settings_changed = true;
                                        }
                                    }
                                    SettingsTab::System => {
                                        if self.render_settings_tab_system(ui, &mut toast_to_show) {
                                            settings_changed = true;
                                        }
                                    }
                                    SettingsTab::DataAndPerf => {
                                        if self
                                            .render_settings_tab_data_perf(ui, &mut toast_to_show)
                                        {
                                            settings_changed = true;
                                        }
                                    }
                                }
                                ui.add_space(8.0);
                            });
                    },
                );
            });

        if close_requested {
            self.show_settings = false;
            self.confirm_purge_data = false;
            self.recording_hotkey = false;
        }
        if settings_changed {
            self.save_settings();
        }
        if let Some((msg, is_err)) = toast_to_show {
            self.show_toast(msg, is_err);
        }
    }

    fn render_settings_tab_account(
        &mut self,
        ui: &mut Ui,
        toast_out: &mut Option<(String, bool)>,
    ) {
        // Profil kartı
        settings_card(ui, &self.colors, |ui| {
            ui.horizontal(|ui| {
                let (av_rect, _) = ui.allocate_exact_size(Vec2::splat(56.0), Sense::hover());
                if let Some(tex) = &self.avatar_texture {
                    ui.painter().image(
                        tex.id(),
                        av_rect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                } else {
                    ui.painter().circle_filled(
                        av_rect.center(),
                        28.0,
                        self.colors.surface_container_high,
                    );
                    paint_icon(
                        ui.painter(),
                        av_rect.center(),
                        26.0,
                        UiIcon::UserCircle,
                        self.colors.on_surface_variant,
                    );
                }

                ui.add_space(10.0);
                ui.vertical(|ui| {
                    let (name, plan) = match &self.user_profile {
                        Some(p) => (
                            if p.display_name.trim().is_empty() {
                                t(self.lang, TextKey::GoogleUserFallback)
                            } else {
                                p.display_name.as_str()
                            },
                            p.plan,
                        ),
                        None => (
                            if matches!(self.bridge_status, BridgeStatus::AuthRequired) {
                                t(self.lang, TextKey::NotSignedIn)
                            } else {
                                t(self.lang, TextKey::ProfileLoading)
                            },
                            SubscriptionTier::Free,
                        ),
                    };

                    ui.label(
                        self.typo
                            .text(TextRole::Title, name, self.colors.on_surface),
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let plan_bg = match plan {
                            SubscriptionTier::Ultra | SubscriptionTier::Pro => Color32::from_rgba_unmultiplied(
                                self.colors.primary.r(),
                                self.colors.primary.g(),
                                self.colors.primary.b(),
                                40,
                            ),
                            SubscriptionTier::Free => self.colors.surface_container_high,
                        };
                        Frame::new()
                            .fill(plan_bg)
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(10, 3))
                            .show(ui, |ui| {
                                ui.label(self.typo.text(
                                    TextRole::LabelSmall,
                                    fmt_plan_badge(self.lang, plan.label(self.lang)),
                                    if matches!(plan, SubscriptionTier::Free) {
                                        self.colors.on_surface_variant
                                    } else {
                                        self.colors.primary
                                    },
                                ));
                            });

                        let status_str = match &self.bridge_status {
                            BridgeStatus::Authenticated => t(self.lang, TextKey::StatusActive),
                            BridgeStatus::AuthRequired => t(self.lang, TextKey::StatusWaitingLogin),
                            BridgeStatus::Starting | BridgeStatus::Connecting => {
                                t(self.lang, TextKey::StatusConnecting)
                            }
                            BridgeStatus::Unavailable(_) => t(self.lang, TextKey::StatusOffline),
                        };
                        ui.label(self.typo.text(
                            TextRole::LabelSmall,
                            format!("· {status_str}"),
                            self.colors.on_surface_muted,
                        ));
                    });
                });
            });
        });

        ui.add_space(12.0);

        // Oturum işlemleri kartı
        settings_card(ui, &self.colors, |ui| {
            ui.label(self.typo.text(
                TextRole::BodyMedium,
                t(self.lang, TextKey::SessionMgmtTitle),
                self.colors.on_surface,
            ));
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(self.typo.text(
                    TextRole::LabelSmall,
                    t(self.lang, TextKey::SessionMgmtDesc),
                    self.colors.on_surface_muted,
                ))
                .wrap(),
            );
            ui.add_space(12.0);

            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
            ui.horizontal_wrapped(|ui| {
                if accent_pill_button(
                    ui,
                    t(self.lang, TextKey::OpenAuthWindowBtn),
                    &self.colors,
                    self.typo,
                ) {
                    self.bridge.send(BridgeCommand::SetAuthWindowVisible(true));
                }

                if subtle_pill_button(
                    ui,
                    t(self.lang, TextKey::RefreshSessionHistoryBtn),
                    &self.colors,
                    self.typo,
                    false,
                ) {
                    self.bridge.send(BridgeCommand::SyncAll);
                    self.bridge.send(BridgeCommand::ReloadSession);
                    *toast_out = Some((
                        t(self.lang, TextKey::ToastRefreshingSession).to_owned(),
                        false,
                    ));
                }

                if subtle_pill_button(
                    ui,
                    t(self.lang, TextKey::SignOutBtn),
                    &self.colors,
                    self.typo,
                    true,
                ) {
                    self.bridge.send(BridgeCommand::SignOut);
                }
            });
        });
    }

    fn render_settings_tab_appearance(&mut self, ui: &mut Ui) -> bool {
        let mut changed = false;
        let lang = self.lang;

        // 0. Canlı Dil Seçici (Sistem / Türkçe / English / Русский)
        settings_card(ui, &self.colors, |ui| {
            ui.label(self.typo.text(
                TextRole::BodyMedium,
                t(lang, TextKey::LanguageSectionTitle),
                self.colors.on_surface,
            ));
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(self.typo.text(
                    TextRole::LabelSmall,
                    t(lang, TextKey::LanguageDesc),
                    self.colors.on_surface_muted,
                ))
                .wrap(),
            );
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
            ui.horizontal_wrapped(|ui| {
                let choices = [
                    (LanguagePreference::Auto, t(lang, TextKey::LanguageAuto)),
                    (LanguagePreference::Tr, "Türkçe"),
                    (LanguagePreference::En, "English"),
                    (LanguagePreference::Ru, "Русский"),
                ];
                for (pref, label) in choices {
                    if choice_pill(
                        ui,
                        label,
                        self.settings.language == pref,
                        &self.colors,
                        self.typo,
                    ) && self.settings.language != pref
                    {
                        self.settings.language = pref;
                        self.lang = pref.resolve();
                        self.tray.update_language(self.lang);
                        changed = true;
                    }
                }
            });
        });

        ui.add_space(12.0);
        let lang = self.lang;

        // Tema & Kontrast
        settings_card(ui, &self.colors, |ui| {
            ui.label(self.typo.text(
                TextRole::BodyMedium,
                t(lang, TextKey::ThemeContrastTitle),
                self.colors.on_surface,
            ));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                for (mode, label) in [
                    (ThemeMode::Dark, t(lang, TextKey::ThemeDark)),
                    (ThemeMode::Light, t(lang, TextKey::ThemeLight)),
                ] {
                    if choice_pill(ui, label, self.settings.theme == mode, &self.colors, self.typo) {
                        self.settings.theme = mode;
                        self.theme_dirty = true;
                        changed = true;
                    }
                }
            });
            ui.add_space(8.0);
            if ui
                .checkbox(
                    &mut self.settings.high_contrast,
                    t(lang, TextKey::HighContrastCheckbox),
                )
                .changed()
            {
                self.theme_dirty = true;
                changed = true;
            }
        });

        ui.add_space(12.0);

        // Tipografi & Sohbet Sütun Genişliği
        settings_card(ui, &self.colors, |ui| {
            ui.horizontal(|ui| {
                ui.label(self.typo.text(
                    TextRole::BodyMedium,
                    fmt_font_scale(lang, self.settings.font_scale),
                    self.colors.on_surface,
                ));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Slider::new(&mut self.settings.font_scale, 0.90..=1.25)
                                .step_by(0.05)
                                .show_value(false),
                        )
                        .changed()
                    {
                        self.theme_dirty = true;
                        changed = true;
                    }
                });
            });

            ui.add_space(12.0);
            ui.label(self.typo.text(
                TextRole::BodyMedium,
                t(lang, TextKey::ChatColumnWidthTitle),
                self.colors.on_surface,
            ));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                for w in [
                    ChatColumnWidth::Narrow,
                    ChatColumnWidth::Standard,
                    ChatColumnWidth::Wide,
                ] {
                    if choice_pill(
                        ui,
                        w.label(lang),
                        self.settings.chat_column_width == w,
                        &self.colors,
                        self.typo,
                    ) {
                        self.settings.chat_column_width = w;
                        changed = true;
                    }
                }
            });
        });

        ui.add_space(12.0);

        // Akıcı Yazım Animasyonu ve Gönderim
        settings_card(ui, &self.colors, |ui| {
            ui.label(self.typo.text(
                TextRole::BodyMedium,
                t(lang, TextKey::StreamSpeedTitle),
                self.colors.on_surface,
            ));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                for spd in [
                    StreamRevealSpeed::Calm,
                    StreamRevealSpeed::Normal,
                    StreamRevealSpeed::Fast,
                ] {
                    if choice_pill(
                        ui,
                        spd.label(lang),
                        self.settings.stream_reveal_speed == spd,
                        &self.colors,
                        self.typo,
                    ) {
                        self.settings.stream_reveal_speed = spd;
                        changed = true;
                    }
                }
            });
            ui.add_space(10.0);
            if ui
                .checkbox(
                    &mut self.settings.send_on_enter,
                    t(lang, TextKey::SendOnEnterCheckbox),
                )
                .changed()
            {
                changed = true;
            }
        });

        changed
    }

    fn render_settings_tab_system(
        &mut self,
        ui: &mut Ui,
        toast_out: &mut Option<(String, bool)>,
    ) -> bool {
        let mut changed = false;
        let lang = self.lang;

        // 1. Global Çağırma Kısayolu ve Çakışma / Rezerve Koruması
        let mut reapply_hotkey = false;
        settings_card(ui, &self.colors, |ui| {
            ui.label(self.typo.text(
                TextRole::BodyMedium,
                t(lang, TextKey::GlobalHotkeyTitle),
                self.colors.on_surface,
            ));
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(self.typo.text(
                    TextRole::LabelSmall,
                    t(lang, TextKey::GlobalHotkeyDesc),
                    self.colors.on_surface_muted,
                ))
                .wrap(),
            );
            ui.add_space(8.0);

            if ui
                .checkbox(
                    &mut self.settings.global_hotkey_enabled,
                    t(lang, TextKey::GlobalHotkeyEnableCheckbox),
                )
                .changed()
            {
                changed = true;
                reapply_hotkey = true;
                self.reserved_hotkey_warning = None;
            }

            if self.settings.global_hotkey_enabled {
                ui.add_space(4.0);
                if ui
                    .checkbox(
                        &mut self.settings.global_hotkey_toggle_hide,
                        t(lang, TextKey::GlobalHotkeyToggleHideCheckbox),
                    )
                    .changed()
                {
                    changed = true;
                }

                ui.add_space(10.0);
                ui.label(self.typo.text(
                    TextRole::LabelSmall,
                    t(lang, TextKey::GlobalHotkeyPresetsLabel),
                    self.colors.on_surface_variant,
                ));
                ui.add_space(6.0);
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                ui.horizontal_wrapped(|ui| {
                    for preset in GlobalHotkey::safe_presets() {
                        let label = preset.display_label();
                        let selected = self.settings.global_hotkey == preset;
                        if choice_pill(ui, &label, selected, &self.colors, self.typo) {
                            self.settings.global_hotkey = preset;
                            self.recording_hotkey = false;
                            self.reserved_hotkey_warning = None;
                            changed = true;
                            reapply_hotkey = true;
                        }
                    }

                    if !self.recording_hotkey {
                        if subtle_pill_button(
                            ui,
                            t(lang, TextKey::GlobalHotkeyRecordBtn),
                            &self.colors,
                            self.typo,
                            false,
                        ) {
                            self.recording_hotkey = true;
                            self.reserved_hotkey_warning = None;
                        }
                    } else if subtle_pill_button(
                        ui,
                        t(lang, TextKey::GlobalHotkeyCancelRecordBtn),
                        &self.colors,
                        self.typo,
                        true,
                    ) {
                        self.recording_hotkey = false;
                    }
                });

                if self.recording_hotkey {
                    ui.add_space(8.0);
                    Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(
                            self.colors.primary.r(),
                            self.colors.primary.g(),
                            self.colors.primary.b(),
                            30,
                        ))
                        .stroke(Stroke::new(1.0, self.colors.primary))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(self.typo.text_medium(
                                    TextRole::LabelSmall,
                                    t(lang, TextKey::GlobalHotkeyRecordingHint),
                                    self.colors.primary,
                                ))
                                .wrap(),
                            );
                        });
                }
            }

            // Canlı kayıt / çakışma / rezerve durum şeridi
            ui.add_space(10.0);
            if let Some(ref reserved_lbl) = self.reserved_hotkey_warning {
                Frame::new()
                    .fill(self.colors.error_container)
                    .stroke(Stroke::new(1.0, self.colors.warning))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.label(self.typo.text_medium(
                            TextRole::LabelSmall,
                            t(lang, TextKey::HotkeyReservedTitle),
                            self.colors.warning,
                        ));
                        ui.add_space(2.0);
                        ui.add(
                            egui::Label::new(self.typo.text(
                                TextRole::LabelSmall,
                                hotkey_reserved_message(lang, reserved_lbl),
                                self.colors.on_error_container,
                            ))
                            .wrap(),
                        );
                    });
            } else {
                match &self.hotkey_status {
                    HotkeyRegistrationStatus::Conflict { hotkey, .. } => {
                        Frame::new()
                            .fill(self.colors.error_container)
                            .stroke(Stroke::new(1.0, self.colors.warning))
                            .corner_radius(CornerRadius::same(12))
                            .inner_margin(Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.label(self.typo.text_medium(
                                    TextRole::LabelSmall,
                                    t(lang, TextKey::HotkeyConflictTitle),
                                    self.colors.warning,
                                ));
                                ui.add_space(2.0);
                                ui.add(
                                    egui::Label::new(self.typo.text(
                                        TextRole::LabelSmall,
                                        hotkey_conflict_message(lang, &hotkey.display_label()),
                                        self.colors.on_error_container,
                                    ))
                                    .wrap(),
                                );
                            });
                    }
                    HotkeyRegistrationStatus::Reserved(hotkey) => {
                        Frame::new()
                            .fill(self.colors.error_container)
                            .stroke(Stroke::new(1.0, self.colors.warning))
                            .corner_radius(CornerRadius::same(12))
                            .inner_margin(Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.label(self.typo.text_medium(
                                    TextRole::LabelSmall,
                                    t(lang, TextKey::HotkeyReservedTitle),
                                    self.colors.warning,
                                ));
                                ui.add_space(2.0);
                                ui.add(
                                    egui::Label::new(self.typo.text(
                                        TextRole::LabelSmall,
                                        hotkey_reserved_message(lang, &hotkey.display_label()),
                                        self.colors.on_error_container,
                                    ))
                                    .wrap(),
                                );
                            });
                    }
                    HotkeyRegistrationStatus::Registered(hotkey) => {
                        ui.label(self.typo.text(
                            TextRole::LabelSmall,
                            hotkey_active_status(lang, &hotkey.display_label()),
                            self.colors.success,
                        ));
                    }
                    HotkeyRegistrationStatus::Disabled => {
                        ui.label(self.typo.text(
                            TextRole::LabelSmall,
                            t(lang, TextKey::GlobalHotkeyStatusDisabled),
                            self.colors.on_surface_muted,
                        ));
                    }
                }
            }
        });
        if reapply_hotkey {
            self.tray.apply_hotkey(
                self.settings.global_hotkey_enabled,
                self.settings.global_hotkey.clone(),
            );
        }

        ui.add_space(12.0);

        // 2. Arka Plan ve Sistem Tepsisi
        settings_card(ui, &self.colors, |ui| {
            ui.label(self.typo.text(
                TextRole::BodyMedium,
                t(lang, TextKey::BackgroundTrayTitle),
                self.colors.on_surface,
            ));
            ui.add_space(8.0);

            if ui
                .checkbox(
                    &mut self.settings.minimize_to_tray,
                    t(lang, TextKey::MinimizeToTrayCheckbox),
                )
                .changed()
            {
                changed = true;
            }
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(self.typo.text(
                    TextRole::LabelSmall,
                    t(lang, TextKey::MinimizeToTrayDesc),
                    self.colors.on_surface_muted,
                ))
                .wrap(),
            );

            ui.add_space(12.0);
            if ui
                .checkbox(
                    &mut self.settings.launch_at_startup,
                    t(lang, TextKey::LaunchAtStartupCheckbox),
                )
                .changed()
            {
                match set_windows_autostart(self.settings.launch_at_startup) {
                    Ok(()) => {
                        changed = true;
                        *toast_out = Some((
                            if self.settings.launch_at_startup {
                                t(lang, TextKey::ToastAutostartEnabled).to_owned()
                            } else {
                                t(lang, TextKey::ToastAutostartDisabled).to_owned()
                            },
                            false,
                        ));
                    }
                    Err(err) => {
                        self.settings.launch_at_startup = is_windows_autostart_enabled();
                        *toast_out = Some((err, true));
                    }
                }
            }
        });

        ui.add_space(12.0);

        // 3. Pencere ve Erişilebilirlik
        settings_card(ui, &self.colors, |ui| {
            ui.label(self.typo.text(
                TextRole::BodyMedium,
                t(lang, TextKey::WindowAccessibilityTitle),
                self.colors.on_surface,
            ));
            ui.add_space(8.0);
            if ui
                .checkbox(
                    &mut self.settings.remember_window_bounds,
                    t(lang, TextKey::RememberBoundsCheckbox),
                )
                .changed()
            {
                changed = true;
            }
            ui.add_space(6.0);
            if ui
                .checkbox(
                    &mut self.settings.reduce_motion,
                    t(lang, TextKey::ReduceMotionCheckbox),
                )
                .changed()
            {
                changed = true;
            }
        });

        changed
    }

    fn render_settings_tab_data_perf(
        &mut self,
        ui: &mut Ui,
        toast_out: &mut Option<(String, bool)>,
    ) -> bool {
        let mut changed = false;
        let lang = self.lang;

        // 1. Gizlilik ve Güvenlik Kontrolleri
        let mut trigger_save_history = false;
        settings_card(ui, &self.colors, |ui| {
            ui.label(self.typo.text(
                TextRole::BodyMedium,
                t(lang, TextKey::PrivacySecurityTitle),
                self.colors.on_surface,
            ));
            ui.add_space(8.0);

            if ui
                .checkbox(
                    &mut self.settings.disable_local_history_cache,
                    t(lang, TextKey::ZeroDiskTraceCheckbox),
                )
                .changed()
            {
                changed = true;
                if self.settings.disable_local_history_cache {
                    self.dirs.clear_local_history_files();
                    *toast_out = Some((
                        t(lang, TextKey::ToastZeroDiskEnabled).to_owned(),
                        false,
                    ));
                } else {
                    trigger_save_history = true;
                    *toast_out = Some((
                        t(lang, TextKey::ToastZeroDiskDisabled).to_owned(),
                        false,
                    ));
                }
            }
            ui.add_space(3.0);
            ui.add(
                egui::Label::new(self.typo.text(
                    TextRole::LabelSmall,
                    t(lang, TextKey::ZeroDiskTraceDesc),
                    self.colors.on_surface_muted,
                ))
                .wrap(),
            );

            ui.add_space(12.0);
            if ui
                .checkbox(
                    &mut self.settings.hide_from_screen_capture,
                    t(lang, TextKey::CaptureProtectionCheckbox),
                )
                .changed()
            {
                changed = true;
                let ok = set_main_window_capture_protection(self.settings.hide_from_screen_capture);
                self.capture_protection_applied = ok;
                *toast_out = Some((
                    if self.settings.hide_from_screen_capture {
                        if ok {
                            t(lang, TextKey::ToastCaptureEnabled).to_owned()
                        } else {
                            t(lang, TextKey::ToastCaptureFailed).to_owned()
                        }
                    } else {
                        t(lang, TextKey::ToastCaptureDisabled).to_owned()
                    },
                    self.settings.hide_from_screen_capture && !ok,
                ));
            }
            ui.add_space(3.0);
            ui.add(
                egui::Label::new(self.typo.text(
                    TextRole::LabelSmall,
                    t(lang, TextKey::CaptureProtectionDesc),
                    self.colors.on_surface_muted,
                ))
                .wrap(),
            );
        });
        if trigger_save_history {
            self.save_history();
        }

        ui.add_space(12.0);

        // 2. İzole Veri Klasörü ve Kalıcı Temizlik
        settings_card(ui, &self.colors, |ui| {
            ui.label(self.typo.text(
                TextRole::BodyMedium,
                t(lang, TextKey::IsolatedDataTitle),
                self.colors.on_surface,
            ));
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(self.typo.text(
                    TextRole::LabelSmall,
                    fmt_location_line(lang, &scrub(&self.dirs.root.to_string_lossy())),
                    self.colors.on_surface_variant,
                ))
                .wrap(),
            );
            let hist_mode = if self.settings.disable_local_history_cache {
                t(lang, TextKey::HistoryRamOnly)
            } else {
                t(lang, TextKey::HistoryDpapiEncrypted)
            };
            ui.label(self.typo.text(
                TextRole::LabelSmall,
                fmt_cache_history_summary(lang, &format_bytes(self.cached_media_bytes), hist_mode),
                self.colors.on_surface_muted,
            ));
            ui.add_space(10.0);
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
            ui.horizontal_wrapped(|ui| {
                if subtle_pill_button(
                    ui,
                    t(lang, TextKey::OpenDataFolderBtn),
                    &self.colors,
                    self.typo,
                    false,
                ) {
                    if let Err(err) = open_folder_in_explorer(&self.dirs.root) {
                        *toast_out = Some((fmt_folder_open_error(lang, &err), true));
                    }
                }
                if subtle_pill_button(
                    ui,
                    t(lang, TextKey::ClearMediaCacheBtn),
                    &self.colors,
                    self.typo,
                    false,
                ) {
                    match self.dirs.clear_media_cache() {
                        Ok(freed) => {
                            self.cached_media_bytes = 0;
                            *toast_out =
                                Some((fmt_cache_cleared(lang, &format_bytes(freed)), false));
                        }
                        Err(err) => {
                            *toast_out =
                                Some((fmt_clear_error(lang, &scrub(&err.to_string())), true));
                        }
                    }
                }
            });

            ui.add_space(10.0);
            if !self.confirm_purge_data {
                if subtle_pill_button(
                    ui,
                    t(lang, TextKey::PurgeAllDataBtn),
                    &self.colors,
                    self.typo,
                    true,
                ) {
                    self.confirm_purge_data = true;
                }
            } else {
                Frame::new()
                    .fill(self.colors.error_container)
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(self.typo.text(
                                TextRole::LabelSmall,
                                t(lang, TextKey::PurgeAllConfirmText),
                                self.colors.on_error_container,
                            ))
                            .wrap(),
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if subtle_pill_button(
                                ui,
                                t(lang, TextKey::PurgeAllConfirmBtn),
                                &self.colors,
                                self.typo,
                                true,
                            ) {
                                let freed = self.dirs.purge_all_local_data().unwrap_or(0);
                                self.chat.clear_all_conversations();
                                self.attachments = AttachmentRegistry::new();
                                self.cached_media_bytes = 0;
                                self.confirm_purge_data = false;
                                *toast_out = Some((
                                    fmt_purge_all_success(lang, &format_bytes(freed)),
                                    false,
                                ));
                            }
                            if subtle_pill_button(
                                ui,
                                t(lang, TextKey::CancelBtn),
                                &self.colors,
                                self.typo,
                                false,
                            ) {
                                self.confirm_purge_data = false;
                            }
                        });
                    });
            }
        });

        ui.add_space(12.0);

        // 3. Performans ve Medya Motoru
        settings_card(ui, &self.colors, |ui| {
            ui.label(self.typo.text(
                TextRole::BodyMedium,
                t(lang, TextKey::PerfMediaEngineTitle),
                self.colors.on_surface,
            ));
            ui.add_space(8.0);
            if ui
                .checkbox(
                    &mut self.settings.auto_native_media_fallback,
                    t(lang, TextKey::NativeHttpsFallbackCheckbox),
                )
                .changed()
            {
                self.media_loader
                    .set_auto_fallback_enabled(self.settings.auto_native_media_fallback);
                changed = true;
            }
            ui.add_space(6.0);
            if ui
                .checkbox(
                    &mut self.settings.show_perf_badge,
                    t(lang, TextKey::ShowPerfBadgeCheckbox),
                )
                .changed()
            {
                changed = true;
            }
        });

        ui.add_space(12.0);

        // 4. Uygulama ve Güvenlik Bilgisi
        settings_card(ui, &self.colors, |ui| {
            ui.label(self.typo.text(
                TextRole::BodyMedium,
                t(lang, TextKey::AppSecuritySummaryTitle),
                self.colors.on_surface,
            ));
            ui.add_space(6.0);
            let gpu_summary = if self.has_wgpu_pipeline && self.gpu_info.hardware_accelerated {
                if self.gpu_info.adapter_name.is_empty() {
                    t(lang, TextKey::GpuWgpuHardware).to_owned()
                } else {
                    format!(
                        "{} · {}",
                        t(lang, TextKey::GpuWgpuHardware),
                        self.gpu_info.summary()
                    )
                }
            } else if self.has_wgpu_pipeline {
                self.gpu_info.summary()
            } else {
                t(lang, TextKey::GpuProceduralMesh).to_owned()
            };
            ui.add(
                egui::Label::new(self.typo.text(
                    TextRole::LabelSmall,
                    fmt_app_security_summary(
                        lang,
                        env!("CARGO_PKG_VERSION"),
                        &gpu_summary,
                        self.synced_cookie_count,
                    ),
                    self.colors.on_surface_muted,
                ))
                .wrap(),
            );
        });

        changed
    }

    /// Global kısayol çakışması veya Windows rezerve kısayol uyarısını uygulama üstünde
    /// kapatılabilir ve "Ayarlar'ı Aç" butonlu belirgin bir bildirim çubuğu olarak çizer.
    fn render_hotkey_alert_banner(&mut self, ctx: &egui::Context) {
        if self.hotkey_banner_dismissed {
            return;
        }
        let alert_text = if let Some(ref reserved_lbl) = self.reserved_hotkey_warning {
            Some(hotkey_reserved_message(self.lang, reserved_lbl))
        } else if let HotkeyRegistrationStatus::Conflict { ref hotkey, .. } = self.hotkey_status {
            Some(hotkey_conflict_message(self.lang, &hotkey.display_label()))
        } else if let HotkeyRegistrationStatus::Reserved(ref hotkey) = self.hotkey_status {
            Some(hotkey_reserved_message(self.lang, &hotkey.display_label()))
        } else {
            None
        };

        let Some(message) = alert_text else {
            return;
        };

        let screen = ctx.content_rect();
        let mut open_settings = false;
        let mut dismiss = false;

        egui::Area::new(egui::Id::unique("gemini_hotkey_conflict_banner"))
            .order(Order::Foreground)
            .anchor(egui::Align2::CENTER_TOP, Vec2::new(0.0, 18.0))
            .show(ctx, |ui| {
                Frame::new()
                    .fill(self.colors.error_container)
                    .stroke(Stroke::new(1.0, self.colors.warning))
                    .corner_radius(CornerRadius::same(18))
                    .shadow(egui::Shadow {
                        offset: [0, 6],
                        blur: 22,
                        spread: 0,
                        color: Color32::from_black_alpha(135),
                    })
                    .inner_margin(Margin::symmetric(16, 10))
                    .show(ui, |ui| {
                        ui.set_max_width((screen.width() - 64.0).clamp(280.0, 740.0));
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(10.0, 6.0);
                            ui.label(self.typo.text_medium(
                                TextRole::BodyMedium,
                                message,
                                self.colors.on_error_container,
                            ));
                            if accent_pill_button(
                                ui,
                                t(self.lang, TextKey::OpenSettingsBtn),
                                &self.colors,
                                self.typo,
                            ) {
                                open_settings = true;
                            }
                            if icon_circle_button(
                                ui,
                                UiIcon::Close,
                                28.0,
                                self.colors.on_error_container,
                                Color32::from_rgba_unmultiplied(255, 255, 255, 26),
                                None,
                                t(self.lang, TextKey::DismissTooltip),
                            )
                            .clicked()
                            {
                                dismiss = true;
                            }
                        });
                    });
            });

        if open_settings {
            self.show_settings = true;
            self.settings_tab = SettingsTab::System;
            self.hotkey_banner_dismissed = true;
        } else if dismiss {
            self.hotkey_banner_dismissed = true;
        }
    }

    fn render_toast(&mut self, ctx: &egui::Context) -> bool {
        let Some(toast) = &self.toast else {
            return false;
        };
        if Instant::now() >= toast.expires_at {
            self.toast = None;
            return false;
        }

        let screen = ctx.content_rect();
        egui::Area::new(egui::Id::unique("gemini_toast_banner"))
            .order(Order::Foreground)
            .anchor(egui::Align2::CENTER_TOP, Vec2::new(0.0, 22.0))
            .show(ctx, |ui| {
                let (bg, fg) = if toast.is_error {
                    (self.colors.error_container, self.colors.on_error_container)
                } else {
                    (self.colors.surface_container_high, self.colors.on_surface)
                };

                Frame::new()
                    .fill(bg)
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(20))
                    .shadow(egui::Shadow {
                        offset: [0, 4],
                        blur: 18,
                        spread: 0,
                        color: Color32::from_black_alpha(110),
                    })
                    .inner_margin(Margin::symmetric(18, 9))
                    .show(ui, |ui| {
                        ui.set_max_width((screen.width() - 64.0).max(200.0));
                        ui.label(self.typo.text(TextRole::BodyMedium, &toast.text, fg));
                    });
            });

        true
    }
}

impl eframe::App for GeminiDesktopApp {
    /// Pencere sistem tepsisinde gizliyken bile `request_repaint()` geldiğinde çağrılır;
    /// böylece tepsi menüsünden "Uygulamayı Aç" / "Tamamen Çıkış Yap" anında işlenir.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.process_tray_and_close_policy(ctx);
        self.drain_all_background_events(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let dt = self.frame_governor.begin_frame();

        // Pencere HWND oluştuğu ilk karede görev çubuğu ve Alt+Tab için 4 renkli Gemini WM_SETICON ata;
        // uygulandıktan sonra tek-seferlik RGBA ikon tamponlarını bellekten serbest bırak.
        if !self.window_icon_guard.is_applied()
            && self.window_icon_guard.apply_to_main_window(
                &self.icon_64_rgba,
                64,
                &self.icon_32_rgba,
                32,
            )
        {
            self.icon_64_rgba.clear();
            self.icon_64_rgba.shrink_to_fit();
            self.icon_32_rgba.clear();
            self.icon_32_rgba.shrink_to_fit();
        }

        // Kullanıcı "Ekran görüntüsü ve kayıttan gizle" ayarını açık bıraktıysa açılışta HWND'ye uygula
        if self.settings.hide_from_screen_capture
            && !self.capture_protection_applied
            && set_main_window_capture_protection(true)
        {
            self.capture_protection_applied = true;
        }

        if self.theme_dirty {
            let (colors, typo) = apply_theme(
                &ctx,
                self.settings.theme,
                self.settings.font_scale,
                self.settings.high_contrast,
            );
            self.colors = colors;
            self.typo = typo;
            self.theme_dirty = false;
        }

        self.handle_global_shortcuts_and_drops(&ctx);
        self.md_cache.prune_expired();

        // Silinen sohbet satırlarının ~240 ms yumuşak kapanma animasyonunu ilerlet
        let (deleting_animating, any_deleted) =
            self.chat
                .step_deleting_animations(dt, self.settings.reduce_motion);
        if any_deleted {
            self.prune_and_restore_textures();
            self.save_history();
        }

        // Eğer aktif sohbetin uzak kimliği varsa, mesajları boşsa ve henüz yükleme isteği yoksa hemen başlat
        if self.chat.active_conversation().should_show_history_loading()
            && self.chat.active_load.is_none()
        {
            let active_id = self.chat.active_conversation_id.clone();
            if let Some((request_id, remote_id)) = self.chat.begin_select_conversation(&active_id) {
                self.last_chat_nav_at = Some(Instant::now());
                self.pending_auth_loss = None;
                self.bridge.send(BridgeCommand::SelectConversation {
                    request_id,
                    remote_id,
                    force_navigate: false,
                });
            }
        }

        // Ertelenmiş yumuşak oturum kaybı doğrulaması: geçiş/yükleme bittikten sonra da
        // kesintisiz >= 2.8 sn doğrulanırsa AuthRequired durumuna geç.
        if let Some((since, ref mut rechecked)) = self.pending_auth_loss {
            if self.chat.active_load.is_some() {
                ctx.request_repaint_after(Duration::from_millis(250));
            } else if since.elapsed() >= Duration::from_millis(1400) && !*rechecked {
                *rechecked = true;
                self.bridge.send(BridgeCommand::SyncAll);
                ctx.request_repaint_after(Duration::from_millis(250));
            } else if since.elapsed()
                >= crate::backend::webview_bridge::AUTH_LOSS_CONFIRM_DURATION
            {
                self.pending_auth_loss = None;
                if self.bridge_status != BridgeStatus::AuthRequired {
                    self.bridge_status = BridgeStatus::AuthRequired;
                    self.models_sync_state = ModelsSyncState::Idle;
                    self.show_toast(t(self.lang, TextKey::ToastAuthRequired), false);
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }

        // Geçmiş sohbet yüklemesi, sayfalama ve model/düşünme teyidi zaman aşımı korumaları
        if let Some((new_req_id, rid, force_navigate)) = self
            .chat
            .check_load_timeout(5.5, t(self.lang, TextKey::HistoryTimeoutError))
        {
            self.bridge.send(BridgeCommand::SelectConversation {
                request_id: new_req_id,
                remote_id: rid,
                force_navigate,
            });
        }
        self.chat.check_load_more_timeout(15.0);

        if let ModelsSyncState::Syncing(started) = self.models_sync_state {
            if started.elapsed().as_secs_f32() >= 10.0 {
                let status_tag = match &self.bridge_status {
                    BridgeStatus::Authenticated => "auth_ok",
                    BridgeStatus::AuthRequired => "auth_req",
                    BridgeStatus::Connecting => "connecting",
                    BridgeStatus::Starting => "starting",
                    BridgeStatus::Unavailable(_) => "unavailable",
                };
                let timeout_diag = match self.lang {
                    Lang::Tr => format!(
                        "stage=timeout (10s) bridge={status_tag} — WebView2 yanıt vermedi"
                    ),
                    Lang::En => format!(
                        "stage=timeout (10s) bridge={status_tag} — WebView2 did not respond"
                    ),
                    Lang::Ru => format!(
                        "stage=timeout (10s) bridge={status_tag} — WebView2 не ответил"
                    ),
                };
                self.models_sync_state = ModelsSyncState::Failed(timeout_diag);
            }
        }
        if let Some((_, requested, started)) = &self.pending_model_switch {
            if started.elapsed().as_secs_f32() >= 7.0 {
                let req = requested.clone();
                self.pending_model_switch = None;
                self.show_toast(
                    fmt_model_switch_failed(self.lang, &req, &self.active_model_name),
                    true,
                );
            }
        }
        if let Some((_, req_lvl, started)) = self.pending_thinking_switch {
            if started.elapsed().as_secs_f32() >= 7.0 {
                self.pending_thinking_switch = None;
                self.show_toast(
                    fmt_thinking_switch_failed(
                        self.lang,
                        req_lvl.title(self.lang),
                        Some(self.settings.thinking_level.title(self.lang)),
                    ),
                    true,
                );
            }
        }

        let active_conv = self.chat.active_conversation();
        let is_welcome_view = active_conv.messages.is_empty()
            && !active_conv.should_show_history_loading()
            && active_conv.load_error.is_none()
            && active_conv.summary.remote_id.is_none();
        let is_generating = self.chat.is_generating();
        let is_thinking = self.chat.is_thinking();
        let col_max_w = self.settings.chat_column_width.max_px();

        let composer_recently_typed = self
            .composer_last_typed_at
            .map(|t| t.elapsed() < Duration::from_millis(1600))
            .unwrap_or(false);
        let composer_active_interaction =
            self.composer_hovered || (self.composer_focused && composer_recently_typed);
        let composer_focused_resting = self.composer_focused && !composer_active_interaction;

        let luma_animating = self.luma_veil.step_with_activity(
            dt,
            is_generating,
            is_thinking,
            composer_active_interaction,
            composer_focused_resting,
            self.settings.luma_veil_intensity,
            self.settings.reduce_motion,
        );
        let welcome_glow_animating =
            self.welcome_glow
                .step(dt, is_welcome_view, self.settings.reduce_motion);

        let mut springs_animating = self
            .sidebar_spring
            .step(dt, self.settings.reduce_motion)
            || deleting_animating
            || self
                .composer_ui
                .step_animations(dt, self.settings.reduce_motion)
            || self
                .sidebar_ui
                .step_animations(dt, self.settings.reduce_motion);
        if self
            .welcome_to_chat
            .step(dt, self.settings.reduce_motion)
        {
            springs_animating = true;
        }
        if self
            .header_title
            .step(dt, self.settings.reduce_motion)
        {
            springs_animating = true;
        }
        let (choreo_animating, completed_exit_switch) =
            self.choreography.step(dt, self.settings.reduce_motion);
        if choreo_animating {
            springs_animating = true;
        }
        if let Some(pending_switch) = completed_exit_switch {
            match pending_switch {
                PendingViewSwitch::Conversation(target_id) => {
                    self.commit_select_conversation(&target_id, 0.0);
                }
                PendingViewSwitch::NewChat => {
                    self.commit_new_chat();
                }
            }
            springs_animating = true;
        }
        let (auto_scroll_animating, snapped_auto_scroll_y) =
            self.auto_scroll.step(dt, self.settings.reduce_motion);
        if auto_scroll_animating {
            springs_animating = true;
        }
        if self.chat.step_message_animations(
            dt,
            self.settings.stream_reveal_speed.multiplier(),
            self.settings.reduce_motion,
        ) {
            springs_animating = true;
        }
        if let Some(lb) = &mut self.lightbox {
            if lb.step_animation(dt, self.settings.reduce_motion) {
                springs_animating = true;
            }
        }
        // Çıkış tamamlandıysa güncel görünüm modunu yeniden değerlendir
        let is_welcome_view = self.is_currently_welcome_view();
        let welcome_opacity = self.choreography.container_opacity();
        let welcome_slide_y = self.choreography.simple_slide_y_px();

        // 1. Sol Menü (Sidebar)
        let sidebar_width = self.sidebar_spring.value;
        let mut sidebar_actions = Vec::new();
        if sidebar_width > 2.0 {
            egui::Panel::left("gemini_sidebar_panel")
                .resizable(false)
                .exact_size(sidebar_width)
                .frame(
                    Frame::new()
                        .fill(self.colors.surface_container_low)
                        .stroke(Stroke::NONE)
                        .inner_margin(Margin::symmetric(12, 10)),
                )
                .show(ui, |ui| {
                    if sidebar_width >= 150.0 {
                        sidebar_actions = render_sidebar(
                            ui,
                            &mut self.chat,
                            &mut self.sidebar_ui,
                            &self.bridge_status,
                            self.user_profile.as_ref(),
                            self.avatar_texture.as_ref(),
                            self.gemini_logo.as_ref(),
                            self.lang,
                            self.settings.theme,
                            &self.colors,
                            self.typo,
                        );
                    }
                });
        }

        // 2. Ana Sohbet Kanvası (`#131314`)
        let mut chat_actions = Vec::new();
        let mut composer_actions = Vec::new();
        let mut open_auth_requested = false;
        let lightbox_open = self.lightbox.is_some();

        egui::CentralPanel::default()
            .frame(Frame::new().fill(self.colors.surface))
            .show(ui, |ui| {
                let main_rect = ui.max_rect();

                // Karşılama mavi arka planı hem açıkken hem sohbete geçerken yumuşakça fade-out olur
                if is_welcome_view || self.welcome_glow.is_visible_or_fading() {
                    self.welcome_glow.paint(
                        ui,
                        main_rect,
                        self.welcome_composer_center_y,
                        self.settings.theme,
                        self.has_wgpu_pipeline,
                    );
                }

                egui::Panel::top("gemini_minimal_top")
                    .resizable(false)
                    .frame(Frame::NONE)
                    .show(ui, |ui| {
                        self.render_minimal_top_bar(ui, is_welcome_view);
                    });

                if is_welcome_view {
                    egui::CentralPanel::default()
                        .frame(Frame::NONE)
                        .show(ui, |ui| {
                            if welcome_opacity < 0.999 {
                                ui.multiply_opacity(welcome_opacity);
                            }
                            let avail_h = ui.available_height();
                            let top_spacer =
                                ((avail_h - 240.0) * 0.42).max(28.0) + welcome_slide_y;
                            ui.add_space(top_spacer);

                            ui.vertical_centered(|ui| {
                                let heading_resp = ui.label(self.typo.text(
                                    TextRole::Display,
                                    t(self.lang, TextKey::WelcomeHeading),
                                    self.colors.on_surface,
                                ));
                                self.last_welcome_heading_center_y = heading_resp.rect.center().y;
                            });

                            ui.add_space(26.0);

                            let models_status = ModelsUiStatus {
                                syncing: matches!(
                                    self.models_sync_state,
                                    ModelsSyncState::Syncing(_)
                                ),
                                sync_error: match &self.models_sync_state {
                                    ModelsSyncState::Failed(msg) => Some(msg.as_str()),
                                    _ => None,
                                },
                                switching_model: self
                                    .pending_model_switch
                                    .as_ref()
                                    .map(|(_, name, _)| name.as_str()),
                                switching_thinking: self.pending_thinking_switch.is_some(),
                                thinking_available: self.thinking_level_available,
                            };
                            let res = render_composer(
                                ui,
                                &mut self.chat.composer_text,
                                &self.chat.composer_attachments,
                                &self.attachments,
                                &mut self.composer_ui,
                                &self.active_model_name,
                                models_status,
                                col_max_w,
                                is_generating,
                                self.settings.send_on_enter,
                                &self.luma_veil,
                                self.has_wgpu_pipeline,
                                self.lang,
                                self.settings.theme,
                                &self.colors,
                                self.typo,
                            );
                            composer_actions = res.actions;
                            self.composer_focused = res.focused;
                            self.composer_hovered = res.hovered;
                            if res.text_changed {
                                self.composer_last_typed_at = Some(Instant::now());
                            }
                            self.last_welcome_composer_top_y = res.card_rect.top();
                            self.last_welcome_composer_height = res.card_rect.height().max(92.0);

                            if main_rect.height() > 10.0 {
                                self.welcome_composer_center_y =
                                    ((res.card_rect.center().y - main_rect.top())
                                        / main_rect.height())
                                    .clamp(0.30, 0.72);
                            }

                            if matches!(self.bridge_status, BridgeStatus::AuthRequired) {
                                ui.add_space(18.0);
                                ui.vertical_centered(|ui| {
                                    let resp = ui
                                        .add(
                                            egui::Label::new(self.typo.text(
                                                TextRole::BodyMedium,
                                                t(self.lang, TextKey::SignInWithGoogleCta),
                                                self.colors.primary,
                                            ))
                                            .sense(Sense::click()),
                                        )
                                        .on_hover_cursor(CursorIcon::PointingHand);
                                    if resp.clicked() {
                                        open_auth_requested = true;
                                    }
                                });
                            }
                        });
                } else {
                    let is_gliding_from_welcome = self.welcome_to_chat.is_active();

                    let dock_resp = egui::Panel::bottom("gemini_composer_dock")
                        .resizable(false)
                        .frame(
                            Frame::new()
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE)
                                .shadow(egui::Shadow::NONE)
                                .inner_margin(Margin {
                                    left: 0,
                                    right: 0,
                                    top: 24,
                                    bottom: 24,
                                }),
                        )
                        .show(ui, |ui| {
                            if is_gliding_from_welcome {
                                // Alt rıhtım kesin son yüksekliğini korur (0 layout sıçraması);
                                // yazma kutusunun kendisi aşağıda ortadan alta pürüzsüz kayarak çizilir.
                                ui.allocate_space(Vec2::new(
                                    ui.available_width(),
                                    self.last_welcome_composer_height.max(106.0),
                                ));
                            } else {
                                let models_status = ModelsUiStatus {
                                    syncing: matches!(
                                        self.models_sync_state,
                                        ModelsSyncState::Syncing(_)
                                    ),
                                    sync_error: match &self.models_sync_state {
                                        ModelsSyncState::Failed(msg) => Some(msg.as_str()),
                                        _ => None,
                                    },
                                    switching_model: self
                                        .pending_model_switch
                                        .as_ref()
                                        .map(|(_, name, _)| name.as_str()),
                                    switching_thinking: self.pending_thinking_switch.is_some(),
                                    thinking_available: self.thinking_level_available,
                                };
                                let res = render_composer(
                                    ui,
                                    &mut self.chat.composer_text,
                                    &self.chat.composer_attachments,
                                    &self.attachments,
                                    &mut self.composer_ui,
                                    &self.active_model_name,
                                    models_status,
                                    col_max_w,
                                    is_generating,
                                    self.settings.send_on_enter,
                                    &self.luma_veil,
                                    self.has_wgpu_pipeline,
                                    self.lang,
                                    self.settings.theme,
                                    &self.colors,
                                    self.typo,
                                );
                                composer_actions = res.actions;
                                self.composer_focused = res.focused;
                                self.composer_hovered = res.hovered;
                                if res.text_changed {
                                    self.composer_last_typed_at = Some(Instant::now());
                                }
                            }
                        });
                    let final_composer_top_y = dock_resp.response.rect.top() + 24.0;

                    // Şeffaf iç panel: arka plandaki welcome_glow sohbete geçerken yumuşakça sönümlenebilir
                    egui::CentralPanel::default()
                        .frame(Frame::NONE)
                        .show(ui, |ui| {
                            chat_actions = render_chat_view(
                                ui,
                                &mut self.chat,
                                &self.attachments,
                                &self.luma_veil,
                                self.has_wgpu_pipeline,
                                &self.md_cache,
                                self.gemini_logo.as_ref(),
                                col_max_w,
                                lightbox_open,
                                &self.choreography,
                                &mut self.auto_scroll,
                                snapped_auto_scroll_y,
                                &mut self.bubble_springs,
                                dt,
                                self.settings.reduce_motion,
                                self.lang,
                                self.settings.theme,
                                &self.colors,
                                self.typo,
                            );
                        });

                    if is_gliding_from_welcome {
                        // 1. "Nereden başlayalım?" başlığı yukarı süzülerek yumuşakça fade-out olur
                        let heading_alpha = self.welcome_to_chat.heading_opacity();
                        if heading_alpha > 0.005 {
                            let h_col = Color32::from_rgba_unmultiplied(
                                self.colors.on_surface.r(),
                                self.colors.on_surface.g(),
                                self.colors.on_surface.b(),
                                (self.colors.on_surface.a() as f32 * heading_alpha).round() as u8,
                            );
                            ui.painter().text(
                                pos2(main_rect.center().x, self.welcome_to_chat.heading_y()),
                                Align2::CENTER_CENTER,
                                t(self.lang, TextKey::WelcomeHeading),
                                self.typo.font_id(TextRole::Display),
                                h_col,
                            );
                        }

                        // 2. Yazma kutusu ekran ortasından alt rıhtıma pürüzsüzce (cubic ease-out) kayar
                        let glide_y = self.welcome_to_chat.composer_top_y(final_composer_top_y);
                        let models_status = ModelsUiStatus {
                            syncing: matches!(self.models_sync_state, ModelsSyncState::Syncing(_)),
                            sync_error: match &self.models_sync_state {
                                ModelsSyncState::Failed(msg) => Some(msg.as_str()),
                                _ => None,
                            },
                            switching_model: self
                                .pending_model_switch
                                .as_ref()
                                .map(|(_, name, _)| name.as_str()),
                            switching_thinking: self.pending_thinking_switch.is_some(),
                            thinking_available: self.thinking_level_available,
                        };
                        egui::Area::new(egui::Id::unique("welcome_glide_composer"))
                            .order(Order::Middle)
                            .fixed_pos(pos2(main_rect.left(), glide_y))
                            .show(&ctx, |ui| {
                                ui.set_width(main_rect.width());
                                let res = render_composer(
                                    ui,
                                    &mut self.chat.composer_text,
                                    &self.chat.composer_attachments,
                                    &self.attachments,
                                    &mut self.composer_ui,
                                    &self.active_model_name,
                                    models_status,
                                    col_max_w,
                                    is_generating,
                                    self.settings.send_on_enter,
                                    &self.luma_veil,
                                    self.has_wgpu_pipeline,
                                    self.lang,
                                    self.settings.theme,
                                    &self.colors,
                                    self.typo,
                                );
                                composer_actions = res.actions;
                                self.composer_focused = res.focused;
                                self.composer_hovered = res.hovered;
                                if res.text_changed {
                                    self.composer_last_typed_at = Some(Instant::now());
                                }
                            });
                    }
                }
            });

        // 3. Composer açılır menüleri (Lightbox açıkken gizli)
        if !lightbox_open && !self.show_settings {
            let models_status = ModelsUiStatus {
                syncing: matches!(self.models_sync_state, ModelsSyncState::Syncing(_)),
                sync_error: match &self.models_sync_state {
                    ModelsSyncState::Failed(msg) => Some(msg.as_str()),
                    _ => None,
                },
                switching_model: self
                    .pending_model_switch
                    .as_ref()
                    .map(|(_, name, _)| name.as_str()),
                switching_thinking: self.pending_thinking_switch.is_some(),
                thinking_available: self.thinking_level_available,
            };
            render_composer_popovers(
                &ctx,
                &mut self.composer_ui,
                &self.live_models,
                &self.active_model_name,
                self.settings.thinking_level,
                models_status,
                self.lang,
                &self.colors,
                self.typo,
                &mut composer_actions,
            );
        }

        if open_auth_requested {
            self.bridge.send(BridgeCommand::SetAuthWindowVisible(true));
        }

        // 4. Sidebar aksiyonları
        for act in sidebar_actions {
            match act {
                SidebarAction::NewChat => self.request_new_chat(),
                SidebarAction::SelectConversation(id) => self.request_select_conversation(id),
                SidebarAction::TogglePin(id) => {
                    self.chat.toggle_pin(&id);
                    self.save_history();
                }
                SidebarAction::DeleteConversation(id) => {
                    if let Some(remote_id) = self.chat.begin_delete_conversation(&id) {
                        self.bridge
                            .send(BridgeCommand::DeleteConversation { remote_id });
                    }
                    self.save_history();
                    ctx.request_repaint();
                }
                SidebarAction::LoadMoreConversations => {
                    if let Some(request_id) = self.chat.begin_load_more_conversations() {
                        self.bridge
                            .send(BridgeCommand::LoadMoreConversations { request_id });
                    }
                }
                SidebarAction::OpenSettings => {
                    self.show_settings = true;
                }
                SidebarAction::ToggleAuthWindow => {
                    let next = !self.auth_window_visible;
                    self.bridge.send(BridgeCommand::SetAuthWindowVisible(next));
                }
                SidebarAction::SyncAll => {
                    self.chat.reset_pagination_state();
                    self.models_sync_state = ModelsSyncState::Syncing(Instant::now());
                    self.bridge.send(BridgeCommand::SyncAll);
                    self.bridge.send(BridgeCommand::RefreshModels);
                    self.show_toast(t(self.lang, TextKey::ToastSyncingAll), false);
                }
                SidebarAction::CollapseSidebar => self.toggle_sidebar(),
            }
        }

        // 5. Composer aksiyonları
        for act in composer_actions {
            match act {
                ComposerAction::SendMessage => self.submit_prompt(None),
                ComposerAction::StopGeneration => {
                    self.bridge.send(BridgeCommand::StopGeneration);
                    self.chat.stop_active_stream();
                }
                ComposerAction::OpenFilePicker => self.spawn_file_picker(&ctx),
                ComposerAction::PasteFromClipboard => {
                    self.spawn_clipboard_image_paste(&ctx, false);
                }
                ComposerAction::RemoveAttachment(id) => {
                    self.chat.composer_attachments.retain(|x| *x != id);
                    self.attachments.remove(id);
                }
                ComposerAction::RetryAttachment(id) => {
                    if let Some(source) = self.attachments.reset_for_retry(id) {
                        self.media_loader.enqueue(id, source);
                    }
                }
                ComposerAction::OpenLightbox {
                    attachments,
                    selected,
                } => {
                    self.composer_ui.plus_menu_open = false;
                    self.composer_ui.model_menu_open = false;
                    self.lightbox = Some(LightboxState::open(attachments, selected));
                }
                ComposerAction::SelectLiveModel(model_name) => {
                    // Körü körüne güncelleme yok: WebView2 DOM teyidi (readback) beklenir!
                    self.next_control_request_id = self.next_control_request_id.wrapping_add(1);
                    let request_id = self.next_control_request_id;
                    self.pending_model_switch = Some((request_id, model_name.clone(), Instant::now()));
                    self.bridge.send(BridgeCommand::SelectModel {
                        request_id,
                        model_name,
                    });
                }
                ComposerAction::SelectThinkingLevel(level) => {
                    // Körü körüne güncelleme yok: WebView2 alt menü teyidi (readback) beklenir!
                    self.next_control_request_id = self.next_control_request_id.wrapping_add(1);
                    let request_id = self.next_control_request_id;
                    self.pending_thinking_switch = Some((request_id, level, Instant::now()));
                    self.bridge
                        .send(BridgeCommand::SelectThinkingLevel { request_id, level });
                }
                ComposerAction::RefreshLiveModels => {
                    self.models_sync_state = ModelsSyncState::Syncing(Instant::now());
                    self.bridge.send(BridgeCommand::RefreshModels);
                }
            }
        }

        // 6. Tam ekran opak Lightbox (en üst katman)
        if let Some(mut lb) = self.lightbox.take() {
            let keep_open = render_lightbox(
                &ctx,
                &mut lb,
                &self.attachments,
                self.lang,
                &self.colors,
                self.typo,
                &mut chat_actions,
            );
            if keep_open {
                self.lightbox = Some(lb);
            }
        }

        // 7. Chat & Lightbox aksiyonları
        for act in chat_actions {
            match act {
                ChatViewAction::CopyText(text) => {
                    let msg = t(self.lang, TextKey::ToastResponseCopied);
                    self.copy_text_to_clipboard(&ctx, text, msg);
                }
                ChatViewAction::Markdown(MarkdownAction::CopyCode { block_key, code }) => {
                    self.md_cache.mark_copied(block_key);
                    let msg = t(self.lang, TextKey::ToastCodeCopied);
                    self.copy_text_to_clipboard(&ctx, code, msg);
                }
                ChatViewAction::Markdown(MarkdownAction::OpenUrl(url)) => {
                    if is_safe_external_url(&url) {
                        ctx.open_url(egui::OpenUrl::new_tab(url));
                    } else {
                        self.show_toast(t(self.lang, TextKey::ToastUnsafeLinkBlocked), true);
                    }
                }
                ChatViewAction::RetryAttachment(id) => {
                    if let Some(source) = self.attachments.reset_for_retry(id) {
                        self.media_loader.enqueue(id, source);
                    }
                }
                ChatViewAction::RetryLoadHistory => {
                    if let Some((request_id, remote_id)) =
                        self.chat.manual_retry_active_conversation()
                    {
                        self.auto_scroll.cancel();
                        self.choreography
                            .begin_simple_fade_in(0.18, self.settings.reduce_motion);
                        self.bridge.send(BridgeCommand::SelectConversation {
                            request_id,
                            remote_id,
                            force_navigate: true,
                        });
                    }
                }
                ChatViewAction::OpenLightbox {
                    attachments,
                    selected,
                } => {
                    self.composer_ui.plus_menu_open = false;
                    self.composer_ui.model_menu_open = false;
                    self.lightbox = Some(LightboxState::open(attachments, selected));
                }
                ChatViewAction::SaveAttachmentToDisk(id) => {
                    self.spawn_save_attachment(id, &ctx);
                }
                ChatViewAction::CopyAttachmentToClipboard(id) => {
                    self.copy_attachment_image(id);
                }
            }
        }

        // 8. Dosya sürükle-bırak katmanı
        let hovered_count = ctx.input(|i| i.raw.hovered_files.len());
        if hovered_count > 0 && self.lightbox.is_none() {
            render_drag_drop_overlay(&ctx, self.lang, &self.colors, self.typo, hovered_count);
        }

        // 9. Modern Sekmeli Ayarlar modalı, Kısayol Çakışma Uyarısı & Toast bildirimleri
        if self.show_settings {
            self.render_modern_settings_modal(&ctx);
        } else {
            self.render_hotkey_alert_banner(&ctx);
        }
        let toast_active = self.render_toast(&ctx);

        // 10. Sıkı Idle-Sleep Frame Yöneticisi — tüm aksiyonlar işlendikten SONRA güncel durumu ölçer
        // Böylece sohbet tıklaması / silme / geçiş başlangıcında asla ilk kare kaçırılmaz,
        // animasyonlar ve akış tamponu bitince anında 0 FPS uyku moduna geçer.
        let is_history_loading_now = self.chat.active_conversation().should_show_history_loading();
        let activity = FrameActivity {
            streaming: self.chat.is_streaming() || self.chat.any_reveal_animating(),
            thinking: self.chat.is_thinking(),
            luma_veil_animating: luma_animating
                || welcome_glow_animating
                || is_history_loading_now,
            springs_animating: springs_animating
                || self.choreography.is_active()
                || self.auto_scroll.is_active()
                || self.bubble_springs.is_active()
                || self.welcome_to_chat.is_active()
                || self.header_title.is_active()
                || self.chat.has_deleting_conversations()
                || self.composer_ui.is_animating()
                || self.sidebar_ui.is_animating(),
            media_spinners_active: self.attachments.any_loading()
                || self.chat.loading_more_conversations
                || self.pending_model_switch.is_some()
                || self.pending_thinking_switch.is_some()
                || (self.composer_ui.model_menu_open
                    && matches!(self.models_sync_state, ModelsSyncState::Syncing(_))),
            toast_active: toast_active || self.md_cache.any_copy_feedback_active(),
        };
        self.frame_governor.end_frame(&ctx, activity);
    }

    fn on_exit(&mut self) {
        self.save_settings();
        self.save_history();
        self.cookie_vault.clear();
        self.bridge.shutdown();
        self.tray.shutdown();
    }
}

fn settings_card(ui: &mut Ui, colors: &Md3Colors, body: impl FnOnce(&mut Ui)) {
    let card_w = ui.available_width().max(200.0);
    let inner_w = (card_w - 32.0).max(168.0);
    Frame::new()
        .fill(colors.surface)
        .stroke(Stroke::new(1.0, colors.outline_variant))
        .corner_radius(CornerRadius::same(16))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.set_width(inner_w);
                ui.set_max_width(inner_w);
                body(ui);
            });
        });
}

fn accent_pill_button(ui: &mut Ui, label: &str, colors: &Md3Colors, typo: Md3Typography) -> bool {
    let btn = egui::Button::new(typo.text_bold(TextRole::BodyMedium, label, colors.on_primary))
        .fill(colors.primary)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(18))
        .min_size(Vec2::new(0.0, 34.0));
    ui.add(btn).on_hover_cursor(CursorIcon::PointingHand).clicked()
}

fn subtle_pill_button(
    ui: &mut Ui,
    label: &str,
    colors: &Md3Colors,
    typo: Md3Typography,
    danger: bool,
) -> bool {
    let (bg, fg) = if danger {
        (colors.error_container, colors.on_error_container)
    } else {
        (colors.surface_container_high, colors.on_surface)
    };
    let btn = egui::Button::new(typo.text_medium(TextRole::BodyMedium, label, fg))
        .fill(bg)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(18))
        .min_size(Vec2::new(0.0, 34.0));
    ui.add(btn).on_hover_cursor(CursorIcon::PointingHand).clicked()
}

fn choice_pill(
    ui: &mut Ui,
    label: &str,
    selected: bool,
    colors: &Md3Colors,
    typo: Md3Typography,
) -> bool {
    let (bg, fg) = if selected {
        (colors.primary, colors.on_primary)
    } else {
        (colors.surface_container_high, colors.on_surface_variant)
    };
    let btn = egui::Button::new(typo.text_medium(TextRole::LabelSmall, label, fg))
        .fill(bg)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(14))
        .min_size(Vec2::new(78.0, 30.0));
    ui.add(btn).on_hover_cursor(CursorIcon::PointingHand).clicked()
}

fn is_supported_image_path(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico"
            )
        })
        .unwrap_or(false)
}
