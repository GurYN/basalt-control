//! The packs on disk, the GGUFs and checkpoint sources beside them, and downloads from Hugging Face.

use crate::App;
use futures_util::StreamExt;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

#[derive(Serialize)]
pub struct FileInfo {
    pub name: String,
    pub path: String,
    pub bytes: u64,
    /// The folder it lies in under its root: the repository it came from.
    pub group: String,
}

fn walk(dir: &Path, depth: u32, ext: &str, root: &Path, out: &mut Vec<FileInfo>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(meta) = std::fs::metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            if depth > 0 {
                walk(&p, depth - 1, ext, root, out);
            }
        } else if p
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| x.eq_ignore_ascii_case(ext))
        {
            let rel = p.strip_prefix(root).unwrap_or(&p);
            let group = rel
                .components()
                .next()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .unwrap_or_default();
            out.push(FileInfo {
                name: p
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                path: p.display().to_string(),
                bytes: meta.len(),
                group: group
                    .strip_prefix("models--")
                    .unwrap_or(&group)
                    .replace("--", "/"),
            });
        }
    }
}

/// The .basalt packs of the store (and of the release's own models folder).
pub fn packs(app: &App) -> Vec<FileInfo> {
    let mut out = Vec::new();
    walk(
        &app.cfg.store_dir,
        3,
        "basalt",
        &app.cfg.store_dir,
        &mut out,
    );
    let own = app.cfg.basalt_dir.join("models");
    walk(&own, 2, "basalt", &own, &mut out);
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The GGUF files a pack can be converted from: those downloaded into the store.
pub fn ggufs(app: &App) -> Vec<FileInfo> {
    let mut out = Vec::new();
    walk(&app.cfg.store_dir, 2, "gguf", &app.cfg.store_dir, &mut out);
    out.sort_by(|a, b| {
        (a.group.as_str(), a.name.as_str()).cmp(&(b.group.as_str(), b.name.as_str()))
    });
    out
}

/// A file or folder of the store that no pack needs: it only serves to convert again.
#[derive(Serialize)]
pub struct Work {
    /// "source" (a fetched checkpoint folder), "gguf" or "part" (an interrupted download).
    pub kind: &'static str,
    pub name: String,
    pub path: String,
    pub bytes: u64,
    pub note: String,
}

fn dir_bytes(dir: &Path) -> (u64, usize) {
    let (mut bytes, mut files) = (0, 0);
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        match e.metadata() {
            Ok(m) if m.is_dir() => {
                let (b, f) = dir_bytes(&e.path());
                bytes += b;
                files += f;
            }
            Ok(m) => {
                bytes += m.len();
                files += 1;
            }
            Err(_) => {}
        }
    }
    (bytes, files)
}

