//! A model published as a checkpoint on Hugging Face: what it is, whether the installed converter takes it, and its files
//! fetched whole into the store (store/_sources/<author>--<name>) for "convert.py --checkpoint".

use crate::App;
use crate::models::{self, Download, HfFile};
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// "author/name" from a page address or from the id itself.
pub fn repo_from(input: &str) -> Option<String> {
    let s = input.trim();
    let bare = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"));
    let s = match (
        bare,
        ["huggingface.co/", "www.huggingface.co/", "hf.co/"]
            .iter()
            .find_map(|p| bare.unwrap_or(s).strip_prefix(p)),
    ) {
        (_, Some(path)) => path,
        (Some(_), None) => return None, // an address of another site
        (None, None) => s,
    };
    let s = s.split(['?', '#']).next().unwrap_or(s);
    let mut parts = s.split('/').filter(|p| !p.is_empty());
    let (a, b) = (parts.next()?, parts.next()?);
    let repo = format!("{a}/{b}");
    (!matches!(a, "datasets" | "spaces" | "api") && models::repo_ok(&repo)).then_some(repo)
}

/// The engine whose converter reads a checkpoint, from its config.json (tools/convert/convert.py dispatches on the same).
fn engine_for(
    model_type: &str,
    text_type: &str,
    mistral_layout: bool,
) -> Option<(&'static str, &'static str)> {
    const QWEN4: [&str; 6] = [
        "qwen4_moe",
        "qwen4_moe_text",
        "qwen4_exp",
        "qwen4_exp_text",
        "qwen4",
        "qwen4_text",
    ];
    if QWEN4.contains(&model_type) || QWEN4.contains(&text_type) {
        return Some(("qwen4exp", "Qwen4 / Qwen3.8 Flash-Next"));
    }
    if text_type == "qwen3_5_text" {
        return Some(("qwen35", "Qwen3.8 27B"));
    }
    match model_type {
        "deepseek_v41" => Some(("deepseek41", "DeepSeek V4.1")),
        "gemma4" | "gemma4_unified" => Some(("gemma4", "Gemma 4")),
        "muse_glimmer" => Some(("museglimmer", "Muse Glimmer 1.5")),
        "inkling2_loop" => Some(("inkling2", "Inkling 2")),
        _ if mistral_layout => Some(("mistral5", "Mistral 5")),
        _ => None,
    }
}

/// The files a conversion reads: everything but the pictures of the model card.
fn needed(files: &[HfFile]) -> Vec<HfFile> {
    files
        .iter()
        .filter(|f| {
            let p = f.path.to_ascii_lowercase();
            !(p == ".gitattributes"
                || p.starts_with("assets/")
                || [".png", ".jpg", ".jpeg", ".svg", ".gif", ".mp4", ".webp"]
                    .iter()
                    .any(|e| p.ends_with(e)))
        })
        .cloned()
        .collect()
}

pub fn source_dir(app: &App, repo: &str) -> PathBuf {
    app.cfg
        .store_dir
        .join("_sources")
        .join(repo.replace('/', "--"))
}

/// Beside the folder, not in it: the converter reads the folder.
pub fn complete_mark(dir: &Path) -> PathBuf {
    let mut s = dir.as_os_str().to_owned();
    s.push(".complete");
    PathBuf::from(s)
}

fn dest_of(dir: &Path, file: &str) -> PathBuf {
    file.split('/').fold(dir.to_path_buf(), |p, s| p.join(s))
}

#[derive(Serialize)]
pub struct Local {
    pub dir: String,
    pub files: usize,
    pub bytes: u64,
    pub complete: bool,
}

#[derive(Serialize)]
pub struct Report {
    pub repo: String,
    /// "pack" (ready .basalt files), "checkpoint" (convertible), "gguf" or "unsupported".
    pub kind: &'static str,
    pub engine: Option<&'static str>,
    pub engine_label: Option<&'static str>,
    pub model_type: Option<String>,
    pub dtype: Option<String>,
    pub base_model: Vec<String>,
    pub license: Option<String>,
    pub gated: bool,
    pub files: usize,
    pub bytes: u64,
    pub free_bytes: Option<u64>,
    pub local: Local,
    pub notes: Vec<String>,
    pub blockers: Vec<String>,
    /// The .basalt and .gguf files of the repository, to download one by one.
    pub downloads: Vec<HfFile>,
}

