//! Independent per-photo attachment state machine and registry.
//!
//! Every attached or incoming photo maintains an isolated lifecycle:
//! `Queued -> Loading -> Ready | Failed`
//! so a single slow, CORS-blocked, or corrupted image can NEVER stall,
//! block, or corrupt other photos in the composer or chat stream.

use crate::backend::media_loader::{cache_file_for_url, MAX_GPU_TEXTURE_DIM};
use crate::utils::i18n::{t, Lang, TextKey};
use egui::TextureHandle;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Etkin olmayan eski sohbetlerde GPU VRAM'de tutulacak maksimum doku sayısı.
pub const MAX_INACTIVE_READY_TEXTURES: usize = 4;
/// Etkin olmayan eski sohbet dokuları için toplam tahmini RGBA VRAM bütçesi (16 MiB).
pub const MAX_INACTIVE_TEXTURE_BYTES: usize = 16 * 1024 * 1024;

/// Unique opaque identifier for a photo attachment across composer, chat, and lightbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AttachmentId(pub u64);

impl AttachmentId {
    pub fn next() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        Self(NEXT_ID.fetch_add(1, Ordering::Relaxed))
    }
}

/// Origin descriptor used by `media_loader` to fetch or decode an image.
#[derive(Debug, Clone)]
pub enum AttachmentSource {
    LocalFile { path: PathBuf },
    ClipboardBytes { bytes: Vec<u8>, mime: String },
    RemoteUrl { url: String },
    DataUri { bytes: Vec<u8>, mime: String },
}

impl AttachmentSource {
    pub fn remote_url(&self) -> Option<&str> {
        match self {
            Self::RemoteUrl { url } => Some(url.as_str()),
            _ => None,
        }
    }
}

/// Fine-grained loading phase surfaced on chips and image placeholders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchStage {
    ReadingLocal,
    WebViewFetch,
    NativeHttpFallback,
    Decoding,
}

impl FetchStage {
    pub fn short_label(self, lang: Lang) -> &'static str {
        match self {
            Self::ReadingLocal => t(lang, TextKey::AttachReading),
            Self::WebViewFetch | Self::NativeHttpFallback => t(lang, TextKey::AttachLoading),
            Self::Decoding => t(lang, TextKey::AttachDecoding),
        }
    }
}

/// Records which transport ultimately succeeded in delivering the photo
/// (tracked internally; kept completely silent in the UI).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum MediaOrigin {
    Local,
    Clipboard,
    WebView2,
    NativeHttpFallback,
    DiskCache,
}

/// Independent per-photo state machine.
pub enum AttachmentState {
    Queued,
    Loading {
        attempt: u8,
        max_attempts: u8,
        stage: FetchStage,
        progress: Option<f32>,
    },
    Ready {
        texture: TextureHandle,
        dimensions: [u32; 2],
        byte_len: usize,
        #[allow(dead_code)]
        origin: MediaOrigin,
        mime_type: String,
        /// Original encoded bytes for lossless Save As and Gemini upload.
        raw_bytes: Vec<u8>,
    },
    /// GPU VRAM/bellek tasarrufu için etkin olmayan eski sohbetlerden boşaltılmış doku.
    /// İlgili sohbet tekrar açıldığında yerel disk önbelleğinden veya ağdan anında geri yüklenir.
    Evicted {
        dimensions: [u32; 2],
        #[allow(dead_code)]
        mime_type: String,
    },
    Failed {
        reason: String,
        attempts_made: u8,
        can_retry: bool,
    },
}

/// Complete record for a single attached or incoming image.
pub struct AttachmentItem {
    pub id: AttachmentId,
    pub display_name: String,
    pub source: AttachmentSource,
    pub state: AttachmentState,
    /// Pre-probed or known aspect dimensions to guarantee zero layout jitter.
    pub known_dimensions: Option<[u32; 2]>,
    #[allow(dead_code)]
    pub caption: Option<String>,
    pub manual_retries: u32,
    pub last_used_at: Instant,
}

