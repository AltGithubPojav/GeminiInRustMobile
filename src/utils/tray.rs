//! Yerel Windows Sistem Tepsisi (System Tray), canlı çoklu dil bağlam menüsü,
//! sistem genelinde global kısayol (`RegisterHotKey` + `MOD_NOREPEAT`),
//! Windows rezerve kısayol koruması, çakışma bildirimi (balloon), pencere öne getirme
//! ve Windows ile otomatik başlatma (`HKCU\...\Run`) yardımcıları.
//!
//! Sıfır dış bağımlılıkla doğrudan Win32 `Shell_NotifyIconW`, `RegisterHotKey`
//! ve `CreateIconIndirect` kullanır; asla düşük seviye klavye kancası (`WH_KEYBOARD_LL`)
//! kurmaz ve işletim sistemi rezerve kısayollarını gasp etmez.

use crate::utils::i18n::{t, Lang, TextKey};
use crossbeam_channel::{unbounded, Receiver, Sender};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

// Yaygın Win32 sanal tuş kodları (platformdan bağımsız test edilebilir)
pub const VK_TAB_CODE: u32 = 0x09;
pub const VK_ESCAPE_CODE: u32 = 0x1B;
pub const VK_SPACE_CODE: u32 = 0x20;
pub const VK_SNAPSHOT_CODE: u32 = 0x2C; // PrintScreen
pub const VK_DELETE_CODE: u32 = 0x2E;
pub const VK_F1_CODE: u32 = 0x70;
pub const VK_F4_CODE: u32 = 0x73;
pub const VK_F12_CODE: u32 = 0x7B;

/// Sistem genelinde pencereyi çağırmak için kullanılan global kısayol tanımı.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalHotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    /// Win32 Virtual-Key kodu (ör. `0x20` = Space, `0x47` = 'G', `0x70..=0x7B` = F1..F12).
    pub key_code: u32,
}

impl Default for GlobalHotkey {
    fn default() -> Self {
        Self::alt_space()
    }
}

/// Global kısayol doğrulama hataları.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyValidationError {
    /// Ctrl, Alt veya Win değiştirici tuşlarından en az biri gereklidir.
    MissingModifier,
    /// Windows çekirdeği veya kabuğu tarafından rezerve edilmiş kısayol.
    WindowsReserved(String),
}

/// Win32 `RegisterHotKey` kayıt sonucu.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum HotkeyRegistrationStatus {
    #[default]
    Disabled,
    Registered(GlobalHotkey),
    /// Başka bir uygulama bu kısayolu halihazırda kullanıyor (`ERROR_HOTKEY_ALREADY_REGISTERED` / 1409 vb.).
    Conflict {
        hotkey: GlobalHotkey,
        win32_code: u32,
    },
    /// Kısayol Windows tarafından rezerve edildiği için kayıt reddedildi.
    Reserved(GlobalHotkey),
}

impl GlobalHotkey {
    pub const fn alt_space() -> Self {
        Self {
            ctrl: false,
            alt: true,
            shift: false,
            win: false,
            key_code: VK_SPACE_CODE,
        }
    }

    pub const fn ctrl_shift_g() -> Self {
        Self {
            ctrl: true,
            alt: false,
            shift: true,
            win: false,
            key_code: b'G' as u32,
        }
    }

    pub const fn alt_shift_g() -> Self {
        Self {
            ctrl: false,
            alt: true,
            shift: true,
            win: false,
            key_code: b'G' as u32,
        }
    }

    pub const fn ctrl_alt_g() -> Self {
        Self {
            ctrl: true,
            alt: true,
            shift: false,
            win: false,
            key_code: b'G' as u32,
        }
    }

    /// Ayarlar'da tek tıkla seçilebilen güvenli kısayol önayarları.
    pub fn safe_presets() -> [Self; 4] {
        [
            Self::alt_space(),
            Self::ctrl_shift_g(),
            Self::alt_shift_g(),
            Self::ctrl_alt_g(),
        ]
    }

