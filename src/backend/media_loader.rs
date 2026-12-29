//! Robust multi-photo async media engine with isolated per-photo tasks,
//! primary WebView2 session fetch, automated native Rust HTTP fallback,
//! exponential backoff auto-retry, and off-thread image decoding.

use crate::backend::session::{is_allowed_google_media_host, CookieVault};
use crate::backend::webview_bridge::{BridgeCommand, BridgeCommandSender};
use crate::state::attachment::{AttachmentId, AttachmentSource, FetchStage, MediaOrigin};
use crate::utils::privacy::{scrub, scrub_url};
use crossbeam_channel::{unbounded, Receiver, Sender};
use egui::ColorImage;
use image::GenericImageView;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::{oneshot, Semaphore};
use url::Url;

const MAX_AUTO_ATTEMPTS: u8 = 3;
const MAX_CONCURRENT_MEDIA_JOBS: usize = 6;
/// Chat kartları ve tam ekran Lightbox için keskinliği korurken tek dokunun VRAM/RAM
/// tavanını ~36 MB'tan ~16 MB'a düşürür (orijinal kayıpsız baytlar kaydetme/yükleme için korunur).
pub const MAX_GPU_TEXTURE_DIM: u32 = 2048;
const WEBVIEW_FETCH_TIMEOUT: Duration = Duration::from_secs(8);
const NATIVE_HTTP_TIMEOUT: Duration = Duration::from_secs(15);

/// Events emitted from isolated media worker tasks back to the UI thread.
pub enum MediaEvent {
    KnownDimensions {
        id: AttachmentId,
        dimensions: [u32; 2],
    },
    StageUpdate {
        id: AttachmentId,
        attempt: u8,
        max_attempts: u8,
        stage: FetchStage,
        progress: Option<f32>,
    },
    Decoded {
        id: AttachmentId,
        color_image: ColorImage,
        dimensions: [u32; 2],
        origin: MediaOrigin,
        mime_type: String,
        raw_bytes: Vec<u8>,
    },
    Failed {
        id: AttachmentId,
        reason: String,
        attempts_made: u8,
        can_retry: bool,
    },
}

type PendingWebViewMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<(Vec<u8>, String), String>>>>>;

/// Asynchronous multi-photo loader owning a bounded tokio pool, native HTTP
/// fallback client, and WebView2 fetch correlation map.
pub struct MediaLoader {
    rt_handle: Handle,
    http_client: reqwest::Client,
    cookie_vault: CookieVault,
    bridge_cmd: BridgeCommandSender,
    cache_dir: PathBuf,
    event_tx: Sender<MediaEvent>,
    event_rx: Receiver<MediaEvent>,
    egui_ctx: egui::Context,
    semaphore: Arc<Semaphore>,
    pending_webview_fetches: PendingWebViewMap,
    next_request_id: Arc<AtomicU64>,
    auto_fallback_enabled: Arc<AtomicBool>,
}

