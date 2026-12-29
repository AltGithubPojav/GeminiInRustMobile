//! Yalnızca ilk açılışta (cold start) tek sefer çalışan hafif, sessiz GitHub sürüm kontrolü.
//!
//! - Süreç ömrü boyunca atomik kilit (`ColdStartGuard`) ile en fazla 1 kez çalışır;
//!   pencere odağı, sistem tepsisinden geri açma veya sohbet geçişi asla yeniden tetiklemez.
//! - Çerezsiz, HTTPS-only (TLS 1.2+), 6 saniye zaman aşımlı tek bir GET isteği atar.
//! - Hata, çevrimdışı durum veya rate-limit anında tamamen sessiz kalır; yeniden deneme yapmaz.
//! - Kendi kendine indirme veya dosya değiştirme yapmaz; yalnızca doğrulanmış GitHub release
//!   sayfasını varsayılan tarayıcıda açmak üzere bilgi döndürür.

use crate::utils::privacy::is_safe_external_url;
use crossbeam_channel::{bounded, Receiver};
use serde::Deserialize;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::runtime::Handle;
use url::Url;

pub const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/MICA-IR/GeminiInRust/releases/latest";
pub const GITHUB_RELEASES_FALLBACK_URL: &str =
    "https://github.com/MICA-IR/GeminiInRust/releases/latest";

const UPDATE_REQUEST_TIMEOUT: Duration = Duration::from_secs(6);
const UPDATE_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_RELEASE_JSON_BYTES: usize = 256 * 1024;
const USER_AGENT: &str = concat!("GeminiInRust/", env!("CARGO_PKG_VERSION"));

/// Süreç boyunca yalnızca bir kez geçişe izin veren atomik cold-start kilidi.
pub struct ColdStartGuard {
    triggered: AtomicBool,
}

impl ColdStartGuard {
    pub const fn new() -> Self {
        Self {
            triggered: AtomicBool::new(false),
        }
    }

    /// Yalnızca ilk çağrıda `true` döner; sonraki tüm çağrılar `false` döndürerek
    /// ikinci bir ağ isteğinin başlamasını kesin olarak engeller.
    pub fn claim_once(&self) -> bool {
        !self.triggered.swap(true, Ordering::AcqRel)
    }

    #[cfg(test)]
    pub fn is_claimed(&self) -> bool {
        self.triggered.load(Ordering::Acquire)
    }
}

static PROCESS_COLD_START_GUARD: ColdStartGuard = ColdStartGuard::new();