    /// Kullanıcıya gösterilen okunaklı etiket (ör. `"Alt+Space"`, `"Ctrl+Shift+G"`).
    pub fn display_label(&self) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(5);
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.win {
            parts.push("Win");
        }
        let key_name = vk_code_name(self.key_code);
        let mut out = parts.join("+");
        if !out.is_empty() {
            out.push('+');
        }
        out.push_str(&key_name);
        out
    }

    /// Windows çekirdeğine ve kabuğuna ait rezerve kısayolları kesin olarak tespit eder.
    /// Bu kısayollar asla düşük seviye hook ile gasp edilmez ve `RegisterHotKey` çağrısından önce reddedilir.
    pub fn is_windows_reserved(&self) -> bool {
        let vk = self.key_code;

        // PrintScreen veya çıplak F12 (Windows hata ayıklayıcı rezerve tuşu)
        if vk == VK_SNAPSHOT_CODE {
            return true;
        }
        if vk == VK_F12_CODE && !self.ctrl && !self.alt && !self.shift && !self.win {
            return true;
        }

        // Alt+Tab, Alt+Shift+Tab, Alt+F4, Alt+Esc (pencere geçişi / kapatma)
        if self.alt && !self.ctrl && !self.win && matches!(vk, VK_TAB_CODE | VK_F4_CODE | VK_ESCAPE_CODE)
        {
            return true;
        }

        // Ctrl+Alt+Del (Güvenli Dikkat Dizisi / SAS)
        if self.ctrl && self.alt && vk == VK_DELETE_CODE {
            return true;
        }

        // Ctrl+Esc (Başlat) ve Ctrl+Shift+Esc (Görev Yöneticisi)
        if self.ctrl && !self.alt && !self.win && vk == VK_ESCAPE_CODE {
            return true;
        }

        // Windows kabuğu (Explorer / Shell) çekirdek Win+* kısayolları
        if self.win {
            let shell_reserved_keys: &[u32] = &[
                b'L' as u32, // Ekranı kilitle
                b'D' as u32, // Masaüstünü göster
                b'E' as u32, // Dosya Gezgini
                b'R' as u32, // Çalıştır
                b'I' as u32, // Windows Ayarları
                b'S' as u32, // Windows Arama / Win+Shift+S Ekran Alıntısı
                b'X' as u32, // Hızlı Bağlantı menüsü
                b'V' as u32, // Pano geçmişi
                b'G' as u32, // Xbox Game Bar
                b'P' as u32, // Ekran yansıtma
                b'A' as u32, // Hızlı ayarlar
                b'N' as u32, // Bildirim merkezi
                b'M' as u32, // Tümünü simge durumuna küçült
                VK_TAB_CODE, // Görev Görünümü
                VK_SPACE_CODE, // Klavye dili değiştir
            ];
            if shell_reserved_keys.contains(&vk) {
                return true;
            }
        }

        false
    }

    /// Kısayolun güvenli ve kaydedilebilir olduğunu doğrular.
    pub fn validate(&self) -> Result<(), HotkeyValidationError> {
        if self.is_windows_reserved() {
            return Err(HotkeyValidationError::WindowsReserved(self.display_label()));
        }
        // Düz harf yazmayı engellememek için en az Ctrl, Alt veya Win gerekir
        if !self.ctrl && !self.alt && !self.win {
            return Err(HotkeyValidationError::MissingModifier);
        }
        if self.key_code == 0 {
            return Err(HotkeyValidationError::MissingModifier);
        }
        Ok(())
    }

    /// `egui` tuş olayından `GlobalHotkey` üretir (özel kısayol kaydedicisi için).
    pub fn from_egui_key(modifiers: egui::Modifiers, key: egui::Key) -> Option<Self> {
        let vk = egui_key_to_vk(key)?;
        Some(Self {
            ctrl: modifiers.ctrl,
            alt: modifiers.alt,
            shift: modifiers.shift,
            win: modifiers.mac_cmd,
            key_code: vk,
        })
    }
}

fn vk_code_name(vk: u32) -> String {
    match vk {
        VK_SPACE_CODE => "Space".to_owned(),
        VK_TAB_CODE => "Tab".to_owned(),
        VK_ESCAPE_CODE => "Esc".to_owned(),
        VK_DELETE_CODE => "Del".to_owned(),
        VK_SNAPSHOT_CODE => "PrtSc".to_owned(),
        0x30..=0x39 => ((vk as u8) as char).to_string(),
        0x41..=0x5A => ((vk as u8) as char).to_string(),
        VK_F1_CODE..=VK_F12_CODE => format!("F{}", vk - VK_F1_CODE + 1),
        other => format!("Key(0x{other:02X})"),
    }
}

fn egui_key_to_vk(key: egui::Key) -> Option<u32> {
    use egui::Key;
    Some(match key {
        Key::Space => VK_SPACE_CODE,
        Key::Tab => VK_TAB_CODE,
        Key::Escape => VK_ESCAPE_CODE,
        Key::Delete => VK_DELETE_CODE,
        Key::A => b'A' as u32,
        Key::B => b'B' as u32,
        Key::C => b'C' as u32,
        Key::D => b'D' as u32,
        Key::E => b'E' as u32,
        Key::F => b'F' as u32,
        Key::G => b'G' as u32,
        Key::H => b'H' as u32,
        Key::I => b'I' as u32,
        Key::J => b'J' as u32,
        Key::K => b'K' as u32,
        Key::L => b'L' as u32,
        Key::M => b'M' as u32,
        Key::N => b'N' as u32,
        Key::O => b'O' as u32,
        Key::P => b'P' as u32,
        Key::Q => b'Q' as u32,
        Key::R => b'R' as u32,
        Key::S => b'S' as u32,
        Key::T => b'T' as u32,
        Key::U => b'U' as u32,
        Key::V => b'V' as u32,
        Key::W => b'W' as u32,
        Key::X => b'X' as u32,
        Key::Y => b'Y' as u32,
        Key::Z => b'Z' as u32,
        Key::Num0 => b'0' as u32,
        Key::Num1 => b'1' as u32,
        Key::Num2 => b'2' as u32,
        Key::Num3 => b'3' as u32,
        Key::Num4 => b'4' as u32,
        Key::Num5 => b'5' as u32,
        Key::Num6 => b'6' as u32,
        Key::Num7 => b'7' as u32,
        Key::Num8 => b'8' as u32,
        Key::Num9 => b'9' as u32,
        Key::F1 => VK_F1_CODE,
        Key::F2 => VK_F1_CODE + 1,
        Key::F3 => VK_F1_CODE + 2,
        Key::F4 => VK_F4_CODE,
        Key::F5 => VK_F1_CODE + 4,
        Key::F6 => VK_F1_CODE + 5,
        Key::F7 => VK_F1_CODE + 6,
        Key::F8 => VK_F1_CODE + 7,
        Key::F9 => VK_F1_CODE + 8,
        Key::F10 => VK_F1_CODE + 9,
        Key::F11 => VK_F1_CODE + 10,
        Key::F12 => VK_F12_CODE,
        _ => return None,
    })
}

