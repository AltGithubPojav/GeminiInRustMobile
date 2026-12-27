//! Windows derleme yardımcısı (GNU `windres` ve MSVC `rc.exe` tam taşınabilir):
//! 1. `assets/fonts/` klasöründeki isteğe bağlı Google Sans fontlarını tarar; dosya yoksa
//!    sıfır hatayla `None` üretir ve uygulama temiz sistem fontlarıyla (`Segoe UI`) çalışır.
//! 2. `assets/Google_Gemini_icon_2025.svg` dosyasından çoklu çözünürlüklü
//!    (16, 32, 48, 64, 256 px) gerçek bir Windows `.ico` üretir ve hedef ortama göre
//!    (`x86_64-pc-windows-gnu` -> `windres`, `x86_64-pc-windows-msvc` -> `rc.exe` / `llvm-rc`)
//!    `IDI_ICON1` kaynak ikonu olarak doğrudan `gemini-desktop.exe` ikilisine gömer.
//! 3. `webview2-com-sys` için gerekli `WebView2Loader.dll` dosyasını hem GNU hem MSVC
//!    hedeflerinde otomatik olarak `target/<profile>/` klasöründeki `.exe` yanına kopyalar.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const ICON_SIZES: [u32; 5] = [16, 32, 48, 64, 256];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/Google_Gemini_icon_2025.svg");
    if Path::new("assets/fonts").exists() {
        println!("cargo:rerun-if-changed=assets/fonts");
    }

    let Ok(out_dir) = env::var("OUT_DIR").map(PathBuf::from) else {
        return;
    };

    // 0. assets/fonts altındaki isteğe bağlı Google Sans (ve varsa Plus Jakarta Sans) fontlarını göm
    generate_embedded_fonts_module(&out_dir);

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    // 1. Gerçek Gemini SVG logosundan çoklu çözünürlüklü .ico üret ve .exe'ye göm (GNU + MSVC)
    embed_windows_exe_icon(&out_dir, &target_arch, &target_env);

    // 2. WebView2Loader.dll dosyasını tüm Windows hedeflerinde (.exe yanına) yerleştir
    stage_webview2_loader(&out_dir, &target_arch);
}

/// `assets/fonts/` içindeki tüm `GoogleSans*.ttf` ve `GoogleSansText*.ttf`
/// (`Regular`, `Medium`, `Bold`) dosyalarını otomatik tarayıp `OUT_DIR/embedded_fonts.rs`
/// içine `include_bytes!` ile gömer.
fn generate_embedded_fonts_module(out_dir: &Path) {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    let fonts_dir = manifest_dir.join("assets").join("fonts");

    let pick = |candidates: &[&str]| -> Option<String> {
        if !fonts_dir.is_dir() {
            return None;
        }
        let mut found = None;
        for name in candidates {
            let p = fonts_dir.join(name);
            if p.is_file() {
                println!("cargo:rerun-if-changed={}", p.display());
                if found.is_none() {
                    found = Some((*name).to_owned());
                }
            }
        }
        found
    };

    let text_regular = pick(&[
        "GoogleSansText-Regular.ttf",
        "GoogleSans-Text-Regular.ttf",
    ]);
    let regular = pick(&[
        "GoogleSans-Regular.ttf",
        "GoogleSansFlex-Regular.ttf",
        "GoogleSansDisplay-Regular.ttf",
        "PlusJakartaSans-Regular.ttf",
    ]);
    let medium = pick(&[
        "GoogleSans-Medium.ttf",
        "GoogleSansText-Medium.ttf",
        "GoogleSansFlex-Medium.ttf",
        "GoogleSansDisplay-Medium.ttf",
        "PlusJakartaSans-Medium.ttf",
        "PlusJakartaSans-SemiBold.ttf",
    ]);
    let bold = pick(&[
        "GoogleSans-Bold.ttf",
        "GoogleSansText-Bold.ttf",
        "GoogleSansFlex-Bold.ttf",
        "GoogleSansDisplay-Bold.ttf",
        "PlusJakartaSans-Bold.ttf",
    ]);

    let fmt_opt = |opt: Option<String>| -> String {
        match opt {
            Some(file_name) => {
                format!(
                    "Some(include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/assets/fonts/{file_name}\")))"
                )
            }
            None => "None".to_owned(),
        }
    };

    let code = format!(
        "// build.rs tarafından assets/fonts/ içeriğine göre otomatik üretildi.\n\
         pub const GOOGLE_SANS_TEXT_REGULAR: Option<&[u8]> = {};\n\
         pub const GOOGLE_SANS_REGULAR: Option<&[u8]> = {};\n\
         pub const GOOGLE_SANS_MEDIUM: Option<&[u8]> = {};\n\
         pub const GOOGLE_SANS_BOLD: Option<&[u8]> = {};\n",
        fmt_opt(text_regular),
        fmt_opt(regular),
        fmt_opt(medium),
        fmt_opt(bold),
    );

    let dest = out_dir.join("embedded_fonts.rs");
    if let Err(err) = fs::write(&dest, code) {
        println!("cargo:warning=embedded_fonts.rs yazılamadı: {err}");
    }
}