/// The checkpoint sources, GGUFs and interrupted downloads of the store, largest first.
pub fn work_files(app: &App) -> Vec<Work> {
    let store = &app.cfg.store_dir;
    let mut out = Vec::new();
    for e in std::fs::read_dir(store.join("_sources"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        let (bytes, files) = dir_bytes(&p);
        let complete = crate::sources::complete_mark(&p).exists();
        let name = e.file_name().to_string_lossy().replacen("--", "/", 1);
        out.push(Work {
            kind: "source",
            name,
            path: p.display().to_string(),
            bytes,
            note: tr!(
                "{} checkpoint · {files} files",
                "checkpoint {} · {files} fichiers",
                if complete {
                    crate::i18n::pick("complete", "complet")
                } else {
                    crate::i18n::pick("incomplete", "incomplet")
                }
            ),
        });
    }
    for (ext, kind, depth) in [("gguf", "gguf", 2), ("part", "part", 4)] {
        let mut found = Vec::new();
        walk(store, depth, ext, store, &mut found);
        out.extend(found.into_iter().map(|f| Work {
            kind,
            name: f.name,
            path: f.path,
            bytes: f.bytes,
            note: if kind == "part" {
                tr!("interrupted download", "téléchargement interrompu")
            } else {
                f.group
            },
        }));
    }
    out.sort_by_key(|w| std::cmp::Reverse(w.bytes));
    out
}

/// True when the path lies under the base, links resolved.
pub fn within(base: &Path, path: &Path) -> bool {
    match (std::fs::canonicalize(base), std::fs::canonicalize(path)) {
        (Ok(b), Ok(p)) => p.starts_with(b),
        _ => false,
    }
}

pub(crate) fn repo_ok(repo: &str) -> bool {
    let ok = |s: &str| {
        !s.is_empty()
            && !s.starts_with('.')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    matches!(repo.split_once('/'), Some((a, b)) if ok(a) && ok(b))
}

pub(crate) fn file_ok(file: &str) -> bool {
    !file.is_empty()
        && file.split('/').all(|s| {
            !s.is_empty()
                && s != "."
                && s != ".."
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.+ ".contains(c))
        })
}

pub(crate) fn hf_get(app: &App, url: &str) -> reqwest::RequestBuilder {
    let r = app.http.get(url);
    match app.cfg.hf_token.as_deref().filter(|t| !t.is_empty()) {
        Some(t) => r.bearer_auth(t),
        None => r,
    }
}

/// The RTX40 pack repositories published by the fork's maintainer.
pub async fn hf_repos(app: &App) -> Result<Vec<String>, String> {
    let url = &format!(
        "https://huggingface.co/api/models?author={}&search=Basalt&limit=100",
        app.cfg.pack_author
    );
    let r = hf_get(app, url)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(tr!(
            "Hugging Face answered {}",
            "Hugging Face a répondu {}",
            r.status()
        ));
    }
    let v: serde_json::Value = r.json().await.map_err(|e| e.to_string())?;
    let mut ids: Vec<String> = v
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m.get("id")?.as_str().map(str::to_string))
        .collect();
    ids.sort();
    Ok(ids)
}

#[derive(Serialize, Clone)]
pub struct HfFile {
    pub path: String,
    pub bytes: u64,
    pub sha256: Option<String>,
}

pub async fn hf_files(app: &App, repo: &str) -> Result<Vec<HfFile>, String> {
    if !repo_ok(repo) {
        return Err(tr!(
            "repository expected as author/name",
            "dépôt attendu sous la forme auteur/nom"
        ));
    }
    let url = format!("https://huggingface.co/api/models/{repo}/tree/main?recursive=1");
    let r = hf_get(app, &url)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(tr!(
            "Hugging Face answered {} for {repo}",
            "Hugging Face a répondu {} pour {repo}",
            r.status()
        ));
    }
    let v: serde_json::Value = r.json().await.map_err(|e| e.to_string())?;
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .filter(|f| f.get("type").and_then(|t| t.as_str()) == Some("file"))
        .filter_map(|f| {
            let lfs = f.get("lfs");
            Some(HfFile {
                path: f.get("path")?.as_str()?.to_string(),
                bytes: lfs
                    .and_then(|l| l.get("size"))
                    .or(f.get("size"))?
                    .as_u64()?,
                sha256: lfs
                    .and_then(|l| l.get("oid"))
                    .and_then(|o| o.as_str())
                    .map(str::to_string),
            })
        })
        .collect())
}

pub struct Download {
    pub id: u64,
    pub repo: String,
    pub file: String,
    pub dest: PathBuf,
    pub total: u64,
    pub done: AtomicU64,
    /// "downloading", "verifying", "done", "cancelled" or "error: ...".
    pub status: Mutex<String>,
    pub cancel: AtomicBool,
}

#[derive(Serialize)]
pub struct DownloadView {
    pub id: u64,
    pub repo: String,
    pub file: String,
    pub dest: String,
    pub total: u64,
    pub done: u64,
    pub status: String,
}

#[derive(Default)]
pub struct Downloads {
    list: Mutex<Vec<Arc<Download>>>,
}

impl Downloads {
    pub fn views(&self) -> Vec<DownloadView> {
        self.list
            .lock()
            .unwrap()
            .iter()
            .rev()
            .map(|d| DownloadView {
                id: d.id,
                repo: d.repo.clone(),
                file: d.file.clone(),
                dest: d.dest.display().to_string(),
                total: d.total,
                done: d.done.load(Ordering::Relaxed),
                status: d.status.lock().unwrap().clone(),
            })
            .collect()
    }

    pub fn cancel(&self, id: u64) -> bool {
        match self.list.lock().unwrap().iter().find(|d| d.id == id) {
            Some(d) => {
                d.cancel.store(true, Ordering::Relaxed);
                true
            }
            None => false,
        }
    }