/// Sistem tepsisi sağ tık menüsü ve ipucu metinleri (dil değişince anında güncellenir).
#[derive(Debug, Clone)]
pub struct TrayMenuLabels {
    pub open_app: String,
    pub new_chat: String,
    pub settings: String,
    pub quit: String,
    pub tooltip: String,
}

impl TrayMenuLabels {
    pub fn for_lang(lang: Lang) -> Self {
        Self {
            open_app: t(lang, TextKey::TrayOpenApp).to_owned(),
            new_chat: t(lang, TextKey::TrayNewChat).to_owned(),
            settings: t(lang, TextKey::TraySettings).to_owned(),
            quit: t(lang, TextKey::TrayQuitCompletely).to_owned(),
            tooltip: t(lang, TextKey::TrayTooltip).to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayAction {
    ShowWindow,
    NewChat,
    OpenSettings,
    QuitCompletely,
    GlobalHotkeyPressed,
    HotkeyStatusChanged(HotkeyRegistrationStatus),
}

enum TrayCommand {
    UpdateLabels(TrayMenuLabels),
    ApplyHotkey {
        enabled: bool,
        hotkey: GlobalHotkey,
    },
    ShowBalloon {
        title: String,
        body: String,
        is_warning: bool,
    },
}

pub struct SystemTrayHandle {
    rx: Receiver<TrayAction>,
    cmd_tx: Sender<TrayCommand>,
    tray_hwnd: Arc<AtomicIsize>,
    worker: Option<JoinHandle<()>>,
}

impl SystemTrayHandle {
    /// Yüksek çözünürlüklü RGBA ikon verisinden sistem tepsisi simgesini ve global kısayol
    /// dinleyicisini başlatır.
    pub fn start(
        icon_rgba: Vec<u8>,
        icon_w: u32,
        icon_h: u32,
        initial_labels: TrayMenuLabels,
        initial_hotkey_enabled: bool,
        initial_hotkey: GlobalHotkey,
        egui_ctx: egui::Context,
    ) -> Self {
        let (tx, rx) = unbounded();
        let (cmd_tx, cmd_rx) = unbounded();
        let tray_hwnd = Arc::new(AtomicIsize::new(0));
        let hwnd_ref = Arc::clone(&tray_hwnd);

        let worker = thread::Builder::new()
            .name("gemini-system-tray".to_owned())
            .spawn(move || {
                #[cfg(windows)]
                win_tray::run_tray_loop(
                    icon_rgba,
                    icon_w,
                    icon_h,
                    initial_labels,
                    initial_hotkey_enabled,
                    initial_hotkey,
                    tx,
                    cmd_rx,
                    egui_ctx,
                    hwnd_ref,
                );

                #[cfg(not(windows))]
                {
                    let _ = (
                        icon_rgba,
                        icon_w,
                        icon_h,
                        initial_labels,
                        initial_hotkey_enabled,
                        initial_hotkey,
                        tx,
                        cmd_rx,
                        egui_ctx,
                        hwnd_ref,
                    );
                }
            })
            .ok();

        Self {
            rx,
            cmd_tx,
            tray_hwnd,
            worker,
        }
    }

    pub fn drain_actions(&self) -> Vec<TrayAction> {
        let mut out = Vec::new();
        while let Ok(act) = self.rx.try_recv() {
            out.push(act);
        }
        out
    }

    /// Dil değiştiğinde sistem tepsisi sağ tık menüsü etiketlerini yeniden başlatmadan günceller.
    pub fn update_language(&self, lang: Lang) {
        let _ = self
            .cmd_tx
            .send(TrayCommand::UpdateLabels(TrayMenuLabels::for_lang(lang)));
        self.wake_tray_thread();
    }

    /// Global kısayolu canlı olarak kaydeder, günceller veya devre dışı bırakır.
    pub fn apply_hotkey(&self, enabled: bool, hotkey: GlobalHotkey) {
        let _ = self
            .cmd_tx
            .send(TrayCommand::ApplyHotkey { enabled, hotkey });
        self.wake_tray_thread();
    }

    /// Pencere tepside gizliyken açılışta kısayol çakışması gibi kritik durumlar için
    /// Windows sistem tepsisi balon bildirimi (`Shell_NotifyIconW` / `NIF_INFO`) gösterir.
    pub fn show_balloon_notification(&self, title: String, body: String, is_warning: bool) {
        let _ = self.cmd_tx.send(TrayCommand::ShowBalloon {
            title,
            body,
            is_warning,
        });
        self.wake_tray_thread();
    }

    fn wake_tray_thread(&self) {
        #[cfg(windows)]
        {
            let raw = self.tray_hwnd.load(Ordering::Acquire);
            if raw != 0 {
                use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
                use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(raw as *mut core::ffi::c_void)),
                        win_tray::WM_TRAY_CMD,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }
    }

    /// Tepsi ikonunu ve global kısayol kaydını temizce kaldırıp iş parçacığını sonlandırır.
    pub fn shutdown(&mut self) {
        #[cfg(windows)]
        {
            let raw = self.tray_hwnd.swap(0, Ordering::AcqRel);
            if raw != 0 {
                use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
                use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(raw as *mut core::ffi::c_void)),
                        WM_CLOSE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SystemTrayHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Ana uygulama penceresine atanan `ICON_BIG` (64×64) ve `ICON_SMALL` (32×32) Win32 simge tutucusu.
/// Görev çubuğu ve Alt+Tab ekranında orijinal 4 renkli Gemini logosunun zorla görünmesini garanti eder.
#[derive(Default)]
pub struct WindowIconGuard {
    #[cfg(windows)]
    big_icon: isize,
    #[cfg(windows)]
    small_icon: isize,
    applied: bool,
}

impl WindowIconGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_applied(&self) -> bool {
        self.applied
    }

    /// Ana `"Gemini Desktop"` penceresi oluştuğu anda `WM_SETICON` (`ICON_BIG`, `ICON_SMALL`)
    /// ve sınıf simgesini (`GCLP_HICON`, `GCLP_HICONSM`) 4 renkli Gemini SVG simgesiyle zorla atar.
    pub fn apply_to_main_window(
        &mut self,
        big_rgba: &[u8],
        big_side: u32,
        small_rgba: &[u8],
        small_side: u32,
    ) -> bool {
        if self.applied {
            return true;
        }
        #[cfg(windows)]
        {
            if let Some((big, small)) =
                win_tray::apply_wm_seticon_to_main_window(big_rgba, big_side, small_rgba, small_side)
            {
                self.big_icon = big;
                self.small_icon = small;
                self.applied = true;
                return true;
            }
            false
        }
        #[cfg(not(windows))]
        {
            let _ = (big_rgba, big_side, small_rgba, small_side);
            self.applied = true;
            true
        }
    }
}

impl Drop for WindowIconGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};
            unsafe {
                if self.big_icon != 0 {
                    let _ = DestroyIcon(HICON(self.big_icon as *mut core::ffi::c_void));
                    self.big_icon = 0;
                }
                if self.small_icon != 0 {
                    let _ = DestroyIcon(HICON(self.small_icon as *mut core::ffi::c_void));
                    self.small_icon = 0;
                }
            }
        }
    }
}

/// Ana `"Gemini Desktop"` penceresinin şu anda görünür, simge durumunda değil ve
/// ön planda (odakta) olup olmadığını kontrol eder.
pub fn is_main_window_visible_and_focused() -> bool {
    #[cfg(windows)]
    {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            FindWindowW, GetForegroundWindow, IsIconic, IsWindowVisible,
        };
        unsafe {
            let Ok(hwnd) = FindWindowW(None, w!("Gemini Desktop")) else {
                return false;
            };
            if hwnd.is_invalid() {
                return false;
            }
            IsWindowVisible(hwnd).as_bool()
                && !IsIconic(hwnd).as_bool()
                && GetForegroundWindow() == hwnd
        }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Ana `"Gemini Desktop"` penceresinin şu anda gizli veya simge durumunda olup olmadığını kontrol eder.
pub fn is_main_window_hidden_or_minimized() -> bool {
    #[cfg(windows)]
    {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, IsIconic, IsWindowVisible};
        unsafe {
            let Ok(hwnd) = FindWindowW(None, w!("Gemini Desktop")) else {
                return true;
            };
            if hwnd.is_invalid() {
                return true;
            }
            !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool()
        }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Ana "Gemini Desktop" penceresini gizliyken, simge durumundayken veya başka bir
/// uygulamanın arkasındayken güvenilir biçimde öne getirip odak verir.
pub fn restore_and_focus_main_window() {
    #[cfg(windows)]
    {
        use windows::core::w;
        use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        use windows::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, FindWindowW, GetForegroundWindow, GetWindowThreadProcessId,
            IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
        };
        unsafe {
            if let Ok(hwnd) = FindWindowW(None, w!("Gemini Desktop")) {
                if !hwnd.is_invalid() {
                    let fg = GetForegroundWindow();
                    let fg_tid = if !fg.is_invalid() {
                        GetWindowThreadProcessId(fg, None)
                    } else {
                        0
                    };
                    let cur_tid = GetCurrentThreadId();
                    let attached = fg_tid != 0 && fg_tid != cur_tid
                        && AttachThreadInput(cur_tid, fg_tid, true).as_bool();

                    let _ = ShowWindow(hwnd, SW_SHOW);
                    if IsIconic(hwnd).as_bool() {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                    }
                    let _ = BringWindowToTop(hwnd);
                    let _ = SetForegroundWindow(hwnd);

                    if attached {
                        let _ = AttachThreadInput(cur_tid, fg_tid, false);
                    }
                }
            }
        }
    }
}

/// Win32 `SetWindowDisplayAffinity` kullanarak uygulama penceresini ekran görüntüsü
/// ve ekran kaydı araçlarına (`WDA_EXCLUDEFROMCAPTURE`) karşı gizler veya görünür yapar.
pub fn set_main_window_capture_protection(exclude_from_capture: bool) -> bool {
    #[cfg(windows)]
    {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            FindWindowW, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
        };
        unsafe {
            let Ok(hwnd) = FindWindowW(None, w!("Gemini Desktop")) else {
                return false;
            };
            if hwnd.is_invalid() {
                return false;
            }
            let affinity = if exclude_from_capture {
                WDA_EXCLUDEFROMCAPTURE
            } else {
                WDA_NONE
            };
            SetWindowDisplayAffinity(hwnd, affinity).is_ok()
        }
    }
    #[cfg(not(windows))]
    {
        let _ = exclude_from_capture;
        false
    }
}

/// Ana "Gemini Desktop" penceresi tepside gizliyken bile `WM_CLOSE` ile döngüyü anında uyandırır.
fn post_close_to_main_window() {
    #[cfg(windows)]
    {
        use windows::core::w;
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_CLOSE};
        unsafe {
            if let Ok(hwnd) = FindWindowW(None, w!("Gemini Desktop")) {
                if !hwnd.is_invalid() {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
}

/// `%LOCALAPPDATA%\gemini-desktop` veya herhangi bir dizini Windows Gezgini'nde açar.
pub fn open_folder_in_explorer(path: &std::path::Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        std::process::Command::new("explorer.exe")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("Windows only".to_owned())
    }
}

/// Windows başlangıcında otomatik başlatma (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`)
/// anahtarının şu an kayıtlı olup olmadığını sorgular.
pub fn is_windows_autostart_enabled() -> bool {
    #[cfg(windows)]
    {
        use windows::core::w;
        use windows::Win32::System::Registry::{
            RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
        };
        unsafe {
            let mut key = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
                Some(0),
                KEY_READ,
                &mut key,
            )
            .is_err()
            {
                return false;
            }
            let exists = RegQueryValueExW(key, w!("GeminiDesktop"), None, None, None, None).is_ok();
            let _ = RegCloseKey(key);
            exists
        }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Windows ile otomatik başlatma kaydını güvenli biçimde ekler veya kaldırır.
pub fn set_windows_autostart(enabled: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        use windows::core::w;
        use windows::Win32::System::Registry::{
            RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
            KEY_WRITE, REG_SZ,
        };
        unsafe {
            let mut key = HKEY::default();
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
                Some(0),
                KEY_WRITE,
                &mut key,
            )
            .ok()
            .map_err(|e| format!("Registry error: {e}"))?;

            let result = if enabled {
                let exe =
                    std::env::current_exe().map_err(|e| format!("Executable path error: {e}"))?;
                let quoted = format!("\"{}\"", exe.display());
                let wide: Vec<u16> = quoted.encode_utf16().chain(std::iter::once(0)).collect();
                let bytes = std::slice::from_raw_parts(
                    wide.as_ptr() as *const u8,
                    wide.len() * std::mem::size_of::<u16>(),
                );
                RegSetValueExW(key, w!("GeminiDesktop"), Some(0), REG_SZ, Some(bytes))
                    .ok()
                    .map_err(|e| format!("Registry write error: {e}"))
            } else {
                let _ = RegDeleteValueW(key, w!("GeminiDesktop"));
                Ok(())
            };

            let _ = RegCloseKey(key);
            result
        }
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Ok(())
    }
}

#[cfg(windows)]
mod win_tray {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{
        ERROR_HOTKEY_ALREADY_REGISTERED, HWND, LPARAM, LRESULT, POINT, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{
        CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        DIB_RGB_COLORS, HBITMAP,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
        MOD_SHIFT, MOD_WIN,
    };
    use windows::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_WARNING,
        NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
        GetWindowLongPtrW, PostQuitMessage, RegisterClassW, SetForegroundWindow, SetMenuDefaultItem,
        SetWindowLongPtrW, TrackPopupMenuEx, TranslateMessage, GWLP_USERDATA, HICON, ICONINFO,
        MF_SEPARATOR, MF_STRING, MSG, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD,
        TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_HOTKEY, WM_LBUTTONDBLCLK,
        WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    };

    const WM_TRAY_CALLBACK: u32 = WM_APP + 101;
    pub const WM_TRAY_CMD: u32 = WM_APP + 102;
    const TRAY_ICON_UID: u32 = 1;
    const GLOBAL_HOTKEY_ID: i32 = 0x474D; // 'GM'

    const CMD_SHOW: usize = 1001;
    const CMD_NEW_CHAT: usize = 1002;
    const CMD_SETTINGS: usize = 1003;
    const CMD_QUIT: usize = 1004;

    struct TrayState {
        hwnd: HWND,
        hicon: HICON,
        labels: TrayMenuLabels,
        tx: Sender<TrayAction>,
        cmd_rx: Receiver<TrayCommand>,
        egui_ctx: egui::Context,
        added: bool,
        hotkey_registered: bool,
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn copy_wide_into(dst: &mut [u16], text: &str) {
        dst.fill(0);
        if dst.is_empty() {
            return;
        }
        let max_chars = dst.len() - 1;
        for (i, ch) in text.encode_utf16().take(max_chars).enumerate() {
            dst[i] = ch;
        }
    }

    impl TrayState {
        fn notify(&self, action: TrayAction) {
            let should_restore = matches!(
                action,
                TrayAction::ShowWindow | TrayAction::NewChat | TrayAction::OpenSettings
            );
            let should_close = matches!(action, TrayAction::QuitCompletely);
            let _ = self.tx.send(action);
            if should_restore {
                restore_and_focus_main_window();
            } else if should_close {
                post_close_to_main_window();
            }
            self.egui_ctx.request_repaint();
        }

        fn unregister_hotkey(&mut self) {
            if self.hotkey_registered {
                unsafe {
                    let _ = UnregisterHotKey(Some(self.hwnd), GLOBAL_HOTKEY_ID);
                }
                self.hotkey_registered = false;
            }
        }

        fn apply_hotkey(&mut self, enabled: bool, hotkey: GlobalHotkey) {
            self.unregister_hotkey();

            if !enabled {
                self.notify(TrayAction::HotkeyStatusChanged(
                    HotkeyRegistrationStatus::Disabled,
                ));
                return;
            }

            if let Err(err) = hotkey.validate() {
                let status = match err {
                    HotkeyValidationError::WindowsReserved(_) => {
                        HotkeyRegistrationStatus::Reserved(hotkey)
                    }
                    HotkeyValidationError::MissingModifier => HotkeyRegistrationStatus::Disabled,
                };
                self.notify(TrayAction::HotkeyStatusChanged(status));
                return;
            }

            let mut mods = MOD_NOREPEAT;
            if hotkey.ctrl {
                mods |= MOD_CONTROL;
            }
            if hotkey.alt {
                mods |= MOD_ALT;
            }
            if hotkey.shift {
                mods |= MOD_SHIFT;
            }
            if hotkey.win {
                mods |= MOD_WIN;
            }

            let res = unsafe {
                RegisterHotKey(
                    Some(self.hwnd),
                    GLOBAL_HOTKEY_ID,
                    HOT_KEY_MODIFIERS(mods.0),
                    hotkey.key_code,
                )
            };

            match res {
                Ok(()) => {
                    self.hotkey_registered = true;
                    self.notify(TrayAction::HotkeyStatusChanged(
                        HotkeyRegistrationStatus::Registered(hotkey),
                    ));
                }
                Err(err) => {
                    let win32_code = if err.code() == ERROR_HOTKEY_ALREADY_REGISTERED.to_hresult() {
                        ERROR_HOTKEY_ALREADY_REGISTERED.0
                    } else {
                        (err.code().0 as u32) & 0xFFFF
                    };
                    self.notify(TrayAction::HotkeyStatusChanged(
                        HotkeyRegistrationStatus::Conflict { hotkey, win32_code },
                    ));
                }
            }
        }

        fn update_tooltip(&self) {
            if !self.added {
                return;
            }
            let mut nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: TRAY_ICON_UID,
                uFlags: NIF_TIP,
                ..Default::default()
            };
            copy_wide_into(&mut nid.szTip, &self.labels.tooltip);
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
            }
        }

        fn show_balloon(&self, title: &str, body: &str, is_warning: bool) {
            if !self.added {
                return;
            }
            let mut nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: TRAY_ICON_UID,
                uFlags: NIF_INFO,
                dwInfoFlags: if is_warning { NIIF_WARNING } else { NIIF_INFO },
                ..Default::default()
            };
            copy_wide_into(&mut nid.szInfoTitle, title);
            copy_wide_into(&mut nid.szInfo, body);
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
            }
        }