async fn get_json(app: &App, url: &str) -> Option<Value> {
    let r = models::hf_get(app, url)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .ok()?;
    if !r.status().is_success() {
        return None;
    }
    r.json().await.ok()
}

pub async fn inspect(app: &App, input: &str) -> Result<Report, String> {
    let repo = repo_from(input).ok_or_else(|| {
        tr!(
            "expected address: https://huggingface.co/author/name, or author/name",
            "adresse attendue: https://huggingface.co/auteur/nom, ou auteur/nom"
        )
    })?;
    let files = models::hf_files(app, &repo).await?;
    let has = |n: &str| files.iter().any(|f| f.path == n);
    let info = get_json(app, &format!("https://huggingface.co/api/models/{repo}"))
        .await
        .unwrap_or(Value::Null);
    let config = if has("config.json") {
        get_json(
            app,
            &format!("https://huggingface.co/{repo}/resolve/main/config.json"),
        )
        .await
        .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let text = |v: &Value| v.as_str().map(str::to_string);
    let model_type = text(&config["model_type"]);
    let text_type = text(&config["text_config"]["model_type"]).unwrap_or_default();
    let dtype = text(&config["text_config"]["dtype"])
        .or_else(|| text(&config["dtype"]))
        .or_else(|| text(&config["torch_dtype"]));
    let engine = engine_for(
        model_type.as_deref().unwrap_or(""),
        &text_type,
        has("params.json") && has("tekken.json"),
    );
    let ext = |f: &HfFile, e: &str| f.path.to_ascii_lowercase().ends_with(e);
    let downloads: Vec<HfFile> = files
        .iter()
        .filter(|f| ext(f, ".basalt") || ext(f, ".gguf"))
        .cloned()
        .collect();
    let safetensors = files.iter().any(|f| ext(f, ".safetensors"));
    let kind = if files.iter().any(|f| ext(f, ".basalt")) {
        "pack"
    } else if engine.is_some() && safetensors {
        "checkpoint"
    } else if !downloads.is_empty() {
        "gguf"
    } else {
        "unsupported"
    };
    let want = if kind == "checkpoint" {
        needed(&files)
    } else {
        Vec::new()
    };
    let bytes: u64 = if kind == "checkpoint" {
        want.iter().map(|f| f.bytes).sum()
    } else {
        files.iter().map(|f| f.bytes).sum()
    };
    let dir = source_dir(app, &repo);
    let present: Vec<&HfFile> = want
        .iter()
        .filter(|f| std::fs::metadata(dest_of(&dir, &f.path)).is_ok_and(|m| m.len() == f.bytes))
        .collect();
    let local = Local {
        dir: dir.display().to_string(),
        files: present.len(),
        bytes: present.iter().map(|f| f.bytes).sum(),
        complete: !want.is_empty() && present.len() == want.len(),
    };
    if local.complete {
        let _ = std::fs::write(complete_mark(&dir), b""); // every file is there at its size: the same proof a fetch leaves
    }
    let free_bytes = crate::sys::free_bytes(&app.cfg.store_dir);
    let gated = !matches!(&info["gated"], Value::Null | Value::Bool(false));
    let tags: Vec<&str> = info["tags"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.as_str())
        .collect();
    let base_model = tags
        .iter()
        .filter_map(|t| t.strip_prefix("base_model:"))
        .filter(|b| !b.contains(':'))
        .map(str::to_string)
        .collect();

    let (mut notes, mut blockers) = (Vec::new(), Vec::new());
    match kind {
        "checkpoint" => {
            let (id, _) = engine.unwrap();
            if gated && app.cfg.hf_token.as_deref().is_none_or(str::is_empty) {
                blockers.push(tr!("Gated repository: accept its terms on Hugging Face, then set hf_token in config.json.", "Dépôt à accès restreint: accepter ses conditions sur Hugging Face, puis renseigner hf_token dans config.json."));
            }
            if let Some(f) = want.iter().find(|f| !models::file_ok(&f.path)) {
                blockers.push(tr!("File name refused: {}", "Nom de fichier refusé: {}", f.path));
            }
            let remaining = bytes - local.bytes;
            if let Some(free) = free_bytes.filter(|f| *f < remaining + (60 << 30)) {
                notes.push(tr!(
                    "Disk: {:.0} GiB free for {:.0} GiB to download, plus the pack to write (often 30 to 60 GiB).",
                    "Disque: {:.0} Gio libres pour {:.0} Gio à télécharger, plus le pack à écrire (souvent 30 à 60 Gio).",
                    free as f64 / (1u64 << 30) as f64,
                    remaining as f64 / (1u64 << 30) as f64
                ));
            }
            if id == "qwen4exp" {
                if dtype.as_deref().is_some_and(|d| d.contains("bfloat16") || d.contains("float")) {
                    notes.push(tr!("Full-precision weights: the converter rounds the experts to NVFP4 itself, without calibration data (published packs are calibrated). Quality may be slightly below an official pack.", "Poids en pleine précision: le convertisseur arrondit lui-même les experts en NVFP4, sans données de calibration (les packs publiés sont calibrés). La qualité peut être un peu en dessous d'un pack officiel."));
                }
                let mtp = config["text_config"]["mtp_num_hidden_layers"].as_u64().unwrap_or(0) > 0;
                notes.push(if mtp {
                    tr!("Drafter: the checkpoint includes its MTP layer, which will be carried over. The DFlash 2 drafter of the official packs is not in this repository: expect lower speed than the official pack.", "Drafter: le checkpoint contient sa couche MTP, qui sera reprise. Le drafter DFlash 2 des packs officiels n'est pas dans ce dépôt: vitesse attendue en dessous du pack officiel.")
                } else {
                    tr!("Drafter: none in this repository, the pack will decode without drafting (slower).", "Drafter: aucun dans ce dépôt, le pack décodera sans brouillon (plus lent).")
                });
            }
            notes.push(tr!("The time and memory the conversion needs on this machine have not been measured.", "La durée et la mémoire que demande la conversion sur cette machine n'ont pas été mesurées."));
            notes.push(tr!("The downloaded source stays on disk after the conversion: delete it from here once the pack is verified.", "La source téléchargée reste sur le disque après la conversion: à supprimer d'ici une fois le pack vérifié."));
        }
        "gguf" => notes.push(tr!("GGUF repository: Basalt only converts GGUFs of architectures it knows, which cannot be told remotely. The file can be downloaded, then tried in \"Downloaded GGUFs — conversion\".", "Dépôt de GGUF: Basalt ne convertit que les GGUF d'architectures qu'il connaît, ce qui ne se lit pas à distance. Le fichier peut être téléchargé, puis essayé dans « GGUF — conversion ».")),
        "unsupported" => blockers.push(match (&model_type, safetensors) {
            (Some(t), _) => tr!("Model type \"{t}\": the converter of this Basalt version does not know it.", "Type de modèle « {t} »: le convertisseur de cette version de Basalt ne le connaît pas."),
            (None, true) => tr!("No readable config.json: cannot recognise the architecture.", "Pas de config.json lisible: impossible de reconnaître l'architecture."),
            (None, false) => tr!("No recognised weight file (.basalt, .safetensors, .gguf).", "Aucun fichier de poids reconnu (.basalt, .safetensors, .gguf)."),
        }),
        _ => {}
    }
    Ok(Report {
        repo,
        kind,
        engine: engine.map(|e| e.0),
        engine_label: engine.map(|e| e.1),
        model_type,
        dtype,
        base_model,
        license: text(&info["cardData"]["license"]),
        gated,
        files: if kind == "checkpoint" {
            want.len()
        } else {
            files.len()
        },
        bytes,
        free_bytes,
        local,
        notes,
        blockers,
        downloads,
    })
}

/// One checkpoint being fetched: every file it needs, a few at a time.
pub struct Fetch {
    pub id: u64,
    pub repo: String,
    pub dir: PathBuf,
    pub total: u64,
    pub files: usize,
    files_done: AtomicU64,
    finished: AtomicU64,
    active: Mutex<Vec<Arc<Download>>>,
    /// "downloading", "done", "cancelled" or "error: ...".
    status: Mutex<String>,
    cancel: AtomicBool,
}

#[derive(Serialize)]
pub struct FetchView {
    pub id: u64,
    pub repo: String,
    pub dir: String,
    pub total: u64,
    pub done: u64,
    pub files: usize,
    pub files_done: u64,
    pub status: String,
}

#[derive(Default)]
pub struct Sources {
    list: Mutex<Vec<Arc<Fetch>>>,
}

impl Sources {
    pub fn views(&self) -> Vec<FetchView> {
        let l = self.list.lock().unwrap();
        l.iter()
            .rev()
            .map(|f| FetchView {
                id: f.id,
                repo: f.repo.clone(),
                dir: f.dir.display().to_string(),
                total: f.total,
                done: (f.finished.load(Ordering::Relaxed)
                    + f.active
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|d| d.done.load(Ordering::Relaxed))
                        .sum::<u64>())
                .min(f.total),
                files: f.files,
                files_done: f.files_done.load(Ordering::Relaxed),
                status: f.status.lock().unwrap().clone(),
            })
            .collect()
    }

    pub fn busy(&self, repo: &str) -> bool {
        self.list
            .lock()
            .unwrap()
            .iter()
            .any(|f| f.repo == repo && *f.status.lock().unwrap() == "downloading")
    }

    pub fn cancel(&self, id: u64) -> bool {
        let l = self.list.lock().unwrap();
        let Some(f) = l.iter().find(|f| f.id == id) else {
            return false;
        };
        f.cancel.store(true, Ordering::Relaxed);
        f.active
            .lock()
            .unwrap()
            .iter()
            .for_each(|d| d.cancel.store(true, Ordering::Relaxed));
        true
    }

    /// Starts, or resumes, fetching the checkpoint of a repository.
    pub async fn start(&self, app: Arc<App>, input: &str) -> Result<u64, String> {
        let report = inspect(&app, input).await?;
        if report.kind != "checkpoint" {
            return Err(tr!(
                "this repository is not a checkpoint Basalt can convert",
                "ce dépôt n'est pas un checkpoint que Basalt sait convertir"
            ));
        }
        if let Some(b) = report.blockers.first() {
            return Err(b.clone());
        }
        let repo = report.repo;
        if self.busy(&repo) {
            return Err(tr!(
                "this download is already in progress",
                "ce téléchargement est déjà en cours"
            ));
        }
        let files = needed(&models::hf_files(&app, &repo).await?);
        let dir = source_dir(&app, &repo);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let total: u64 = files.iter().map(|f| f.bytes).sum();
        let remaining = total - report.local.bytes;
        if let Some(free) = crate::sys::free_bytes(&dir).filter(|f| *f < remaining + (2 << 30)) {
            return Err(tr!(
                "not enough disk space: {:.1} GiB free, {:.1} GiB to write",
                "espace disque insuffisant: {:.1} Gio libres, {:.1} Gio à écrire",
                free as f64 / (1u64 << 30) as f64,
                remaining as f64 / (1u64 << 30) as f64
            ));
        }
        let mut l = self.list.lock().unwrap();
        let id = l.last().map_or(1, |f| f.id + 1);
        let fetch = Arc::new(Fetch {
            id,
            repo: repo.clone(),
            dir: dir.clone(),
            total,
            files: files.len(),
            files_done: AtomicU64::new(0),
            finished: AtomicU64::new(0),
            active: Mutex::new(Vec::new()),
            status: Mutex::new("downloading".into()),
            cancel: AtomicBool::new(false),
        });
        l.push(fetch.clone());
        drop(l);
        tokio::spawn(async move {
            let failure: Mutex<Option<String>> = Mutex::new(None);
            futures_util::stream::iter(files)
                .for_each_concurrent(4, |f| {
                    let (app, fetch, failure) = (&app, &fetch, &failure);
                    async move {
                        if fetch.cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        let dest = dest_of(&fetch.dir, &f.path);
                        if let Some(parent) = dest.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        if f.bytes == 0 {
                            let _ = std::fs::write(&dest, b"");
                        } else if !std::fs::metadata(&dest).is_ok_and(|m| m.len() == f.bytes) {
                            let d = Arc::new(Download {
                                id: 0,
                                repo: fetch.repo.clone(),
                                file: f.path.clone(),
                                dest,
                                total: f.bytes,
                                done: AtomicU64::new(0),
                                status: Mutex::new("downloading".into()),
                                cancel: AtomicBool::new(false),
                            });
                            fetch.active.lock().unwrap().push(d.clone());
                            let r = models::run(app, &d, f.sha256.as_deref()).await;
                            fetch.active.lock().unwrap().retain(|x| !Arc::ptr_eq(x, &d));
                            if let Err(e) = r {
                                // One file that cannot be had stops the others: the checkpoint is useless without it.
                                if !fetch.cancel.swap(true, Ordering::Relaxed) {
                                    *failure.lock().unwrap() = Some(format!("{}: {e}", f.path));
                                }
                                fetch
                                    .active
                                    .lock()
                                    .unwrap()
                                    .iter()
                                    .for_each(|d| d.cancel.store(true, Ordering::Relaxed));
                                return;
                            }
                        }
                        fetch.finished.fetch_add(f.bytes, Ordering::Relaxed);
                        fetch.files_done.fetch_add(1, Ordering::Relaxed);
                    }
                })
                .await;
            let end = match failure.into_inner().unwrap() {
                Some(e) => format!("error: {e}"),
                None if fetch.cancel.load(Ordering::Relaxed) => "cancelled".into(),
                None => {
                    // The proof that every file arrived, which a conversion asks for.
                    let _ = std::fs::write(complete_mark(&fetch.dir), b"");
                    "done".into()
                }
            };
            *fetch.status.lock().unwrap() = end;
        });
        Ok(id)
    }
}