fn embed_windows_exe_icon(out_dir: &Path, target_arch: &str, target_env: &str) {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    let svg_path = manifest_dir.join("assets").join("Google_Gemini_icon_2025.svg");
    let Ok(svg_bytes) = fs::read(&svg_path) else {
        println!(
            "cargo:warning=İkon kaynağı bulunamadı: {}",
            svg_path.display()
        );
        return;
    };

    let Some(ico_bytes) = build_multi_res_ico_from_svg(&svg_bytes, &ICON_SIZES) else {
        println!("cargo:warning=SVG dosyasından çoklu çözünürlüklü .ico üretilemedi");
        return;
    };

    let ico_path = out_dir.join("gemini_desktop.ico");
    if let Err(err) = fs::write(&ico_path, &ico_bytes) {
        println!("cargo:warning=.ico dosyası yazılamadı: {err}");
        return;
    }

    let rc_path = out_dir.join("gemini_desktop.rc");
    // IDI_ICON1 = 1: Windows Gezgini, Görev Çubuğu ve Alt+Tab tarafından birincil ikon seçilir
    let rc_content = "#define IDI_ICON1 1\nIDI_ICON1 ICON \"gemini_desktop.ico\"\n";
    if let Err(err) = fs::write(&rc_path, rc_content) {
        println!("cargo:warning=.rc kaynak betiği yazılamadı: {err}");
        return;
    }

    if target_env == "msvc" {
        let res_file = out_dir.join("gemini_desktop_icon.res");
        let compiled = compile_rc_msvc(&rc_path, &res_file, out_dir, target_arch);
        if compiled && res_file.is_file() {
            println!(
                "cargo:rustc-link-arg-bin=gemini-desktop={}",
                res_file.display()
            );
        } else {
            println!(
                "cargo:warning=rc.exe ile MSVC .exe ikon kaynağı derlenemedi; çalışma zamanı WM_SETICON kullanılacak"
            );
        }
        return;
    }

    let res_obj = out_dir.join("gemini_desktop_icon.o");
    let windres_target = match target_arch {
        "x86_64" => Some("pe-x86-64"),
        "x86" => Some("pe-i386"),
        _ => None,
    };

    let candidates = ["windres", "x86_64-w64-mingw32-windres"];
    let mut compiled = false;
    for tool in candidates {
        let mut cmd = Command::new(tool);
        cmd.arg("-I").arg(out_dir).arg("-O").arg("coff");
        if let Some(t) = windres_target {
            cmd.arg("--target").arg(t);
        }
        cmd.arg("-i").arg(&rc_path).arg("-o").arg(&res_obj);

        match cmd.status() {
            Ok(status) if status.success() => {
                compiled = true;
                break;
            }
            _ => continue,
        }
    }

    if compiled && res_obj.is_file() {
        // Yalnızca ana ikiliye bağla (test hedefleriyle çakışmadan PE .rsrc bölümüne gömer)
        println!(
            "cargo:rustc-link-arg-bin=gemini-desktop={}",
            res_obj.display()
        );
    } else {
        println!(
            "cargo:warning=windres ile .exe ikon kaynağı derlenemedi; görev çubuğu çalışma zamanı WM_SETICON kullanacak"
        );
    }
}

