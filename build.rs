use flate2::write::DeflateEncoder;
use flate2::Compression;
use sha2::{Digest, Sha256};
use std::env;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

const VENDOR_FILES: &[(&str, &str)] = &[
    ("usque.exe", "usque.exe.deflate"),
    ("sing-box.exe", "sing-box.exe.deflate"),
    ("wintun.dll", "wintun.dll.deflate"),
    ("winws.exe", "winws.exe.deflate"),
    ("cygwin1.dll", "cygwin1.dll.deflate"),
    ("WinDivert.dll", "WinDivert.dll.deflate"),
    ("WinDivert64.sys", "WinDivert64.sys.deflate"),
    ("quic_initial_www_google_com.bin", "quic_initial_www_google_com.bin.deflate"),
    ("tls_clienthello_www_google_com.bin", "tls_clienthello_www_google_com.bin.deflate"),
];

fn main() {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").unwrap();
    let out_dir = env::var("OUT_DIR").unwrap();
    let vendor_dir = Path::new(&manifest_dir).join("vendor");
    let out_path = Path::new(&out_dir);

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=vendor");

    let mut manifest_lines = Vec::new();
    let mut embedded_count = 0usize;

    for &(src_name, dst_name) in VENDOR_FILES {
        let src_path = vendor_dir.join(src_name);
        let dst_path = out_path.join(dst_name);
        println!("cargo:rerun-if-changed={}", src_path.display());

        if src_path.exists() {
            let mut raw = Vec::new();
            File::open(&src_path)
                .expect("failed to open vendor file")
                .read_to_end(&mut raw)
                .expect("failed to read vendor file");

            let mut hasher = Sha256::new();
            hasher.update(&raw);
            let digest = format!("{:x}", hasher.finalize());

            let out_file = File::create(&dst_path).expect("failed to create compressed asset");
            let mut encoder = DeflateEncoder::new(out_file, Compression::best());
            encoder.write_all(&raw).expect("failed to compress asset");
            encoder.finish().expect("failed to finalize compressed asset");

            manifest_lines.push(format!(
                "(\"{src_name}\", \"{digest}\", true, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{dst_name}\")))"
            ));
            embedded_count += 1;
        } else {
            // Allow `cargo check` / `cargo test` even before vendor binaries are fetched
            fs::write(&dst_path, b"").expect("failed to create placeholder asset");
            manifest_lines.push(format!(
                "(\"{src_name}\", \"\", false, &[])"
            ));
        }
    }

    if embedded_count == 0 {
        println!("cargo:warning=No vendor binaries found in ./vendor; run scripts/fetch-vendor.ps1 before building release.");
    }

    let generated = format!(
        "pub const EMBEDDED_ASSETS: &[(&str, &str, bool, &[u8])] = &[\n    {}\n];\n",
        manifest_lines.join(",\n    ")
    );
    fs::write(out_path.join("embedded_assets.rs"), generated)
        .expect("failed to write embedded_assets.rs");

    embed_windows_icon(Path::new(&manifest_dir), out_path);
}

fn embed_windows_icon(manifest_dir: &Path, out_path: &Path) {
    let rc_path = manifest_dir.join("assets").join("app.rc");
    let ico_path = manifest_dir.join("assets").join("sidestep-gt.ico");
    println!("cargo:rerun-if-changed={}", rc_path.display());
    println!("cargo:rerun-if-changed={}", ico_path.display());

    if !rc_path.exists() || !ico_path.exists() {
        return;
    }

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let res_obj = out_path.join("app_res.o");
    let windres_candidates = [
        "windres",
        r"C:\Users\KIIT\scoop\apps\mingw\current\bin\windres.exe",
    ];
    for tool in windres_candidates {
        if let Ok(status) = std::process::Command::new(tool)
            .args([
                "-i",
                &rc_path.to_string_lossy(),
                "-o",
                &res_obj.to_string_lossy(),
                "-O",
                "coff",
            ])
            .status()
        {
            if status.success() && res_obj.exists() {
                println!("cargo:rustc-link-arg-bin=sidestep-gt={}", res_obj.display());
                return;
            }
        }
    }
    println!("cargo:warning=windres not found; executable icon resource skipped.");
}