        fn process_commands(&mut self) {
            while let Ok(cmd) = self.cmd_rx.try_recv() {
                match cmd {
                    TrayCommand::UpdateLabels(labels) => {
                        self.labels = labels;
                        self.update_tooltip();
                    }
                    TrayCommand::ApplyHotkey { enabled, hotkey } => {
                        self.apply_hotkey(enabled, hotkey);
                    }
                    TrayCommand::ShowBalloon {
                        title,
                        body,
                        is_warning,
                    } => {
                        self.show_balloon(&title, &body, is_warning);
                    }
                }
            }
        }

        fn show_context_menu(&self) {
            unsafe {
                let Ok(menu) = CreatePopupMenu() else {
                    return;
                };
                let open_w = to_wide_null(&self.labels.open_app);
                let new_w = to_wide_null(&self.labels.new_chat);
                let set_w = to_wide_null(&self.labels.settings);
                let quit_w = to_wide_null(&self.labels.quit);

                let _ = AppendMenuW(menu, MF_STRING, CMD_SHOW, PCWSTR(open_w.as_ptr()));
                let _ = AppendMenuW(menu, MF_STRING, CMD_NEW_CHAT, PCWSTR(new_w.as_ptr()));
                let _ = AppendMenuW(menu, MF_STRING, CMD_SETTINGS, PCWSTR(set_w.as_ptr()));
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, PCWSTR(quit_w.as_ptr()));
                let _ = SetMenuDefaultItem(menu, CMD_SHOW as u32, 0);

                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = SetForegroundWindow(self.hwnd);

                let selected = TrackPopupMenuEx(
                    menu,
                    (TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD).0,
                    pt.x,
                    pt.y,
                    self.hwnd,
                    None,
                );
                let _ = DestroyMenu(menu);

                match selected.0 as usize {
                    CMD_SHOW => self.notify(TrayAction::ShowWindow),
                    CMD_NEW_CHAT => self.notify(TrayAction::NewChat),
                    CMD_SETTINGS => self.notify(TrayAction::OpenSettings),
                    CMD_QUIT => self.notify(TrayAction::QuitCompletely),
                    _ => {}
                }
            }
        }

        fn remove_icon(&mut self) {
            self.unregister_hotkey();
            if !self.added {
                return;
            }
            self.added = false;
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: TRAY_ICON_UID,
                ..Default::default()
            };
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
        }
    }

    /// Ana pencereye `WM_SETICON` (`ICON_BIG` & `ICON_SMALL`) ile 4 renkli Gemini logosunu zorla atar.
    pub fn apply_wm_seticon_to_main_window(
        big_rgba: &[u8],
        big_side: u32,
        small_rgba: &[u8],
        small_side: u32,
    ) -> Option<(isize, isize)> {
        use windows::Win32::UI::WindowsAndMessaging::{
            FindWindowW, SendMessageW, SetClassLongPtrW, GCLP_HICON, GCLP_HICONSM, ICON_BIG,
            ICON_SMALL, WM_SETICON,
        };
        unsafe {
            let hwnd = FindWindowW(None, w!("Gemini Desktop")).ok()?;
            if hwnd.is_invalid() {
                return None;
            }
            let big = create_hicon_from_rgba(big_rgba, big_side, big_side)?;
            let small = create_hicon_from_rgba(small_rgba, small_side, small_side)?;

            let big_raw = big.0 as isize;
            let small_raw = small.0 as isize;

            let _ = SetClassLongPtrW(hwnd, GCLP_HICON, big_raw);
            let _ = SetClassLongPtrW(hwnd, GCLP_HICONSM, small_raw);
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(big_raw)),
            );
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(small_raw)),
            );

            Some((big_raw, small_raw))
        }
    }

    /// 32-bit RGBA tamponundan alfa kanallı yüksek çözünürlüklü Win32 `HICON` oluşturur.
    fn create_hicon_from_rgba(rgba: &[u8], width: u32, height: u32) -> Option<HICON> {
        if width == 0 || height == 0 || rgba.len() < (width * height * 4) as usize {
            return None;
        }
        unsafe {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32), // Top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
            let color_bmp: HBITMAP =
                CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0).ok()?;
            if bits_ptr.is_null() {
                let _ = DeleteObject(color_bmp.into());
                return None;
            }

            let pixel_count = (width * height) as usize;
            let dst = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, pixel_count * 4);
            for i in 0..pixel_count {
                let r = rgba[i * 4];
                let g = rgba[i * 4 + 1];
                let b = rgba[i * 4 + 2];
                let a = rgba[i * 4 + 3];
                dst[i * 4] = b;
                dst[i * 4 + 1] = g;
                dst[i * 4 + 2] = r;
                dst[i * 4 + 3] = a;
            }

            let mask_bmp = CreateBitmap(width as i32, height as i32, 1, 1, None);
            let icon_info = ICONINFO {
                fIcon: true.into(),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask_bmp,
                hbmColor: color_bmp,
            };

            let hicon = CreateIconIndirect(&icon_info).ok();
            let _ = DeleteObject(color_bmp.into());
            let _ = DeleteObject(mask_bmp.into());
            hicon
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<TrayState>;
        if !ptr.is_null() {
            let cell = &*ptr;
            match msg {
                WM_TRAY_CALLBACK => {
                    let event = (lparam.0 & 0xFFFF) as u32;
                    match event {
                        WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                            if let Ok(guard) = cell.try_borrow() {
                                guard.notify(TrayAction::ShowWindow);
                            }
                        }
                        WM_RBUTTONUP | WM_CONTEXTMENU => {
                            if let Ok(guard) = cell.try_borrow() {
                                guard.show_context_menu();
                            }
                        }
                        _ => {}
                    }
                    return LRESULT(0);
                }
                WM_TRAY_CMD => {
                    if let Ok(mut guard) = cell.try_borrow_mut() {
                        guard.process_commands();
                    }
                    return LRESULT(0);
                }
                WM_HOTKEY => {
                    if wparam.0 as i32 == GLOBAL_HOTKEY_ID {
                        if let Ok(guard) = cell.try_borrow() {
                            guard.notify(TrayAction::GlobalHotkeyPressed);
                        }
                    }
                    return LRESULT(0);
                }
                WM_CLOSE => {
                    if let Ok(mut guard) = cell.try_borrow_mut() {
                        guard.remove_icon();
                    }
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
                WM_DESTROY => {
                    PostQuitMessage(0);
                    return LRESULT(0);
                }
                _ => {}
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_tray_loop(
        icon_rgba: Vec<u8>,
        icon_w: u32,
        icon_h: u32,
        initial_labels: TrayMenuLabels,
        initial_hotkey_enabled: bool,
        initial_hotkey: GlobalHotkey,
        tx: Sender<TrayAction>,
        cmd_rx: Receiver<TrayCommand>,
        egui_ctx: egui::Context,
        tray_hwnd_out: Arc<AtomicIsize>,
    ) {
        let class_name = w!("GeminiDesktopSystemTrayHostV1");
        let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default() };

        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }

        let Ok(hwnd) = (unsafe {
            CreateWindowExW(
                Default::default(),
                class_name,
                w!("GeminiDesktopTray"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
        }) else {
            return;
        };

        let hicon = create_hicon_from_rgba(&icon_rgba, icon_w, icon_h).unwrap_or_default();

        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: hicon,
            ..Default::default()
        };
        copy_wide_into(&mut nid.szTip, &initial_labels.tooltip);

        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
        tray_hwnd_out.store(hwnd.0 as isize, Ordering::Release);

        let state = Rc::new(RefCell::new(TrayState {
            hwnd,
            hicon,
            labels: initial_labels,
            tx,
            cmd_rx,
            egui_ctx,
            added,
            hotkey_registered: false,
        }));
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::as_ptr(&state) as isize);
        }

        // Başlangıç global kısayolunu hemen kaydet (çakışma varsa Conflict olayı gider)
        state
            .borrow_mut()
            .apply_hotkey(initial_hotkey_enabled, initial_hotkey);

        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        }

        tray_hwnd_out.store(0, Ordering::Release);
        {
            let mut guard = state.borrow_mut();
            guard.remove_icon();
            if !guard.hicon.is_invalid() {
                unsafe {
                    let _ = DestroyIcon(guard.hicon);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_hotkey_presets_pass_validation_and_format_cleanly() {
        let presets = GlobalHotkey::safe_presets();
        assert_eq!(presets[0].display_label(), "Alt+Space");
        assert_eq!(presets[1].display_label(), "Ctrl+Shift+G");
        assert_eq!(presets[2].display_label(), "Alt+Shift+G");
        assert_eq!(presets[3].display_label(), "Ctrl+Alt+G");
        for hk in presets {
            assert!(
                hk.validate().is_ok(),
                "Güvenli önayar kabul edilmeliydi: {}",
                hk.display_label()
            );
        }
    }

    #[test]
    fn windows_reserved_shortcuts_are_strictly_rejected() {
        let reserved_cases = [
            // Alt+Tab
            GlobalHotkey {
                ctrl: false,
                alt: true,
                shift: false,
                win: false,
                key_code: VK_TAB_CODE,
            },
            // Alt+Shift+Tab
            GlobalHotkey {
                ctrl: false,
                alt: true,
                shift: true,
                win: false,
                key_code: VK_TAB_CODE,
            },
            // Alt+F4
            GlobalHotkey {
                ctrl: false,
                alt: true,
                shift: false,
                win: false,
                key_code: VK_F4_CODE,
            },
            // Ctrl+Alt+Del
            GlobalHotkey {
                ctrl: true,
                alt: true,
                shift: false,
                win: false,
                key_code: VK_DELETE_CODE,
            },
            // Win+L
            GlobalHotkey {
                ctrl: false,
                alt: false,
                shift: false,
                win: true,
                key_code: b'L' as u32,
            },
            // Ctrl+Shift+Esc
            GlobalHotkey {
                ctrl: true,
                alt: false,
                shift: true,
                win: false,
                key_code: VK_ESCAPE_CODE,
            },
        ];

        for hk in reserved_cases {
            assert!(
                matches!(hk.validate(), Err(HotkeyValidationError::WindowsReserved(_))),
                "Windows rezerve kısayolu reddedilmeliydi: {}",
                hk.display_label()
            );
        }

        // Değiştirici tuş olmadan tek harf reddedilmeli
        let bare_key = GlobalHotkey {
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            key_code: b'G' as u32,
        };
        assert_eq!(bare_key.validate(), Err(HotkeyValidationError::MissingModifier));
    }
}