/// MSVC ortamında (`windows-latest` GitHub Actions vb.) `rc.exe` veya `llvm-rc` bularak
/// `.rc` kaynağını `.res` dosyasına derler.
fn compile_rc_msvc(rc_path: &Path, res_file: &Path, include_dir: &Path, target_arch: &str) -> bool {
    let mut tool_candidates: Vec<PathBuf> = vec![PathBuf::from("rc.exe"), PathBuf::from("llvm-rc")];

    let sdk_arch = match target_arch {
        "x86_64" => "x64",
        "x86" => "x86",
        "aarch64" => "arm64",
        _ => "x64",
    };

    // Windows 10/11 SDK altındaki rc.exe kurulumlarını tara (PATH'te ekli olmasa bile bulur)
    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = fs::read_dir(kits_bin) {
        let mut versions: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        versions.sort();
        for ver_dir in versions.into_iter().rev() {
            let candidate = ver_dir.join(sdk_arch).join("rc.exe");
            if candidate.is_file() {
                tool_candidates.push(candidate);
            }
        }
    }

    for tool in tool_candidates {
        let mut cmd = Command::new(&tool);
        cmd.arg("/nologo")
            .arg("/I")
            .arg(include_dir)
            .arg("/fo")
            .arg(res_file)
            .arg(rc_path);
        if let Ok(status) = cmd.status() {
            if status.success() && res_file.is_file() {
                return true;
            }
        }
    }

    false
}

/// Verilen SVG'yi istenen boyutlarda rasterize ederek geçerli bir Windows `.ico` (32bpp BGRA DIB)
/// bayt akışına dönüştürür.
fn build_multi_res_ico_from_svg(svg_bytes: &[u8], sizes: &[u32]) -> Option<Vec<u8>> {
    let opts = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(svg_bytes, &opts).ok()?;
    let tree_size = tree.size();
    if tree_size.width() <= 0.0 || tree_size.height() <= 0.0 {
        return None;
    }

    let mut entries: Vec<(u32, Vec<u8>)> = Vec::with_capacity(sizes.len());
    for &side in sizes {
        let mut pixmap = resvg::tiny_skia::Pixmap::new(side, side)?;
        let sx = side as f32 / tree_size.width();
        let sy = side as f32 / tree_size.height();
        let scale = sx.min(sy);
        let tx = (side as f32 - tree_size.width() * scale) * 0.5;
        let ty = (side as f32 - tree_size.height() * scale) * 0.5;
        let transform =
            resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(tx, ty);
        resvg::render(&tree, transform, &mut pixmap.as_mut());

        let dib = encode_ico_dib_32bpp(pixmap.data(), side);
        entries.push((side, dib));
    }

    let count = entries.len() as u16;
    let header_size = 6usize + (entries.len() * 16);
    let total_payload: usize = entries.iter().map(|(_, d)| d.len()).sum();
    let mut ico = Vec::with_capacity(header_size + total_payload);

    // ICONDIR (6 bayt)
    ico.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // idType = 1 (ICO)
    ico.extend_from_slice(&count.to_le_bytes()); // idCount

    // ICONDIRENTRY dizisi (her biri 16 bayt)
    let mut offset = header_size as u32;
    for (side, dib) in &entries {
        let dim_byte = if *side >= 256 { 0u8 } else { *side as u8 };
        ico.push(dim_byte); // bWidth
        ico.push(dim_byte); // bHeight
        ico.push(0); // bColorCount
        ico.push(0); // bReserved
        ico.extend_from_slice(&1u16.to_le_bytes()); // wPlanes
        ico.extend_from_slice(&32u16.to_le_bytes()); // wBitCount
        ico.extend_from_slice(&(dib.len() as u32).to_le_bytes()); // dwBytesInRes
        ico.extend_from_slice(&offset.to_le_bytes()); // dwImageOffset
        offset += dib.len() as u32;
    }

    for (_, dib) in entries {
        ico.extend_from_slice(&dib);
    }

    Some(ico)
}