/// Sayısal `(major, minor, patch)` SemVer gösterimi (`1.10.0 > 1.3.0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl SemVer {
    /// `v1.4.0`, `V1.10.0`, `1.3.0` gibi kararlı SemVer etiketlerini ayrıştırır.
    /// Prerelease (`-alpha`, `-beta`, `-rc.1` vb.) veya geçersiz biçimleri reddeder (`None`).
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let no_prefix = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        if no_prefix.is_empty() {
            return None;
        }
        // Prerelease sürümler (`1.4.0-rc.1`, `1.4.0-beta`) kararlı güncelleme sayılmaz
        let core = no_prefix.split('+').next().unwrap_or(no_prefix);
        if core.contains('-') {
            return None;
        }

        let mut parts = core.split('.');
        let major_s = parts.next()?;
        let minor_s = parts.next()?;
        let patch_s = parts.next().unwrap_or("0");
        if parts.next().is_some() {
            return None;
        }

        let parse_u64 = |s: &str| -> Option<u64> {
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            s.parse::<u64>().ok()
        };

        Some(Self {
            major: parse_u64(major_s)?,
            minor: parse_u64(minor_s)?,
            patch: parse_u64(patch_s)?,
        })
    }

    pub fn display_tag(self) -> String {
        format!("v{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Kullanıcıya gösterilecek teyitli yeni sürüm bilgisi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateAvailable {
    pub version: SemVer,
    pub display_tag: String,
    pub release_url: String,
}

#[derive(Debug, Deserialize)]
struct GitHubLatestRelease {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

/// Yalnızca `https://github.com/MICA-IR/GeminiInRust/...` adresine izin verir;
/// farklı alan adı/şema veya eksik URL durumunda güvenli yedek release bağlantısını döndürür.
pub fn sanitize_github_release_url(candidate: Option<&str>) -> String {
    let Some(raw) = candidate.map(str::trim).filter(|s| !s.is_empty()) else {
        return GITHUB_RELEASES_FALLBACK_URL.to_owned();
    };
    if !is_safe_external_url(raw) {
        return GITHUB_RELEASES_FALLBACK_URL.to_owned();
    }
    let Ok(parsed) = Url::parse(raw) else {
        return GITHUB_RELEASES_FALLBACK_URL.to_owned();
    };
    let host_ok = parsed.scheme() == "https"
        && parsed
            .host_str()
            .map(|h| h.eq_ignore_ascii_case("github.com"))
            .unwrap_or(false);
    let path_lower = parsed.path().to_ascii_lowercase();
    let repo_path_ok = path_lower == "/mica-ir/geminiinrust"
        || path_lower.starts_with("/mica-ir/geminiinrust/");

    if host_ok && repo_path_ok {
        parsed.to_string()
    } else {
        GITHUB_RELEASES_FALLBACK_URL.to_owned()
    }
}

/// GitHub API yanıtını ayrıştırır; draft/prerelease kayıtlarını eler ve yalnızca
/// uzaktaki kararlı SemVer `current_version`'dan kesin olarak büyükse `Some(UpdateAvailable)` döner.
pub fn evaluate_release_json(body: &str, current_version: &str) -> Option<UpdateAvailable> {
    if body.len() > MAX_RELEASE_JSON_BYTES {
        return None;
    }
    let current = SemVer::parse(current_version)?;
    let release: GitHubLatestRelease = serde_json::from_str(body).ok()?;
    if release.draft || release.prerelease {
        return None;
    }
    let remote = SemVer::parse(&release.tag_name)?;
    if remote <= current {
        return None;
    }
    Some(UpdateAvailable {
        version: remote,
        display_tag: remote.display_tag(),
        release_url: sanitize_github_release_url(release.html_url.as_deref()),
    })
}

fn is_allowed_github_api_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    h == "api.github.com" || h == "github.com"
}

fn build_github_safe_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 3 {
            return attempt.error("too many redirects");
        }
        let target = attempt.url();
        let is_https = target.scheme() == "https";
        let allowed_host = target
            .host_str()
            .map(is_allowed_github_api_host)
            .unwrap_or(false);
        if is_https && allowed_host {
            attempt.follow()
        } else {
            attempt.error("blocked non-GitHub redirect")
        }
    })
}

async fn fetch_latest_release_once(current_version: &'static str) -> Option<UpdateAvailable> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .redirect(build_github_safe_redirect_policy())
        .timeout(UPDATE_REQUEST_TIMEOUT)
        .connect_timeout(UPDATE_CONNECT_TIMEOUT)
        .user_agent(USER_AGENT)
        .build()
        .ok()?;

    let resp = client
        .get(GITHUB_LATEST_RELEASE_API)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .ok()?;

    if !resp.status().is_success() {
        return None;
    }
    if let Some(len) = resp.content_length() {
        if len > MAX_RELEASE_JSON_BYTES as u64 {
            return None;
        }
    }

    let body = resp.text().await.ok()?;
    evaluate_release_json(&body, current_version)
}

