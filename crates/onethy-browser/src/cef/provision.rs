use crate::events::BrowserEvent;
use crate::{BrowserError, BrowserResult};
use flate2::read::DeflateDecoder;
use serde::{Deserialize, Serialize};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use tokio::sync::broadcast;

pub const DEFAULT_MANIFEST_URL: &str =
    "https://raw.githubusercontent.com/danie2022157-ui/onethy-code-rust/main/browser-engine/manifest.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallStage {
    Idle,
    Checking,
    Downloading,
    Validating,
    Extracting,
    Initializing,
    Ready,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallProgress {
    pub stage: InstallStage,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub message: String,
}

impl Default for InstallProgress {
    fn default() -> Self {
        Self {
            stage: InstallStage::Idle,
            downloaded_bytes: 0,
            total_bytes: None,
            message: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserManifest {
    pub version: String,
    pub publisher: String,
    #[serde(default)]
    pub signature: Option<String>,
    pub artifacts: Vec<ManifestArtifact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestArtifact {
    pub os: String,
    pub arch: String,
    pub url: String,
    pub sha256: String,
    pub executable_rel_path: String,
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProvisionStatus {
    pub installed: bool,
    pub executable_path: Option<String>,
    pub source: String,
    pub version: Option<String>,
    pub cache_dir: String,
    pub manifest_url: String,
    pub progress: InstallProgress,
}

/// Independent OnethyCode CEF runtime provisioner.
///
/// Discovery order (strictly independent of third-party app installations):
/// 1. Explicit `ONETHY_BROWSER_ENGINE` environment variable.
/// 2. OnethyCode's own verified cache (`<data_dir>/browser-engine/<version>/...`).
/// 3. On-demand download via OnethyCode manifest with SHA-256 integrity verification.
pub struct EngineProvisioner {
    cache_dir: PathBuf,
    manifest_url: String,
    progress: Arc<RwLock<InstallProgress>>,
    events: broadcast::Sender<BrowserEvent>,
}

impl EngineProvisioner {
    pub fn new(data_dir: &Path, events: broadcast::Sender<BrowserEvent>) -> Self {
        let cache_dir = data_dir.join("browser-engine");
        let manifest_url = std::env::var("ONETHY_BROWSER_MANIFEST_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_MANIFEST_URL.to_string());
        Self {
            cache_dir,
            manifest_url,
            progress: Arc::new(RwLock::new(InstallProgress::default())),
            events,
        }
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn manifest_url(&self) -> &str {
        &self.manifest_url
    }

    pub fn progress(&self) -> InstallProgress {
        self.progress
            .read()
            .map(|p| p.clone())
            .unwrap_or_default()
    }

    /// Resolves an installed executable via:
    /// 1. `ONETHY_BROWSER_ENGINE` env var
    /// 2. Bundled next to the OnethyCode executable (`<exe_dir>/browser-engine`)
    /// 3. OnethyCode's own cache directory (`<data_dir>/browser-engine`)
    pub fn resolve_installed(&self) -> Option<(PathBuf, String, Option<String>)> {
        if let Ok(explicit) = std::env::var("ONETHY_BROWSER_ENGINE") {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() {
                let path = PathBuf::from(trimmed);
                if path.is_file() {
                    return Some((path, "env:ONETHY_BROWSER_ENGINE".to_string(), None));
                }
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let bundled = dir.join("browser-engine");
                if let Some((path, version)) = scan_cache_for_executable(&bundled) {
                    return Some((path, "onethycode-bundled".to_string(), version));
                }
            }
        }
        if let Some((path, version)) = scan_cache_for_executable(&self.cache_dir) {
            return Some((path, "onethycode-cache".to_string(), version));
        }
        None
    }

    pub fn status(&self) -> ProvisionStatus {
        let resolved = self.resolve_installed();
        ProvisionStatus {
            installed: resolved.is_some(),
            executable_path: resolved
                .as_ref()
                .map(|(p, _, _)| p.to_string_lossy().to_string()),
            source: resolved
                .as_ref()
                .map(|(_, s, _)| s.clone())
                .unwrap_or_else(|| "not_installed".to_string()),
            version: resolved.and_then(|(_, _, v)| v),
            cache_dir: self.cache_dir.to_string_lossy().to_string(),
            manifest_url: self.manifest_url.clone(),
            progress: self.progress(),
        }
    }

    /// Installs the CEF runtime into OnethyCode's own cache using a manifest JSON URL
    /// with full SHA-256 verification before extraction.
    pub async fn install_from_manifest(
        &self,
        manifest_url_override: Option<&str>,
    ) -> BrowserResult<PathBuf> {
        let url = manifest_url_override.unwrap_or(&self.manifest_url);
        self.set_progress(
            InstallStage::Checking,
            0,
            None,
            "Verificando manifesto do motor do navegador...",
        );

        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(300))
            .build()
            .map_err(|e| BrowserError::Provision(format!("HTTP client error: {e}")))?;

        let manifest_text = client
            .get(url)
            .send()
            .await
            .map_err(|e| {
                self.fail_progress(format!("Falha ao baixar manifesto: {e}"));
                BrowserError::Provision(format!("failed to fetch manifest from {url}: {e}"))
            })?
            .error_for_status()
            .map_err(|e| {
                self.fail_progress(format!("Manifesto indisponivel ({e})"));
                BrowserError::Provision(format!("manifest HTTP status error: {e}"))
            })?
            .text()
            .await
            .map_err(|e| BrowserError::Provision(format!("read manifest body: {e}")))?;

        let manifest = parse_manifest(&manifest_text)?;
        let artifact = select_platform_artifact(&manifest, current_os(), current_arch())?;

        self.set_progress(
            InstallStage::Downloading,
            0,
            artifact.size_bytes,
            format!("Baixando motor CEF v{}...", manifest.version),
        );

        let mut resp = client
            .get(&artifact.url)
            .send()
            .await
            .map_err(|e| {
                self.fail_progress(format!("Falha no download: {e}"));
                BrowserError::Provision(format!("artifact download failed: {e}"))
            })?
            .error_for_status()
            .map_err(|e| {
                self.fail_progress(format!("Erro HTTP no artefato: {e}"));
                BrowserError::Provision(format!("artifact HTTP error: {e}"))
            })?;

        let total = resp.content_length().or(artifact.size_bytes);
        let mut archive_bytes = Vec::new();
        let mut downloaded: u64 = 0;

        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| BrowserError::Provision(format!("download stream interrupted: {e}")))?
        {
            archive_bytes.extend_from_slice(&chunk);
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            self.set_progress(
                InstallStage::Downloading,
                downloaded,
                total,
                format!("Baixando motor CEF v{}...", manifest.version),
            );
        }

        self.set_progress(
            InstallStage::Validating,
            downloaded,
            total,
            "Validando integridade SHA-256...",
        );
        verify_sha256(&archive_bytes, &artifact.sha256).inspect_err(|err| {
            self.fail_progress(format!("Falha na validacao de integridade: {err}"));
        })?;

        self.set_progress(
            InstallStage::Extracting,
            downloaded,
            total,
            "Extraindo motor no cache do OnethyCode...",
        );
        let target_dir = self.cache_dir.join(&manifest.version);
        let stage_dir = self
            .cache_dir
            .join(format!(".stage-{}-{}", manifest.version, uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&stage_dir)?;

        if let Err(err) = extract_zip_safely(&archive_bytes, &stage_dir) {
            let _ = std::fs::remove_dir_all(&stage_dir);
            self.fail_progress(format!("Erro ao extrair arquivo: {err}"));
            return Err(err);
        }

        // Write verified metadata file alongside extracted runtime
        let meta = serde_json::json!({
            "version": manifest.version,
            "publisher": manifest.publisher,
            "sha256": artifact.sha256,
            "executable_rel_path": artifact.executable_rel_path,
            "installed_at": chrono::Utc::now().to_rfc3339(),
        });
        let _ = std::fs::write(
            stage_dir.join("onethy-manifest.json"),
            serde_json::to_string_pretty(&meta).unwrap_or_default(),
        );

        if target_dir.exists() {
            let _ = std::fs::remove_dir_all(&target_dir);
        }
        std::fs::rename(&stage_dir, &target_dir)?;

        let exe_path = target_dir.join(&artifact.executable_rel_path);
        if !exe_path.is_file() {
            self.fail_progress("Executavel esperado nao encontrado apos extracao".to_string());
            return Err(BrowserError::Provision(format!(
                "expected executable missing after extraction: {}",
                exe_path.display()
            )));
        }

        self.set_progress(
            InstallStage::Ready,
            downloaded,
            total,
            format!("Motor CEF v{} pronto.", manifest.version),
        );
        Ok(exe_path)
    }

    /// Seeds OnethyCode's own independent cache from a verified local bundle directory
    /// (e.g. during development or offline provisioning), writing a SHA-256 manifest.
    pub fn import_local_bundle(
        &self,
        source_dir: &Path,
        version: &str,
    ) -> BrowserResult<PathBuf> {
        if !source_dir.is_dir() {
            return Err(BrowserError::Provision(format!(
                "bundle source directory not found: {}",
                source_dir.display()
            )));
        }
        let target_dir = self.cache_dir.join(version);
        copy_dir_recursive(source_dir, &target_dir)?;
        let exe = find_engine_executable(&target_dir).ok_or_else(|| {
            BrowserError::Provision("imported bundle contains no CEF engine executable".into())
        })?;
        let exe_bytes = std::fs::read(&exe)?;
        let sha256 = sha256_hex(&exe_bytes);
        let rel = exe
            .strip_prefix(&target_dir)
            .unwrap_or(&exe)
            .to_string_lossy()
            .to_string();
        let meta = serde_json::json!({
            "version": version,
            "publisher": "OnethyCode Local Provision",
            "executable_sha256": sha256,
            "executable_rel_path": rel,
            "installed_at": chrono::Utc::now().to_rfc3339(),
        });
        let _ = std::fs::write(
            target_dir.join("onethy-manifest.json"),
            serde_json::to_string_pretty(&meta).unwrap_or_default(),
        );
        Ok(exe)
    }

    pub fn set_progress(
        &self,
        stage: InstallStage,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
        message: impl Into<String>,
    ) {
        let msg = message.into();
        if let Ok(mut guard) = self.progress.write() {
            *guard = InstallProgress {
                stage,
                downloaded_bytes,
                total_bytes,
                message: msg.clone(),
            };
        }
        let stage_str = serde_json::to_value(stage)
            .ok()
            .and_then(|v| v.as_str().map(ToString::to_string))
            .unwrap_or_else(|| "idle".to_string());
        let _ = self.events.send(BrowserEvent::InstallProgress {
            stage: stage_str,
            downloaded_bytes,
            total_bytes,
            message: msg,
        });
    }

    fn fail_progress(&self, message: String) {
        self.set_progress(InstallStage::Failed, 0, None, message);
    }
}

pub fn parse_manifest(raw: &str) -> BrowserResult<BrowserManifest> {
    let manifest: BrowserManifest = serde_json::from_str(raw)
        .map_err(|e| BrowserError::Provision(format!("invalid browser manifest JSON: {e}")))?;
    if manifest.version.trim().is_empty() {
        return Err(BrowserError::Provision("manifest version cannot be empty".into()));
    }
    if manifest.publisher.trim().is_empty() {
        return Err(BrowserError::Provision("manifest publisher cannot be empty".into()));
    }
    if manifest.artifacts.is_empty() {
        return Err(BrowserError::Provision("manifest has no platform artifacts".into()));
    }
    for art in &manifest.artifacts {
        if art.sha256.len() != 64 || !art.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(BrowserError::Provision(format!(
                "invalid SHA-256 hash in manifest for {}/{}",
                art.os, art.arch
            )));
        }
        if !(art.url.starts_with("https://") || art.url.starts_with("http://127.0.0.1")) {
            return Err(BrowserError::Provision(format!(
                "manifest artifact URL must use HTTPS: {}",
                art.url
            )));
        }
    }
    Ok(manifest)
}

pub fn select_platform_artifact<'a>(
    manifest: &'a BrowserManifest,
    os: &str,
    arch: &str,
) -> BrowserResult<&'a ManifestArtifact> {
    manifest
        .artifacts
        .iter()
        .find(|a| a.os.eq_ignore_ascii_case(os) && a.arch.eq_ignore_ascii_case(arch))
        .ok_or_else(|| {
            BrowserError::Provision(format!(
                "no CEF artifact found in manifest for platform {os}/{arch}"
            ))
        })
}

pub fn current_os() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

pub fn current_arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    }
}

pub fn verify_sha256(bytes: &[u8], expected_hex: &str) -> BrowserResult<()> {
    let actual = sha256_hex(bytes);
    if !actual.eq_ignore_ascii_case(expected_hex.trim()) {
        return Err(BrowserError::Provision(format!(
            "SHA-256 mismatch: expected {}, computed {actual}",
            expected_hex.trim()
        )));
    }
    Ok(())
}

/// Pure-Rust FIPS 180-4 SHA-256 implementation (no external crypto dependency required).
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut digest = [0u8; 32];
    for (idx, word) in h.iter().enumerate() {
        digest[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    hex::encode(digest)
}

/// Safe ZIP extractor supporting Stored (0) and Deflate (8) entries with zip-slip protection.
pub fn extract_zip_safely(archive: &[u8], dest: &Path) -> BrowserResult<()> {
    let eocd_pos = archive
        .windows(4)
        .rposition(|w| w == [0x50, 0x4b, 0x05, 0x06])
        .ok_or_else(|| BrowserError::Provision("invalid ZIP archive: missing EOCD".into()))?;
    if eocd_pos + 22 > archive.len() {
        return Err(BrowserError::Provision("truncated ZIP EOCD".into()));
    }
    let cd_entries = u16::from_le_bytes([archive[eocd_pos + 10], archive[eocd_pos + 11]]) as usize;
    let cd_offset = u32::from_le_bytes([
        archive[eocd_pos + 16],
        archive[eocd_pos + 17],
        archive[eocd_pos + 18],
        archive[eocd_pos + 19],
    ]) as usize;

    let mut pos = cd_offset;
    for _ in 0..cd_entries {
        if pos + 46 > archive.len() || archive[pos..pos + 4] != [0x50, 0x4b, 0x01, 0x02] {
            return Err(BrowserError::Provision("corrupt ZIP central directory".into()));
        }
        let method = u16::from_le_bytes([archive[pos + 10], archive[pos + 11]]);
        let comp_size = u32::from_le_bytes([
            archive[pos + 20],
            archive[pos + 21],
            archive[pos + 22],
            archive[pos + 23],
        ]) as usize;
        let name_len = u16::from_le_bytes([archive[pos + 28], archive[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([archive[pos + 30], archive[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([archive[pos + 32], archive[pos + 33]]) as usize;
        let local_offset = u32::from_le_bytes([
            archive[pos + 42],
            archive[pos + 43],
            archive[pos + 44],
            archive[pos + 45],
        ]) as usize;

        if pos + 46 + name_len > archive.len() {
            return Err(BrowserError::Provision("truncated ZIP entry name".into()));
        }
        let name = std::str::from_utf8(&archive[pos + 46..pos + 46 + name_len])
            .map_err(|_| BrowserError::Provision("non-UTF8 ZIP entry name".into()))?;
        pos += 46 + name_len + extra_len + comment_len;

        // Zip-slip guard
        let rel_path = Path::new(name);
        if rel_path.is_absolute()
            || rel_path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::Prefix(_)))
        {
            return Err(BrowserError::SecurityDenied(format!(
                "blocked unsafe ZIP entry path: {name}"
            )));
        }
        let out_path = dest.join(rel_path);
        if name.ends_with('/') {
            std::fs::create_dir_all(&out_path)?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        if local_offset + 30 > archive.len()
            || archive[local_offset..local_offset + 4] != [0x50, 0x4b, 0x03, 0x04]
        {
            return Err(BrowserError::Provision("corrupt ZIP local file header".into()));
        }
        let l_name_len =
            u16::from_le_bytes([archive[local_offset + 26], archive[local_offset + 27]]) as usize;
        let l_extra_len =
            u16::from_le_bytes([archive[local_offset + 28], archive[local_offset + 29]]) as usize;
        let data_start = local_offset + 30 + l_name_len + l_extra_len;
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or_else(|| BrowserError::Provision("ZIP entry size overflow".into()))?;
        if data_end > archive.len() {
            return Err(BrowserError::Provision("truncated ZIP entry data".into()));
        }
        let compressed = &archive[data_start..data_end];
        let content = match method {
            0 => compressed.to_vec(),
            8 => {
                let mut decoder = DeflateDecoder::new(Cursor::new(compressed));
                let mut out = Vec::new();
                decoder
                    .read_to_end(&mut out)
                    .map_err(|e| BrowserError::Provision(format!("ZIP deflate error: {e}")))?;
                out
            }
            other => {
                return Err(BrowserError::Provision(format!(
                    "unsupported ZIP compression method: {other}"
                )));
            }
        };
        std::fs::write(&out_path, content)?;
    }
    Ok(())
}

fn scan_cache_for_executable(cache_dir: &Path) -> Option<(PathBuf, Option<String>)> {
    if !cache_dir.is_dir() {
        return None;
    }
    let mut versions: Vec<PathBuf> = std::fs::read_dir(cache_dir)
        .ok()?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| {
            p.is_dir()
                && !p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .starts_with('.')
        })
        .collect();
    versions.sort();
    versions.reverse();
    for ver_dir in versions {
        let ver_name = ver_dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(ToString::to_string);
        if let Some(exe) = find_engine_executable(&ver_dir) {
            return Some((exe, ver_name));
        }
    }
    find_engine_executable(cache_dir).map(|exe| (exe, None))
}

fn find_engine_executable(root: &Path) -> Option<PathBuf> {
    let candidates = if cfg!(windows) {
        ["onethy-browser-engine.exe", "opencode-browser-engine.exe"]
    } else {
        ["onethy-browser-engine", "opencode-browser-engine"]
    };
    for name in candidates {
        let direct = root.join(name);
        if direct.is_file() {
            return Some(direct);
        }
    }
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_engine_executable(&path) {
                return Some(found);
            }
        }
    }
    None
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> BrowserResult<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &dst_path)?;
        } else {
            std::fs::copy(entry.path(), &dst_path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(verify_sha256(
            b"abc",
            "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"
        )
        .is_ok());
        assert!(verify_sha256(
            b"abcd",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        )
        .is_err());
    }

    #[test]
    fn parses_and_validates_manifest() {
        let raw = r#"{
            "version": "158.0.7",
            "publisher": "OnethyCode",
            "artifacts": [
                {
                    "os": "windows",
                    "arch": "x64",
                    "url": "https://downloads.onethycode.dev/cef-158.0.7-win-x64.zip",
                    "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                    "executable_rel_path": "onethy-browser-engine.exe",
                    "size_bytes": 1024
                }
            ]
        }"#;
        let manifest = parse_manifest(raw).unwrap();
        let art = select_platform_artifact(&manifest, "windows", "x64").unwrap();
        assert_eq!(art.executable_rel_path, "onethy-browser-engine.exe");
        assert!(select_platform_artifact(&manifest, "linux", "arm64").is_err());

        let bad_hash = raw.replace(
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "not-a-hash",
        );
        assert!(parse_manifest(&bad_hash).is_err());
    }

    #[test]
    fn provisioner_resolves_onethycode_cache_independently() {
        let dir = std::env::temp_dir().join(format!("onethy-prov-{}", uuid::Uuid::new_v4()));
        let bin_dir = dir.join("browser-engine").join("1.0.0");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let exe_name = if cfg!(windows) {
            "onethy-browser-engine.exe"
        } else {
            "onethy-browser-engine"
        };
        let exe = bin_dir.join(exe_name);
        std::fs::write(&exe, b"stub").unwrap();

        let (tx, _) = broadcast::channel(8);
        let prov = EngineProvisioner::new(&dir, tx);
        // Ensure cache scan finds it directly even without env override
        let found = scan_cache_for_executable(prov.cache_dir()).unwrap();
        assert_eq!(found.0, exe);
        assert_eq!(found.1.as_deref(), Some("1.0.0"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