    /// Starts (or resumes) the download of one file of a repository into the store.
    pub async fn start(&self, app: Arc<App>, repo: &str, file: &str) -> Result<u64, String> {
        if !repo_ok(repo) || !file_ok(file) {
            return Err(tr!("repository or file refused", "dépôt ou fichier refusé"));
        }
        let info = hf_files(&app, repo)
            .await?
            .into_iter()
            .find(|f| f.path == file)
            .ok_or_else(|| {
                tr!(
                    "this file is not in the repository",
                    "ce fichier n'est pas dans le dépôt"
                )
            })?;
        let name = file.rsplit('/').next().unwrap_or(file);
        let dir = app.cfg.store_dir.join(repo.replace('/', "--"));
        let dest = dir.join(name);
        if std::fs::metadata(&dest).is_ok_and(|m| m.len() == info.bytes) {
            return Err(tr!(
                "this file is already there, complete",
                "ce fichier est déjà là, entier"
            ));
        }
        {
            let l = self.list.lock().unwrap();
            if l.iter().any(|d| {
                d.dest == dest
                    && matches!(
                        d.status.lock().unwrap().as_str(),
                        "downloading" | "verifying"
                    )
            }) {
                return Err(tr!(
                    "this download is already in progress",
                    "ce téléchargement est déjà en cours"
                ));
            }
        }
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let have = std::fs::metadata(part_path(&dest))
            .map(|m| m.len())
            .unwrap_or(0);
        if let Some(free) = crate::sys::free_bytes(&dir) {
            let need = info.bytes.saturating_sub(have);
            if free < need + (2 << 30) {
                return Err(tr!(
                    "not enough disk space: {:.1} GB free, {:.1} GB to write",
                    "espace disque insuffisant: {:.1} Go libres, {:.1} Go à écrire",
                    free as f64 / 1e9,
                    need as f64 / 1e9
                ));
            }
        }
        let mut l = self.list.lock().unwrap();
        let id = l.last().map_or(1, |d| d.id + 1);
        let d = Arc::new(Download {
            id,
            repo: repo.into(),
            file: file.into(),
            dest,
            total: info.bytes,
            done: AtomicU64::new(have.min(info.bytes)),
            status: Mutex::new("downloading".into()),
            cancel: AtomicBool::new(false),
        });
        l.push(d.clone());
        drop(l);
        tokio::spawn(async move {
            let end = match run(&app, &d, info.sha256.as_deref()).await {
                Ok(()) => "done".to_string(),
                Err(_) if d.cancel.load(Ordering::Relaxed) => "cancelled".to_string(),
                Err(e) => format!("error: {e}"),
            };
            *d.status.lock().unwrap() = end;
        });
        Ok(id)
    }
}

fn part_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