/// Uygulama ilk kez açıldığında (cold start) **yalnızca 1 kez** arka plan güncelleme
/// kontrolünü başlatır. Yeni sürüm varsa sonucu kanala bırakıp **tek seferlik**
/// `egui_ctx.request_repaint()` çağırır; hata/çevrimdışı durumda tamamen sessizce kapanır.
pub fn spawn_cold_start_update_check(
    rt_handle: &Handle,
    egui_ctx: egui::Context,
) -> Option<Receiver<UpdateAvailable>> {
    if !PROCESS_COLD_START_GUARD.claim_once() {
        return None;
    }

    let (tx, rx) = bounded(1);
    rt_handle.spawn(async move {
        if let Some(update) = fetch_latest_release_once(env!("CARGO_PKG_VERSION")).await {
            if tx.send(update).is_ok() {
                egui_ctx.request_repaint();
            }
        }
    });

    Some(rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_compares_numerically_and_rejects_prereleases() {
        let v1_3 = SemVer::parse("1.3.0").unwrap();
        let v1_10 = SemVer::parse("v1.10.0").unwrap();
        let v2_0 = SemVer::parse("V2.0.0").unwrap();

        assert!(
            v1_10 > v1_3,
            "Sayısal SemVer karşılaştırmasında 1.10.0 > 1.3.0 olmalı"
        );
        assert!(v2_0 > v1_10);
        assert_eq!(SemVer::parse("v1.3.0"), Some(v1_3));
        assert_eq!(v1_10.display_tag(), "v1.10.0");

        // Prerelease veya bozuk etiketler reddedilmeli
        assert!(SemVer::parse("v1.4.0-rc.1").is_none());
        assert!(SemVer::parse("1.4.0-beta.2").is_none());
        assert!(SemVer::parse("v1.4.0-alpha").is_none());
        assert!(SemVer::parse("").is_none());
        assert!(SemVer::parse("latest").is_none());
        assert!(SemVer::parse("v+1.4.0").is_none());
        assert!(SemVer::parse("v1.2.3.4").is_none());
    }

    #[test]
    fn evaluate_release_json_filters_draft_prerelease_equal_and_older_versions() {
        // 1. Yeni sürüm (1.10.0 > 1.3.0) kabul edilmeli ve geçerli html_url korunmalı
        let newer = r#"{
            "tag_name": "v1.10.0",
            "html_url": "https://github.com/MICA-IR/GeminiInRust/releases/tag/v1.10.0",
            "draft": false,
            "prerelease": false
        }"#;
        let found = evaluate_release_json(newer, "1.3.0").expect("v1.10.0 daha yeni sayılmalı");
        assert_eq!(found.display_tag, "v1.10.0");
        assert_eq!(
            found.release_url,
            "https://github.com/MICA-IR/GeminiInRust/releases/tag/v1.10.0"
        );

        // 2. Eşit sürüm yok sayılmalı
        let equal = r#"{"tag_name":"v1.3.0","draft":false,"prerelease":false}"#;
        assert!(evaluate_release_json(equal, "1.3.0").is_none());

        // 3. Eski sürüm yok sayılmalı
        let older = r#"{"tag_name":"v1.2.9","draft":false,"prerelease":false}"#;
        assert!(evaluate_release_json(older, "1.3.0").is_none());

        // 4. Draft veya prerelease işaretli sürümler yok sayılmalı
        let draft = r#"{"tag_name":"v2.0.0","draft":true,"prerelease":false}"#;
        assert!(evaluate_release_json(draft, "1.3.0").is_none());

        let pre_flag = r#"{"tag_name":"v2.0.0","draft":false,"prerelease":true}"#;
        assert!(evaluate_release_json(pre_flag, "1.3.0").is_none());

        let pre_tag = r#"{"tag_name":"v2.0.0-rc.1","draft":false,"prerelease":false}"#;
        assert!(evaluate_release_json(pre_tag, "1.3.0").is_none());

        // 5. Şüpheli / repo-dışı html_url güvenli yedeğe düşmeli
        let bad_url = r#"{
            "tag_name": "v1.4.0",
            "html_url": "https://evil.example.com/payload.exe",
            "draft": false,
            "prerelease": false
        }"#;
        let safe = evaluate_release_json(bad_url, "1.3.0").unwrap();
        assert_eq!(safe.release_url, GITHUB_RELEASES_FALLBACK_URL);
    }

    #[test]
    fn cold_start_guard_claims_strictly_once() {
        let guard = ColdStartGuard::new();
        assert!(!guard.is_claimed());
        assert!(guard.claim_once(), "İlk cold-start çağrısı izin almalı");
        assert!(guard.is_claimed());
        assert!(
            !guard.claim_once(),
            "İkinci çağrı (odak/geri açma/sohbet değişimi) kesinlikle reddedilmeli"
        );
        assert!(!guard.claim_once());
    }
}