impl AttachmentItem {
    pub fn new(
        id: AttachmentId,
        display_name: impl Into<String>,
        source: AttachmentSource,
        known_dimensions: Option<[u32; 2]>,
        caption: Option<String>,
    ) -> Self {
        Self {
            id,
            display_name: display_name.into(),
            source,
            state: AttachmentState::Queued,
            known_dimensions,
            caption,
            manual_retries: 0,
            last_used_at: Instant::now(),
        }
    }

    /// Stable, clamped aspect ratio used to pre-allocate exact bounding boxes
    /// before decoding completes, guaranteeing zero text/image overlap.
    pub fn aspect_ratio(&self) -> f32 {
        let dims = match &self.state {
            AttachmentState::Ready { dimensions, .. }
            | AttachmentState::Evicted { dimensions, .. } => Some(*dimensions),
            _ => self.known_dimensions,
        };
        match dims {
            Some([w, h]) if w > 0 && h > 0 => (w as f32 / h as f32).clamp(0.45, 2.5),
            _ => 4.0 / 3.0,
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(
            self.state,
            AttachmentState::Queued | AttachmentState::Loading { .. }
        )
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.state, AttachmentState::Ready { .. })
    }

    pub fn is_failed(&self) -> bool {
        matches!(self.state, AttachmentState::Failed { .. })
    }

    /// Kaydetme, panoya kopyalama veya Gemini'ye yükleme için kayıpsız orijinal kodlanmış baytları
    /// döndürür. RAM'de gereksiz çift kopya tutmadan önce bellekteki `raw_bytes`/`source`'a,
    /// ardından yerel dosya veya izole disk önbelleğine bakar.
    pub fn load_encoded_bytes(&self, media_cache_dir: &Path) -> Option<Vec<u8>> {
        if let AttachmentState::Ready { raw_bytes, .. } = &self.state {
            if !raw_bytes.is_empty() {
                return Some(raw_bytes.clone());
            }
        }
        match &self.source {
            AttachmentSource::ClipboardBytes { bytes, .. }
            | AttachmentSource::DataUri { bytes, .. } => {
                if !bytes.is_empty() {
                    Some(bytes.clone())
                } else {
                    None
                }
            }
            AttachmentSource::LocalFile { path } => {
                std::fs::read(path).ok().filter(|b| !b.is_empty())
            }
            AttachmentSource::RemoteUrl { url } => {
                let cached = cache_file_for_url(media_cache_dir, url);
                std::fs::read(cached).ok().filter(|b| !b.is_empty())
            }
        }
    }

    /// Bu ekteki GPU dokusunun tahmini sıkıştırılmamış RGBA VRAM/RAM boyutu.
    fn estimated_gpu_texture_bytes(&self) -> usize {
        let dims = match &self.state {
            AttachmentState::Ready { dimensions, .. }
            | AttachmentState::Evicted { dimensions, .. } => Some(*dimensions),
            _ => self.known_dimensions,
        };
        let Some([orig_w, orig_h]) = dims else {
            return 512 * 512 * 4;
        };
        let max_dim = MAX_GPU_TEXTURE_DIM.max(1);
        let (w, h) = if orig_w > max_dim || orig_h > max_dim {
            let scale = (max_dim as f64) / (orig_w.max(orig_h) as f64);
            (
                ((orig_w as f64 * scale).round() as u32).max(1),
                ((orig_h as f64 * scale).round() as u32).max(1),
            )
        } else {
            (orig_w.max(1), orig_h.max(1))
        };
        (w as usize).saturating_mul(h as usize).saturating_mul(4)
    }

    pub fn status_text(&self, lang: Lang) -> String {
        match &self.state {
            AttachmentState::Queued => t(lang, TextKey::AttachQueued).to_owned(),
            AttachmentState::Loading {
                attempt,
                max_attempts,
                stage,
                progress,
            } => {
                let pct = progress
                    .map(|p| format!(" {:.0}%", (p * 100.0).clamp(0.0, 100.0)))
                    .unwrap_or_default();
                if *attempt > 1 {
                    format!(
                        "{}{} ({}/{})",
                        stage.short_label(lang),
                        pct,
                        attempt,
                        max_attempts
                    )
                } else {
                    format!("{}{}", stage.short_label(lang), pct)
                }
            }
            AttachmentState::Ready {
                dimensions,
                byte_len,
                ..
            } => format!(
                "{}×{} · {}",
                dimensions[0],
                dimensions[1],
                format_bytes(*byte_len as u64)
            ),
            AttachmentState::Evicted { .. } => t(lang, TextKey::AttachLoading).to_owned(),
            AttachmentState::Failed { reason, .. } => reason.clone(),
        }
    }
}