/// One pass: asks for the bytes the .part file lacks and appends them.
async fn fetch(app: &App, d: &Download, part: &Path) -> Result<(), String> {
    let have = tokio::fs::metadata(part)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    if have >= d.total {
        return Ok(());
    }
    // Hugging Face takes a file name with its spaces and plus signs percent-encoded.
    let path: String = d
        .file
        .replace('%', "%25")
        .replace(' ', "%20")
        .replace('+', "%2B");
    let url = format!("https://huggingface.co/{}/resolve/main/{}", d.repo, path);
    let mut req = hf_get(app, &url);
    if have > 0 {
        req = req.header("range", format!("bytes={have}-"));
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    let mut f = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(part)
        .await
        .map_err(|e| e.to_string())?;
    if status.as_u16() == 200 && have > 0 {
        // The server ignored the range: start over.
        f.set_len(0).await.map_err(|e| e.to_string())?;
        d.done.store(0, Ordering::Relaxed);
    } else if !(status.as_u16() == 206 || status.as_u16() == 200) {
        return Err(match status.as_u16() {
            401 | 403 => tr!(
                "access denied by Hugging Face (gated repository: set hf_token in config.json)",
                "accès refusé par Hugging Face (dépôt protégé: renseigner hf_token dans config.json)"
            ),
            _ => tr!(
                "Hugging Face answered {status}",
                "Hugging Face a répondu {status}"
            ),
        });
    }
    let mut stream = resp.bytes_stream();
    loop {
        // A stalled connection is an error to retry, not a download to wait on for ever.
        let chunk = match tokio::time::timeout(Duration::from_secs(60), stream.next()).await {
            Err(_) => {
                return Err(tr!(
                    "connection silent for 60 s",
                    "connexion muette depuis 60 s"
                ));
            }
            Ok(None) => break,
            Ok(Some(c)) => c.map_err(|e| e.to_string())?,
        };
        if d.cancel.load(Ordering::Relaxed) {
            f.flush().await.ok();
            return Err("cancelled".into());
        }
        f.write_all(&chunk).await.map_err(|e| e.to_string())?;
        d.done.fetch_add(chunk.len() as u64, Ordering::Relaxed);
    }
    f.flush().await.map_err(|e| e.to_string())
}

pub(crate) async fn run(app: &App, d: &Download, sha256: Option<&str>) -> Result<(), String> {
    let part = part_path(&d.dest);
    let mut failures = 0;
    loop {
        let before = tokio::fs::metadata(&part)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        let r = fetch(app, d, &part).await;
        let have = tokio::fs::metadata(&part)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        d.done.store(have.min(d.total), Ordering::Relaxed);
        if have >= d.total {
            break;
        }
        if d.cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        // A pass that brought bytes is progress, whatever ended it; only barren passes count.
        failures = if have > before { 0 } else { failures + 1 };
        if failures >= 8 {
            return Err(r.err().unwrap_or_else(|| {
                tr!(
                    "the received file is incomplete",
                    "le fichier reçu est incomplet"
                )
            }));
        }
        tokio::time::sleep(Duration::from_secs(3 * failures.max(1))).await;
    }
    let have = tokio::fs::metadata(&part)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    if have != d.total {
        return Err(tr!(
            "received size {have}, expected {}",
            "taille reçue {have}, attendue {}",
            d.total
        ));
    }
    if let Some(want) = sha256 {
        *d.status.lock().unwrap() = "verifying".into();
        let p = part.clone();
        let got = tokio::task::spawn_blocking(move || -> std::io::Result<String> {
            use std::io::Read;
            let mut f = std::fs::File::open(p)?;
            let mut h = Sha256::new();
            let mut buf = vec![0u8; 4 << 20];
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
            }
            Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        if !got.eq_ignore_ascii_case(want) {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(tr!(
                "SHA-256 hash differs from the repository's: file deleted, restart the download",
                "empreinte SHA-256 différente de celle du dépôt: fichier supprimé, relancer le téléchargement"
            ));
        }
    }
    tokio::fs::rename(&part, &d.dest)
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod name_tests {
    use super::*;

    #[test]
    fn repositories_and_files_that_are_taken() {
        assert!(repo_ok("author/Some-Pack_1.5"));
        for bad in [
            "author",
            "a/b/c",
            "../x",
            "a/..",
            ".hidden/x",
            "a/b c",
            "a/b?x=1",
            "/b",
            "a/",
        ] {
            assert!(!repo_ok(bad), "{bad}");
        }
        assert!(file_ok("folder/model-00001-of-00002.gguf"));
        assert!(file_ok("name with space+plus.gguf"));
        for bad in ["", "../x", "a/../b", "a//b", "/abs", "a\\b", "a/./b", "x?y"] {
            assert!(!file_ok(bad), "{bad}");
        }
    }

    #[test]
    fn within_resolves_links_and_parents() {
        let base = std::env::temp_dir().join(format!("bc-within-{}", std::process::id()));
        std::fs::create_dir_all(base.join("store")).unwrap();
        std::fs::write(base.join("store").join("a.basalt"), b"x").unwrap();
        std::fs::write(base.join("outside.basalt"), b"x").unwrap();
        assert!(within(
            &base.join("store"),
            &base.join("store").join("a.basalt")
        ));
        assert!(!within(&base.join("store"), &base.join("outside.basalt")));
        assert!(!within(
            &base.join("store"),
            &base.join("store").join("..").join("outside.basalt")
        ));
        assert!(!within(
            &base.join("store"),
            &base.join("store").join("missing.basalt")
        ));
        let _ = std::fs::remove_dir_all(&base);
    }
}
