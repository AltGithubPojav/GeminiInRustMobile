#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod backend;
mod state;
mod ui;
mod utils;

use crate::app::GeminiDesktopApp;
use crate::backend::session::{AppDirectories, AppSettings};
use crate::ui::theme::rasterize_gemini_svg;
use crate::utils::privacy::{init_scrubbed_logging, scrub};
use crate::utils::tray::restore_and_focus_main_window;
use eframe::egui;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

const WINDOW_TITLE: &str = "Gemini Desktop";

fn main() -> eframe::Result<()> {
    // 1. Tek örnek (single-instance) koruması: ikinci kez açılınca gizli/tepsideki pencereyi öne getirir
    #[cfg(windows)]
    let _instance_guard = match acquire_single_instance_guard() {
        SingleInstanceStatus::Primary(guard) => guard,
        SingleInstanceStatus::AlreadyRunning => {
            restore_and_focus_main_window();
            return Ok(());
        }
    };

    // 2. İzole %LOCALAPPDATA%\gemini-desktop\ dizinini hazırla
    let dirs = AppDirectories::resolve_and_create().unwrap_or_else(|err| {
        eprintln!(
            "İzole %LOCALAPPDATA%\\gemini-desktop dizini başlatılamadı: {}",
            scrub(&err.to_string())
        );
        std::process::exit(1);
    });

    // 3. Gizlilik korumalı panic hook ve isteğe bağlı scrubbed loglama
    install_scrubbed_panic_hook(dirs.logs_dir.clone());
    init_scrubbed_logging(Some(&dirs.logs_dir));

    // 4. Hatırlanan pencere boyutu/konumu ve gerçek SVG'den üretilmiş 64×64 pencere ikonu
    let saved_settings = AppSettings::load(&dirs.config_file);
    let initial_size = if saved_settings.remember_window_bounds {
        [
            saved_settings.window_size[0].clamp(760.0, 3840.0),
            saved_settings.window_size[1].clamp(540.0, 2160.0),
        ]
    } else {
        [1240.0, 820.0]
    };

    let icon = build_gemini_window_icon_from_svg();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(WINDOW_TITLE)
        .with_app_id("gemini-desktop")
        .with_inner_size(initial_size)
        .with_min_inner_size([760.0, 540.0])
        .with_drag_and_drop(true)
        .with_icon(Arc::new(icon));

    if saved_settings.remember_window_bounds {
        if let Some([x, y]) = saved_settings.window_pos {
            if x > -2000.0 && x < 4000.0 && y > -1000.0 && y < 2500.0 {
                viewport = viewport.with_position([x, y]);
            }
        }
    }

    let native_options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        multisampling: 0,
        ..Default::default()
    };

    eframe::run_native(
        WINDOW_TITLE,
        native_options,
        Box::new(move |cc| Ok(Box::new(GeminiDesktopApp::new(cc, dirs)))),
    )
}

fn install_scrubbed_panic_hook(logs_dir: PathBuf) {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        let location = panic_info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_owned());

        let payload = if let Some(s) = panic_info.payload().downcast_ref::<&str>() {
            (*s).to_owned()
        } else if let Some(s) = panic_info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_owned()
        };

        let sanitized = scrub(&format!(
            "[{}] PANIC at {}: {}\n",
            chrono::Utc::now().to_rfc3339(),
            location,
            payload
        ));

        let _ = std::fs::create_dir_all(&logs_dir);
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(logs_dir.join("crash.log"))
        {
            let _ = file.write_all(sanitized.as_bytes());
        }

        eprintln!("{sanitized}");
        let _ = &default_hook;
    }));
}

/// `assets/Google_Gemini_icon_2025.svg` dosyasını 64×64 yüksek kaliteli RGBA pencere ikonuna dönüştürür.
fn build_gemini_window_icon_from_svg() -> egui::IconData {
    const SIZE: u32 = 64;
    if let Some((_, unpremul_rgba)) = rasterize_gemini_svg(SIZE) {
        return egui::IconData {
            rgba: unpremul_rgba,
            width: SIZE,
            height: SIZE,
        };
    }

    egui::IconData {
        rgba: vec![0u8; (SIZE * SIZE * 4) as usize],
        width: SIZE,
        height: SIZE,
    }
}

#[cfg(windows)]
enum SingleInstanceStatus {
    Primary(InstanceMutexGuard),
    AlreadyRunning,
}

#[cfg(windows)]
struct InstanceMutexGuard(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for InstanceMutexGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(windows)]
fn acquire_single_instance_guard() -> SingleInstanceStatus {
    use windows::core::w;
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    unsafe {
        match CreateMutexW(None, false, w!("Local\\gemini-desktop-single-instance-v1")) {
            Ok(handle) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = CloseHandle(handle);
                    SingleInstanceStatus::AlreadyRunning
                } else {
                    SingleInstanceStatus::Primary(InstanceMutexGuard(handle))
                }
            }
            Err(_) => SingleInstanceStatus::Primary(InstanceMutexGuard(
                windows::Win32::Foundation::HANDLE::default(),
            )),
        }
    }
}