impl MediaLoader {
    pub fn new(
        rt_handle: Handle,
        cookie_vault: CookieVault,
        bridge_cmd: BridgeCommandSender,
        cache_dir: PathBuf,
        egui_ctx: egui::Context,
        auto_fallback_enabled: bool,
    ) -> Self {
        let http_client = reqwest::Client::builder()
            .https_only(true)
            .min_tls_version(reqwest::tls::Version::TLS_1_2)
            .redirect(build_google_safe_redirect_policy())
            .timeout(NATIVE_HTTP_TIMEOUT)
            .connect_timeout(Duration::from_secs(8))
            .pool_max_idle_per_host(4)
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let (event_tx, event_rx) = unbounded();

        Self {
            rt_handle,
            http_client,
            cookie_vault,
            bridge_cmd,
            cache_dir,
            event_tx,
            event_rx,
            egui_ctx,
            semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_MEDIA_JOBS)),
            pending_webview_fetches: Arc::new(Mutex::new(HashMap::new())),
            next_request_id: Arc::new(AtomicU64::new(1)),
            auto_fallback_enabled: Arc::new(AtomicBool::new(auto_fallback_enabled)),
        }
    }

    pub fn set_auto_fallback_enabled(&self, enabled: bool) {
        self.auto_fallback_enabled.store(enabled, Ordering::Relaxed);
    }

    /// Resolves a WebView2 media fetch response routed from `app.rs`.
    pub fn resolve_webview_fetch_ok(&self, request_id: u64, bytes: Vec<u8>, mime_type: String) {
        if let Some(tx) = self.pending_webview_fetches.lock().remove(&request_id) {
            let _ = tx.send(Ok((bytes, mime_type)));
        }
    }

    /// Rejects a WebView2 media fetch response so the worker immediately triggers
    /// the automated native Rust HTTP fallback.
    pub fn resolve_webview_fetch_err(&self, request_id: u64, reason: String) {
        if let Some(tx) = self.pending_webview_fetches.lock().remove(&request_id) {
            let _ = tx.send(Err(reason));
        }
    }

    /// Drains all ready media events without blocking the frame loop.
    pub fn drain_events(&self) -> Vec<MediaEvent> {
        let mut out = Vec::new();
        while let Ok(evt) = self.event_rx.try_recv() {
            out.push(evt);
        }
        out
    }

    /// Spawns a completely isolated async fetch + decode task for a single photo.
    /// Failure or timeout here NEVER affects any sibling attachment.
    pub fn enqueue(&self, id: AttachmentId, source: AttachmentSource) {
        let semaphore = Arc::clone(&self.semaphore);
        let event_tx = self.event_tx.clone();
        let egui_ctx = self.egui_ctx.clone();
        let http_client = self.http_client.clone();
        let cookie_vault = self.cookie_vault.clone();
        let bridge_cmd = self.bridge_cmd.clone();
        let pending_map = Arc::clone(&self.pending_webview_fetches);
        let next_req_id = Arc::clone(&self.next_request_id);
        let cache_dir = self.cache_dir.clone();
        let auto_fallback = Arc::clone(&self.auto_fallback_enabled);

        self.rt_handle.spawn(async move {
            let Ok(_permit) = semaphore.acquire_owned().await else {
                return;
            };

            let emit = |evt: MediaEvent| {
                let _ = event_tx.send(evt);
                egui_ctx.request_repaint();
            };

            match source {
                AttachmentSource::LocalFile { path } => {
                    emit(MediaEvent::StageUpdate {
                        id,
                        attempt: 1,
                        max_attempts: 1,
                        stage: FetchStage::ReadingLocal,
                        progress: Some(0.15),
                    });

                    // Fast header-only dimension probe before full decode so UI bounding
                    // boxes lock to exact aspect ratio almost instantaneously.
                    let probe_path = path.clone();
                    if let Ok(Ok((w, h))) =
                        tokio::task::spawn_blocking(move || image::image_dimensions(&probe_path))
                            .await
                    {
                        emit(MediaEvent::KnownDimensions {
                            id,
                            dimensions: [w, h],
                        });
                    }

                    match tokio::fs::read(&path).await {
                        Ok(bytes) => {
                            let mime = guess_mime_from_path(&path, &bytes);
                            decode_and_emit(id, bytes, mime, MediaOrigin::Local, &emit).await;
                        }
                        Err(err) => {
                            emit(MediaEvent::Failed {
                                id,
                                reason: format!("Read failed: {}", scrub(&err.to_string())),
                                attempts_made: 1,
                                can_retry: true,
                            });
                        }
                    }
                }

                AttachmentSource::ClipboardBytes { bytes, mime } => {
                    decode_and_emit(id, bytes, mime, MediaOrigin::Clipboard, &emit).await;
                }

                AttachmentSource::DataUri { bytes, mime } => {
                    decode_and_emit(id, bytes, mime, MediaOrigin::WebView2, &emit).await;
                }

                AttachmentSource::RemoteUrl { url } => {
                    // Check isolated disk cache first for instant zero-network reload.
                    let cache_path = cache_file_for_url(&cache_dir, &url);
                    if let Ok(cached_bytes) = tokio::fs::read(&cache_path).await {
                        if !cached_bytes.is_empty() {
                            let mime = sniff_mime(&cached_bytes);
                            decode_and_emit(id, cached_bytes, mime, MediaOrigin::DiskCache, &emit)
                                .await;
                            return;
                        }
                    }

                    let mut last_error = String::from("Unable to load remote image");
                    for attempt in 1..=MAX_AUTO_ATTEMPTS {
                        // Exponential backoff on retries (400ms, 1200ms, 2800ms)
                        if attempt > 1 {
                            let backoff_ms = match attempt {
                                2 => 400,
                                3 => 1200,
                                _ => 2800,
                            };
                            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                        }

                        // Step A: Primary fetch through authenticated WebView2 session on attempt 1
                        if attempt == 1 {
                            emit(MediaEvent::StageUpdate {
                                id,
                                attempt,
                                max_attempts: MAX_AUTO_ATTEMPTS,
                                stage: FetchStage::WebViewFetch,
                                progress: Some(0.25),
                            });

                            match fetch_via_webview(&bridge_cmd, &pending_map, &next_req_id, &url)
                                .await
                            {
                                Ok((bytes, mime)) => {
                                    let _ = tokio::fs::write(&cache_path, &bytes).await;
                                    decode_and_emit(id, bytes, mime, MediaOrigin::WebView2, &emit)
                                        .await;
                                    return;
                                }
                                Err(wv_err) => {
                                    tracing::debug!(
                                        "WebView2 primary fetch failed for {}: {}",
                                        scrub_url(&url),
                                        scrub(&wv_err)
                                    );
                                    last_error = wv_err;
                                    if !auto_fallback.load(Ordering::Relaxed) {
                                        continue;
                                    }
                                }
                            }
                        }

                        // Step B: Automated Native Rust HTTP Fallback with WebView2 cookies
                        if auto_fallback.load(Ordering::Relaxed) {
                            emit(MediaEvent::StageUpdate {
                                id,
                                attempt,
                                max_attempts: MAX_AUTO_ATTEMPTS,
                                stage: FetchStage::NativeHttpFallback,
                                progress: Some(0.55),
                            });

                            match fetch_via_native_http(&http_client, &cookie_vault, &url).await {
                                Ok((bytes, mime)) => {
                                    let _ = tokio::fs::write(&cache_path, &bytes).await;
                                    decode_and_emit(
                                        id,
                                        bytes,
                                        mime,
                                        MediaOrigin::NativeHttpFallback,
                                        &emit,
                                    )
                                    .await;
                                    return;
                                }
                                Err(http_err) => {
                                    tracing::debug!(
                                        "Native HTTP fallback attempt {attempt}/{MAX_AUTO_ATTEMPTS} failed for {}: {}",
                                        scrub_url(&url),
                                        scrub(&http_err)
                                    );
                                    last_error = http_err;
                                }
                            }
                        }
                    }

                    emit(MediaEvent::Failed {
                        id,
                        reason: scrub(&last_error),
                        attempts_made: MAX_AUTO_ATTEMPTS,
                        can_retry: true,
                    });
                }
            }
        });
    }
}