/// Premultiplied RGBA piksellerinden ICO uyumlu 32-bit BGRA `BITMAPINFOHEADER` + XOR + AND maskesi üretir.
fn encode_ico_dib_32bpp(premul_rgba: &[u8], side: u32) -> Vec<u8> {
    let w = side as usize;
    let h = side as usize;
    let xor_len = w * h * 4;
    let and_stride = (side.div_ceil(32) * 4) as usize;
    let and_len = and_stride * h;
    let mut out = Vec::with_capacity(40 + xor_len + and_len);

    // BITMAPINFOHEADER (40 bayt)
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(side as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&((side * 2) as i32).to_le_bytes()); // biHeight (XOR + AND)
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    out.extend_from_slice(&((xor_len + and_len) as u32).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    out.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    // Bottom-up 32bpp unpremultiplied BGRA XOR haritası
    for y in (0..h).rev() {
        for x in 0..w {
            let idx = (y * w + x) * 4;
            let pr = premul_rgba[idx];
            let pg = premul_rgba[idx + 1];
            let pb = premul_rgba[idx + 2];
            let a = premul_rgba[idx + 3];
            let (r, g, b) = if a == 0 {
                (0, 0, 0)
            } else if a == 255 {
                (pr, pg, pb)
            } else {
                let af = a as f32 / 255.0;
                (
                    ((pr as f32 / af).min(255.0)).round() as u8,
                    ((pg as f32 / af).min(255.0)).round() as u8,
                    ((pb as f32 / af).min(255.0)).round() as u8,
                )
            };
            out.push(b);
            out.push(g);
            out.push(r);
            out.push(a);
        }
    }

    // Bottom-up 1bpp AND şeffaflık maskesi (tamamen saydam piksellerde bit = 1)
    let mut and_mask = vec![0u8; and_len];
    for y in 0..h {
        let src_y = h - 1 - y;
        let row_offset = y * and_stride;
        for x in 0..w {
            let a = premul_rgba[(src_y * w + x) * 4 + 3];
            if a == 0 {
                and_mask[row_offset + (x / 8)] |= 1 << (7 - (x % 8));
            }
        }
    }
    out.extend_from_slice(&and_mask);

    out
}

fn stage_webview2_loader(out_dir: &Path, target_arch: &str) {
    let arch_dir = match target_arch {
        "x86_64" => "x64",
        "x86" => "x86",
        "aarch64" => "arm64",
        _ => return,
    };

    let Some(build_dir) = find_ancestor_named(out_dir, "build") else {
        return;
    };
    let Some(profile_dir) = build_dir.parent() else {
        return;
    };

    let dest_dll = profile_dir.join("WebView2Loader.dll");
    println!("cargo:rerun-if-changed={}", dest_dll.display());
    if dest_dll.is_file() {
        return;
    }

    if let Some(src_dll) = find_webview2_loader(&build_dir, arch_dir) {
        if let Err(err) = fs::copy(&src_dll, &dest_dll) {
            println!("cargo:warning=WebView2Loader.dll kopyalanamadı: {err}");
        }
    } else {
        println!("cargo:warning={arch_dir} WebView2Loader.dll kaynağı bulunamadı");
    }
}

fn find_ancestor_named(start: &Path, target_name: &str) -> Option<PathBuf> {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        if dir.file_name().and_then(|n| n.to_str()) == Some(target_name) {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

fn find_webview2_loader(build_dir: &Path, arch: &str) -> Option<PathBuf> {
    let nested_root = build_dir.join("webview2-com-sys");
    if let Ok(entries) = fs::read_dir(&nested_root) {
        for entry in entries.flatten() {
            let candidate = entry.path().join("out").join(arch).join("WebView2Loader.dll");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    if let Ok(entries) = fs::read_dir(build_dir) {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with("webview2-com-sys-")
            {
                let candidate = entry.path().join("out").join(arch).join("WebView2Loader.dll");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    let cargo_home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("USERPROFILE").map(|u| PathBuf::from(u).join(".cargo")))?;
    let registry_src = cargo_home.join("registry").join("src");
    if let Ok(indices) = fs::read_dir(&registry_src) {
        for index_dir in indices.flatten() {
            if let Ok(crates) = fs::read_dir(index_dir.path()) {
                for crate_dir in crates.flatten() {
                    if crate_dir
                        .file_name()
                        .to_string_lossy()
                        .starts_with("webview2-com-sys-")
                    {
                        let candidate = crate_dir.path().join(arch).join("WebView2Loader.dll");
                        if candidate.is_file() {
                            return Some(candidate);
                        }
                    }
                }
            }
        }
    }

    None
}
