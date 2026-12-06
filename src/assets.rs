use flate2::read::DeflateDecoder;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

include!(concat!(env!("OUT_DIR"), "/embedded_assets.rs"));

#[derive(Debug, Clone)]
pub struct AssetStore {
    bin_dir: PathBuf,
}

impl AssetStore {
    pub fn new(bin_dir: PathBuf) -> Self {
        Self { bin_dir }
    }

    pub fn bin_dir(&self) -> &Path {
        &self.bin_dir
    }

    pub fn path_for(&self, name: &str) -> PathBuf {
        self.bin_dir.join(name)
    }

    pub fn is_embedded(name: &str) -> bool {
        EMBEDDED_ASSETS
            .iter()
            .any(|&(asset_name, _, present, _)| asset_name == name && present)
    }

    /// Extracts all embedded vendor binaries into `bin_dir`, skipping files whose
    /// on-disk SHA-256 already matches the embedded artifact.
    pub fn extract_all(&self) -> Result<Vec<PathBuf>, String> {
        fs::create_dir_all(&self.bin_dir)
            .map_err(|e| format!("Failed to create bin dir {}: {e}", self.bin_dir.display()))?;

        let mut extracted = Vec::new();

        for &(name, expected_sha256, present, compressed) in EMBEDDED_ASSETS {
            if !present {
                continue;
            }
            let target = self.bin_dir.join(name);
            if target.exists() && file_sha256(&target).ok().as_deref() == Some(expected_sha256) {
                extracted.push(target);
                continue;
            }

            let raw = decompress_deflate(compressed)
                .map_err(|e| format!("Failed to decompress {name}: {e}"))?;

            let actual = bytes_sha256(&raw);
            if actual != expected_sha256 {
                return Err(format!(
                    "Checksum mismatch for embedded asset {name}: expected {expected_sha256}, got {actual}"
                ));
            }

            let tmp = self.bin_dir.join(format!("{name}.tmp"));
            fs::write(&tmp, &raw)
                .map_err(|e| format!("Failed to write {}: {e}", tmp.display()))?;
            if target.exists() {
                let _ = fs::remove_file(&target);
            }
            fs::rename(&tmp, &target)
                .map_err(|e| format!("Failed to finalize {}: {e}", target.display()))?;
            extracted.push(target);
        }

        Ok(extracted)
    }
}

pub fn decompress_deflate(compressed: &[u8]) -> Result<Vec<u8>, std::io::Error> {
    let mut decoder = DeflateDecoder::new(compressed);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out)?;
    Ok(out)
}

pub fn bytes_sha256(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    format!("{:x}", hasher.finalize())
}

pub fn file_sha256(path: &Path) -> Result<String, std::io::Error> {
    let data = fs::read(path)?;
    Ok(bytes_sha256(&data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::DeflateEncoder;
    use flate2::Compression;
    use std::io::Write;

    #[test]
    fn deflate_roundtrip_and_sha256() {
        let sample = b"sidestep-gt-asset-verification-payload";
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(sample).unwrap();
        let compressed = enc.finish().unwrap();
        let restored = decompress_deflate(&compressed).unwrap();
        assert_eq!(restored, sample);
        assert_eq!(bytes_sha256(&restored), bytes_sha256(sample));
    }

    #[test]
    fn embedded_vendor_assets_extract_and_verify() {
        let dir = std::env::temp_dir().join(format!("sidestep_assets_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = AssetStore::new(dir.clone());
        let extracted = store.extract_all().unwrap();
        assert!(AssetStore::is_embedded("usque.exe"));
        assert!(AssetStore::is_embedded("sing-box.exe"));
        assert!(AssetStore::is_embedded("wintun.dll"));
        assert!(AssetStore::is_embedded("winws.exe"));
        assert!(AssetStore::is_embedded("cygwin1.dll"));
        assert!(extracted.len() >= 9);
        assert!(store.path_for("wintun.dll").exists());
        assert!(store.path_for("cygwin1.dll").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