async fn fetch_via_webview(
    bridge_cmd: &BridgeCommandSender,
    pending_map: &PendingWebViewMap,
    next_req_id: &AtomicU64,
    url: &str,
) -> Result<(Vec<u8>, String), String> {
    let req_id = next_req_id.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    pending_map.lock().insert(req_id, tx);

    if !bridge_cmd.send(BridgeCommand::FetchMedia {
        request_id: req_id,
        url: url.to_owned(),
    }) {
        pending_map.lock().remove(&req_id);
        return Err("WebView2 bridge disconnected".to_owned());
    }

    match tokio::time::timeout(WEBVIEW_FETCH_TIMEOUT, rx).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("WebView2 fetch channel canceled".to_owned()),
        Err(_) => {
            pending_map.lock().remove(&req_id);
            Err("WebView2 media fetch timed out".to_owned())
        }
    }
}

/// Yönlendirme (redirect) sırasında Google dışı veya güvensiz (HTTP) bir alan adına geçişi
/// keserek `Cookie` / oturum başlıklarının 3. parti sunuculara sızmasını kesin olarak engeller.
pub fn is_safe_google_redirect_target(url: &Url) -> bool {
    url.scheme().eq_ignore_ascii_case("https")
        && url
            .host_str()
            .map(is_allowed_google_media_host)
            .unwrap_or(false)
}