/// Central store owning all photo attachment state machines and GPU textures.
#[derive(Default)]
pub struct AttachmentRegistry {
    items: HashMap<AttachmentId, AttachmentItem>,
    url_index: HashMap<String, AttachmentId>,
}

impl AttachmentRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, item: AttachmentItem) -> AttachmentId {
        let id = item.id;
        if let Some(url) = item.source.remote_url() {
            self.url_index.insert(url.to_owned(), id);
        }
        self.items.insert(id, item);
        id
    }

    pub fn find_by_url(&self, url: &str) -> Option<AttachmentId> {
        self.url_index.get(url).copied()
    }

    pub fn get(&self, id: AttachmentId) -> Option<&AttachmentItem> {
        self.items.get(&id)
    }

    pub fn remove(&mut self, id: AttachmentId) -> Option<AttachmentItem> {
        let removed = self.items.remove(&id);
        if let Some(item) = &removed {
            if let Some(url) = item.source.remote_url() {
                if self.url_index.get(url) == Some(&id) {
                    self.url_index.remove(url);
                }
            }
        }
        removed
    }

    pub fn mark_loading(
        &mut self,
        id: AttachmentId,
        attempt: u8,
        max_attempts: u8,
        stage: FetchStage,
        progress: Option<f32>,
    ) {
        if let Some(item) = self.items.get_mut(&id) {
            item.state = AttachmentState::Loading {
                attempt,
                max_attempts,
                stage,
                progress,
            };
        }
    }

    pub fn set_known_dimensions(&mut self, id: AttachmentId, dimensions: [u32; 2]) {
        if let Some(item) = self.items.get_mut(&id) {
            item.known_dimensions = Some(dimensions);
        }
    }

    pub fn mark_ready(
        &mut self,
        id: AttachmentId,
        texture: TextureHandle,
        dimensions: [u32; 2],
        origin: MediaOrigin,
        mime_type: String,
        raw_bytes: Vec<u8>,
    ) {
        if let Some(item) = self.items.get_mut(&id) {
            let byte_len = raw_bytes.len();
            // `ClipboardBytes` ve `DataUri` kaynakları ham baytları zaten `item.source` içinde
            // taşıdığından `Ready::raw_bytes` içinde ikinci bir kopya tutarak RAM'i ikiye katlama.
            let stored_raw = match &item.source {
                AttachmentSource::ClipboardBytes { .. } | AttachmentSource::DataUri { .. } => {
                    Vec::new()
                }
                _ => raw_bytes,
            };
            item.known_dimensions = Some(dimensions);
            item.last_used_at = Instant::now();
            item.state = AttachmentState::Ready {
                texture,
                dimensions,
                byte_len,
                origin,
                mime_type,
                raw_bytes: stored_raw,
            };
        }
    }

    pub fn touch(&mut self, id: AttachmentId) {
        if let Some(item) = self.items.get_mut(&id) {
            item.last_used_at = Instant::now();
        }
    }

    /// Artık hiçbir sohbette kullanılmayan yetim görselleri siler, etkin olmayan eski sohbetlerdeki
    /// GPU dokularını hem adet (`max_inactive_ready`) hem toplam VRAM bütçesi
    /// (`max_inactive_texture_bytes`) sınırına göre LRU sırasıyla boşaltır ve diskte yedeği
    /// bulunan gönderilmiş/alınmış görsellerin gereksiz RAM `raw_bytes` kopyalarını serbest bırakır.
    pub fn evict_unused_textures(
        &mut self,
        referenced_ids: &HashSet<AttachmentId>,
        protected_ids: &HashSet<AttachmentId>,
        composer_ids: &HashSet<AttachmentId>,
        max_inactive_ready: usize,
        max_inactive_texture_bytes: usize,
        media_cache_dir: &Path,
    ) -> usize {
        let mut freed = 0usize;

        // 1. Silinmiş sohbetlerden kalan sahipsiz kayıtları tamamen temizle
        let orphan_ids: Vec<AttachmentId> = self
            .items
            .iter()
            .filter(|(id, item)| {
                !referenced_ids.contains(id) && !protected_ids.contains(id) && !item.is_loading()
            })
            .map(|(id, _)| *id)
            .collect();
        for id in orphan_ids {
            if self.remove(id).is_some() {
                freed += 1;
            }
        }

        // 2. Diskte yerel dosya veya önbellek kopyası mevcut olan (ve composer yüklemesi beklemeyen)
        //    `Ready` öğelerin tekrarlı RAM `raw_bytes` tamponlarını serbest bırak (Save/Copy diskten okur)
        for (id, item) in &mut self.items {
            if composer_ids.contains(id) {
                continue;
            }
            let has_disk_backing = match &item.source {
                AttachmentSource::LocalFile { path } => path.is_file(),
                AttachmentSource::RemoteUrl { url } => {
                    cache_file_for_url(media_cache_dir, url).is_file()
                }
                AttachmentSource::ClipboardBytes { .. } | AttachmentSource::DataUri { .. } => true,
            };
            if has_disk_backing {
                if let AttachmentState::Ready { raw_bytes, .. } = &mut item.state {
                    if !raw_bytes.is_empty() {
                        raw_bytes.clear();
                        raw_bytes.shrink_to_fit();
                    }
                }
            }
        }

        // 3. Etkin olmayan sohbetlerdeki tüm yeniden yüklenebilir Ready dokuları (RemoteUrl,
        //    LocalFile, DataUri, ClipboardBytes dahil) adet + VRAM bütçesine göre LRU ile boşalt
        let mut inactive_ready: Vec<(AttachmentId, Instant, usize)> = self
            .items
            .iter()
            .filter(|(id, item)| !protected_ids.contains(id) && item.is_ready())
            .map(|(id, item)| (*id, item.last_used_at, item.estimated_gpu_texture_bytes()))
            .collect();

        // En yeni kullanılanlar başta kalsın, en eskiler sondan boşaltılsın
        inactive_ready.sort_by_key(|a| std::cmp::Reverse(a.1));

        let mut kept_count = 0usize;
        let mut kept_bytes = 0usize;
        let mut to_evict = Vec::new();
        for (id, _, est_bytes) in inactive_ready {
            if kept_count < max_inactive_ready
                && kept_bytes.saturating_add(est_bytes) <= max_inactive_texture_bytes
            {
                kept_count += 1;
                kept_bytes = kept_bytes.saturating_add(est_bytes);
            } else {
                to_evict.push(id);
            }
        }

        for id in to_evict {
            if let Some(item) = self.items.get_mut(&id) {
                if let AttachmentState::Ready {
                    dimensions,
                    mime_type,
                    ..
                } = &item.state
                {
                    let dims = *dimensions;
                    let mime = mime_type.clone();
                    item.state = AttachmentState::Evicted {
                        dimensions: dims,
                        mime_type: mime,
                    };
                    freed += 1;
                }
            }
        }

        freed
    }

    /// Aktif hale gelen sohbette daha önce GPU VRAM'den boşaltılmış görseller varsa
    /// yeniden yüklenmek üzere sıraya alır.
    pub fn restore_evicted(&mut self, ids: &[AttachmentId]) -> Vec<(AttachmentId, AttachmentSource)> {
        let mut to_reload = Vec::new();
        let now = Instant::now();
        for &id in ids {
            if let Some(item) = self.items.get_mut(&id) {
                item.last_used_at = now;
                if matches!(item.state, AttachmentState::Evicted { .. }) {
                    item.state = AttachmentState::Queued;
                    to_reload.push((id, item.source.clone()));
                }
            }
        }
        to_reload
    }

    pub fn mark_failed(
        &mut self,
        id: AttachmentId,
        reason: String,
        attempts_made: u8,
        can_retry: bool,
    ) {
        if let Some(item) = self.items.get_mut(&id) {
            item.state = AttachmentState::Failed {
                reason,
                attempts_made,
                can_retry,
            };
        }
    }

    pub fn reset_for_retry(&mut self, id: AttachmentId) -> Option<AttachmentSource> {
        let item = self.items.get_mut(&id)?;
        item.manual_retries = item.manual_retries.saturating_add(1);
        item.state = AttachmentState::Queued;
        Some(item.source.clone())
    }

    pub fn any_loading(&self) -> bool {
        self.items.values().any(AttachmentItem::is_loading)
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_item_does_not_affect_siblings() {
        let mut reg = AttachmentRegistry::new();
        let a = AttachmentId::next();
        let b = AttachmentId::next();
        reg.insert(AttachmentItem::new(
            a,
            "first.png",
            AttachmentSource::RemoteUrl {
                url: "https://lh3.googleusercontent.com/a".into(),
            },
            Some([800, 600]),
            None,
        ));
        reg.insert(AttachmentItem::new(
            b,
            "second.png",
            AttachmentSource::RemoteUrl {
                url: "https://lh3.googleusercontent.com/b".into(),
            },
            Some([1200, 800]),
            None,
        ));

        reg.mark_failed(a, "HTTP 403".into(), 3, true);
        reg.mark_loading(b, 1, 3, FetchStage::WebViewFetch, Some(0.5));

        assert!(reg.get(a).unwrap().is_failed());
        assert!(reg.get(b).unwrap().is_loading());
        assert!((reg.get(a).unwrap().aspect_ratio() - (4.0 / 3.0)).abs() < 0.01);
        assert!((reg.get(b).unwrap().aspect_ratio() - 1.5).abs() < 0.01);
    }

    #[test]
    fn evict_unused_textures_removes_orphans_and_restores_evicted() {
        let mut reg = AttachmentRegistry::new();
        let orphan = AttachmentId::next();
        let active_evicted = AttachmentId::next();

        reg.insert(AttachmentItem::new(
            orphan,
            "orphan.png",
            AttachmentSource::RemoteUrl {
                url: "https://lh3.googleusercontent.com/orphan".into(),
            },
            Some([640, 480]),
            None,
        ));
        reg.mark_failed(orphan, "old".into(), 1, false);

        reg.insert(AttachmentItem::new(
            active_evicted,
            "old_chat.png",
            AttachmentSource::RemoteUrl {
                url: "https://lh3.googleusercontent.com/old_chat".into(),
            },
            Some([1024, 768]),
            None,
        ));
        if let Some(item) = reg.items.get_mut(&active_evicted) {
            item.state = AttachmentState::Evicted {
                dimensions: [1024, 768],
                mime_type: "image/png".into(),
            };
        }

        let mut referenced = HashSet::new();
        referenced.insert(active_evicted);
        let protected = HashSet::new();
        let composer = HashSet::new();
        let tmp_cache = std::env::temp_dir();

        let freed = reg.evict_unused_textures(
            &referenced,
            &protected,
            &composer,
            MAX_INACTIVE_READY_TEXTURES,
            MAX_INACTIVE_TEXTURE_BYTES,
            &tmp_cache,
        );
        assert_eq!(freed, 1, "Sahipsiz ek tamamen kaldırılmalı");
        assert!(reg.get(orphan).is_none());
        assert!(reg.get(active_evicted).is_some());

        let to_reload = reg.restore_evicted(&[active_evicted]);
        assert_eq!(to_reload.len(), 1);
        assert_eq!(to_reload[0].0, active_evicted);
        assert!(reg.get(active_evicted).unwrap().is_loading());
    }

    #[test]
    fn clipboard_and_data_uri_load_encoded_bytes_without_duplicate_raw_buffer() {
        let mut reg = AttachmentRegistry::new();
        let id = AttachmentId::next();
        let sample = vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4];
        reg.insert(AttachmentItem::new(
            id,
            "pano.png",
            AttachmentSource::ClipboardBytes {
                bytes: sample.clone(),
                mime: "image/png".into(),
            },
            Some([100, 100]),
            None,
        ));
        let item = reg.get(id).unwrap();
        assert_eq!(
            item.load_encoded_bytes(&std::env::temp_dir()).as_deref(),
            Some(sample.as_slice())
        );
        assert_eq!(item.estimated_gpu_texture_bytes(), 100 * 100 * 4);
    }
}