/// Whether a folder still holds a download that did not end.
pub fn has_parts(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| {
            let p = e.path();
            if p.is_dir() {
                has_parts(&p)
            } else {
                p.extension().is_some_and(|x| x == "part")
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn addresses_and_engines() {
        assert_eq!(
            repo_from("https://huggingface.co/inclusionAI/Agent-Venus-35BA3B").as_deref(),
            Some("inclusionAI/Agent-Venus-35BA3B")
        );
        assert_eq!(
            repo_from(" huggingface.co/a/b/tree/main?x=1 ").as_deref(),
            Some("a/b")
        );
        assert_eq!(repo_from("a/b").as_deref(), Some("a/b"));
        assert_eq!(repo_from("https://huggingface.co/datasets/a/b"), None);
        assert_eq!(repo_from("https://example.com/a/../b"), None);
        assert_eq!(repo_from("justone"), None);
        assert_eq!(
            engine_for("qwen4_moe", "qwen4_moe_text", false).map(|e| e.0),
            Some("qwen4exp")
        );
        assert_eq!(engine_for("", "", true).map(|e| e.0), Some("mistral5"));
        assert_eq!(engine_for("llama", "", false), None);
        let f = |p: &str| HfFile {
            path: p.into(),
            bytes: 1,
            sha256: None,
        };
        assert_eq!(
            needed(&[
                f("config.json"),
                f("assets/a.png"),
                f(".gitattributes"),
                f("tokenizer-compat/vocab.json")
            ])
            .len(),
            2
        );
    }
}