fn build_google_safe_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("Çok fazla yönlendirme (maksimum 5)");
        }
        if !is_safe_google_redirect_target(attempt.url()) {
            return attempt.error("Google dışı veya güvensiz alan adına yönlendirme engellendi");
        }
        attempt.follow()
    })
}

async fn fetch_via_native_http(
    client: &reqwest::Client,
    cookie_vault: &CookieVault,
    raw_url: &str,
) -> Result<(Vec<u8>, String), String> {
    let parsed = Url::parse(raw_url).map_err(|e| format!("Invalid URL: {e}"))?;
    if !parsed.scheme().eq_ignore_ascii_case("https") {
        return Err("Yalnızca HTTPS medya bağlantılarına izin verilir".to_owned());
    }

    let is_google_host = parsed
        .host_str()
        .map(is_allowed_google_media_host)
        .unwrap_or(false);

    let mut req = client.get(parsed.clone()).header(
        reqwest::header::ACCEPT,
        "image/avif,image/webp,image/png,image/jpeg,image/*;q=0.8,*/*;q=0.5",
    );

    // Cookie ve Referer başlıkları YALNIZCA doğrulanmış Google alan adlarına gönderilir
    if is_google_host {
        req = req.header(reqwest::header::REFERER, "https://gemini.google.com/");
        if let Some(cookie_hdr) = cookie_vault.cookie_header_for_url(&parsed) {
            req = req.header(reqwest::header::COOKIE, cookie_hdr.expose());
        }
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("Network error: {}", scrub(&e.to_string())))?;

    let status = resp.status();
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Body read error: {}", scrub(&e.to_string())))?
        .to_vec();

    if bytes.is_empty() {
        return Err("Empty image payload".to_owned());
    }

    let mime = content_type.unwrap_or_else(|| sniff_mime(&bytes));
    Ok((bytes, mime))
}

async fn decode_and_emit<F>(
    id: AttachmentId,
    raw_bytes: Vec<u8>,
    mime_type: String,
    origin: MediaOrigin,
    emit: &F,
) where
    F: Fn(MediaEvent),
{
    emit(MediaEvent::StageUpdate {
        id,
        attempt: 1,
        max_attempts: 1,
        stage: FetchStage::Decoding,
        progress: Some(0.85),
    });

    // Orijinal baytları klonlamak yerine decode iş parçacığına taşıyıp geri al (decode anındaki
    // tepe RAM kullanımını yarıya indirir).
    let decoded = tokio::task::spawn_blocking(move || {
        let res = decode_to_egui_image(&raw_bytes);
        (res, raw_bytes)
    })
    .await;

    match decoded {
        Ok((Ok((color_image, original_dims)), raw_bytes)) => {
            emit(MediaEvent::Decoded {
                id,
                color_image,
                dimensions: original_dims,
                origin,
                mime_type,
                raw_bytes,
            });
        }
        Ok((Err(err), _)) => {
            emit(MediaEvent::Failed {
                id,
                reason: format!("Decode failed: {err}"),
                attempts_made: 1,
                can_retry: true,
            });
        }
        Err(_) => {
            emit(MediaEvent::Failed {
                id,
                reason: "Image decoder worker panicked".to_owned(),
                attempts_made: 1,
                can_retry: true,
            });
        }
    }
}

fn decode_to_egui_image(bytes: &[u8]) -> Result<(ColorImage, [u32; 2]), String> {
    let img = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
    let (orig_w, orig_h) = img.dimensions();
    if orig_w == 0 || orig_h == 0 {
        return Err("Zero-dimension image".to_owned());
    }

    // Clamp GPU upload size so ultra-high-res photos never exhaust VRAM or exceed D3D12 limits.
    let gpu_img = if orig_w > MAX_GPU_TEXTURE_DIM || orig_h > MAX_GPU_TEXTURE_DIM {
        img.resize(
            MAX_GPU_TEXTURE_DIM,
            MAX_GPU_TEXTURE_DIM,
            image::imageops::FilterType::Triangle,
        )
    } else {
        img
    };

    let rgba = gpu_img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    let color_image = ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
    Ok((color_image, [orig_w, orig_h]))
}

/// Decodes a `data:image/...;base64,...` URI into `(mime, raw_bytes)`.
pub fn decode_data_uri(uri: &str) -> Option<(String, Vec<u8>)> {
    use base64::Engine;
    let rest = uri.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    if !meta.ends_with(";base64") {
        return None;
    }
    let mime = meta.trim_end_matches(";base64");
    let mime = if mime.is_empty() { "image/png" } else { mime };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload.trim().as_bytes())
        .ok()?;
    Some((mime.to_owned(), bytes))
}

/// Encodes raw RGBA pixels from OS clipboard (`arboard::ImageData`) into PNG bytes
/// off the main UI thread or quickly in-memory.
pub fn encode_rgba_to_png(width: usize, height: usize, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let Some(img_buf) =
        image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(width as u32, height as u32, rgba.to_vec())
    else {
        return Err("Invalid clipboard RGBA dimensions".to_owned());
    };
    let mut cursor = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img_buf)
        .write_to(&mut cursor, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(cursor.into_inner())
}

pub fn cache_file_for_url(cache_dir: &std::path::Path, url: &str) -> PathBuf {
    // Deterministic 64-bit FNV-1a hash so URLs/query tokens are never stored as filenames.
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in url.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    cache_dir.join(format!("img_{hash:016x}.bin"))
}

fn guess_mime_from_path(path: &std::path::Path, bytes: &[u8]) -> String {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        match ext.to_ascii_lowercase().as_str() {
            "png" => return "image/png".to_owned(),
            "jpg" | "jpeg" => return "image/jpeg".to_owned(),
            "webp" => return "image/webp".to_owned(),
            "gif" => return "image/gif".to_owned(),
            "bmp" => return "image/bmp".to_owned(),
            "ico" => return "image/x-icon".to_owned(),
            _ => {}
        }
    }
    sniff_mime(bytes)
}

fn sniff_mime(bytes: &[u8]) -> String {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png".to_owned()
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg".to_owned()
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp".to_owned()
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif".to_owned()
    } else {
        "application/octet-stream".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_guard_allows_only_verified_google_https_targets() {
        let ok_urls = [
            "https://gemini.google.com/media/1",
            "https://lh3.googleusercontent.com/a/avatar=s128-c",
            "https://fonts.gstatic.com/s/test.png",
            "https://www.google.com/images/test.png",
        ];
        for raw in ok_urls {
            let parsed = Url::parse(raw).unwrap();
            assert!(
                is_safe_google_redirect_target(&parsed),
                "doğrulanmış Google HTTPS hedefi kabul edilmeliydi: {raw}"
            );
        }

        let blocked_urls = [
            "http://lh3.googleusercontent.com/a/avatar",
            "http://gemini.google.com/media/1",
            "https://evil.example.com/steal-cookie",
            "https://google.com.evil.example/img.png",
            "https://googleusercontent.com.attacker.net/x.png",
            "https://notgstatic.com/x.png",
        ];
        for raw in blocked_urls {
            let parsed = Url::parse(raw).unwrap();
            assert!(
                !is_safe_google_redirect_target(&parsed),
                "Google dışı veya güvensiz yönlendirme engellenmeliydi: {raw}"
            );
        }
    }
}
