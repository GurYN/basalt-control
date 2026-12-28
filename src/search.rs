//! Models already published as Basalt packs on Hugging Face: a search by name that reads the files of each repository
//! (size, quantization, engine) and says which pack suits this machine. It advises; every file stays downloadable.

use crate::App;
use crate::models::{self, HfFile};
use serde::Serialize;
use serde_json::{Value, json};
use std::time::Duration;

/// The author of Basalt itself; the configured pack author (the RTX 40 fork's by default) counts as official too.
const UPSTREAM: &str = "jesdga";
/// Engines that keep routed experts in host RAM when the card is too small.
const MOE: [&str; 6] = [
    "qwen4exp",
    "qwen35moe",
    "deepseek41",
    "hy4flash",
    "mistral5",
    "glm5next",
];
const GIB: f64 = 1_073_741_824.0;

#[derive(Serialize)]
pub struct Hit {
    pub repo: String,
    pub file: String,
    pub bytes: u64,
    pub quant: Option<String>,
    pub engine: Option<&'static str>,
    pub official: bool,
    pub rtx40: bool,
    pub downloads: u64,
    pub modified: Option<String>,
    /// "ok", "tight", "slow", "no" or "unknown".
    pub fit: &'static str,
    pub reason: String,
    pub cautions: Vec<String>,
    /// A file of this name is already in the store.
    pub local: bool,
    pub advised: bool,
    pub score: i64,
}

#[derive(Serialize)]
pub struct Other {
    pub repo: String,
    /// "gguf" or "checkpoint".
    pub kind: &'static str,
    pub downloads: u64,
}

#[derive(Serialize)]
pub struct Found {
    pub query: String,
    pub machine: Value,
    pub hits: Vec<Hit>,
    pub others: Vec<Other>,
    pub remarks: Vec<String>,
}

/// The quantization a file name carries: "Agent-Venus-35BA3B-NVFP4.basalt" -> NVFP4.
pub fn quant_of(file: &str) -> Option<String> {
    let name = file.rsplit('/').next().unwrap_or(file).to_ascii_uppercase();
    name.split(['-', '.', ' '])
        .find(|s| {
            let b = s.as_bytes();
            ["NVFP", "MXFP", "FP8", "STQ", "EXL3", "BF16", "INT8"]
                .iter()
                .any(|p| s.starts_with(p))
                || (b.len() >= 2 && b[0] == b'Q' && b[1].is_ascii_digit())
                || (b.len() >= 3 && s.starts_with("IQ") && b[2].is_ascii_digit())
        })
        .map(str::to_string)
}

fn engine_from(file: &str, repo: &str, tags: &[&str]) -> Option<&'static str> {
    crate::flags::engine_of(file)
        .or_else(|| crate::flags::engine_of(repo))
        .or_else(|| tags.iter().find_map(|t| crate::flags::engine_of(t)))
        .or_else(|| {
            tags.iter()
                .any(|t| matches!(*t, "qwen4" | "qwen4_moe" | "qwen4_exp"))
                .then_some("qwen4exp")
        })
}

/// Whether a pack of this size runs well here. An estimate from the sizes: the card, less 1.5 GiB for the context and the
/// desktop, and the RAM the engine may lock. A Qwen4 pack leaves its n-gram table (10.7 GiB) on the SSD by design.
pub fn fit(engine: Option<&str>, gib: f64, vram: f64, lockable: f64) -> (&'static str, String) {
    let Some(engine) = engine else {
        return (
            "unknown",
            tr!(
                "Architecture not recognised from the names: no estimate.",
                "Architecture non reconnue d'après les noms: pas d'estimation."
            ),
        );
    };
    if vram == 0.0 {
        return (
            "unknown",
            tr!(
                "Graphics card unreadable: no estimate.",
                "Carte graphique illisible: pas d'estimation."
            ),
        );
    }
    let card = (vram - 1.5).max(0.0);
    if !MOE.contains(&engine) {
        return if gib <= card {
            (
                "ok",
                tr!(
                    "{gib:.1} GiB: fits on the card ({vram:.0} GiB).",
                    "{gib:.1} Gio: tient dans la carte ({vram:.0} Gio)."
                ),
            )
        } else {
            (
                "no",
                tr!(
                    "{gib:.1} GiB for a {vram:.0} GiB card: this engine keeps all weights on the card.",
                    "{gib:.1} Gio pour une carte de {vram:.0} Gio: ce moteur garde tous les poids dans la carte."
                ),
            )
        };
    }
    let need = if engine == "qwen4exp" {
        (gib - 10.7).max(0.0)
    } else {
        gib
    };
    let room = card + lockable;
    if need <= card {
        (
            "ok",
            tr!(
                "{need:.1} GiB to load: fits on the card ({vram:.0} GiB).",
                "{need:.1} Gio à charger: tient dans la carte ({vram:.0} Gio)."
            ),
        )
    } else if need <= room {
        (
            "ok",
            tr!(
                "{need:.1} GiB to load for {room:.1} GiB across the card and lockable RAM: experts partly in RAM, no reads from the SSD.",
                "{need:.1} Gio à charger pour {room:.1} Gio entre la carte et la RAM verrouillable: experts en partie en RAM, sans lecture du SSD."
            ),
        )
    } else if need <= room * 1.12 {
        (
            "tight",
            tr!(
                "{need:.1} GiB to load for {room:.1} GiB across the card and lockable RAM: a small share of the experts would be read from the SSD.",
                "{need:.1} Gio à charger pour {room:.1} Gio entre la carte et la RAM verrouillable: une petite part des experts serait lue depuis le SSD."
            ),
        )
    } else {
        (
            "slow",
            tr!(
                "{need:.1} GiB to load for {room:.1} GiB across the card and lockable RAM: about {:.0} GiB of experts read from the SSD, very slow.",
                "{need:.1} Gio à charger pour {room:.1} Gio entre la carte et la RAM verrouillable: environ {:.0} Gio d'experts lus depuis le SSD, très lent.",
                need - room
            ),
        )
    }
}

fn encode(q: &str) -> String {
    q.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

async fn list(app: &App, query: &str) -> Vec<Value> {
    let url = format!("https://huggingface.co/api/models?{query}&full=true");
    let Ok(r) = models::hf_get(app, &url)
        .timeout(Duration::from_secs(20))
        .send()
        .await
    else {
        return Vec::new();
    };
    if !r.status().is_success() {
        return Vec::new();
    }
    r.json::<Value>()
        .await
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

pub async fn search(app: &App, query: &str) -> Result<Found, String> {
    let q = query.trim();
    if q.len() > 80 {
        return Err(tr!("search query too long", "recherche trop longue"));
    }
    let e = encode(q);
    let queries = if q.is_empty() {
        vec![
            "filter=basalt&sort=downloads&direction=-1&limit=60".to_string(),
            format!("author={}&search=Basalt&limit=100", app.cfg.pack_author),
        ]
    } else {
        vec![
            format!("search={e}&filter=basalt&limit=50"),
            format!("search={e}%20basalt&limit=50"),
            format!("search={e}&sort=downloads&direction=-1&limit=60"),
        ]
    };
    let mut repos: Vec<Value> = Vec::new();
    for found in futures_util::future::join_all(queries.iter().map(|u| list(app, u))).await {
        for m in found {
            if !repos.iter().any(|r| r["id"] == m["id"]) {
                repos.push(m);
            }
        }
    }
    if repos.is_empty() {
        return Err(tr!(
            "Hugging Face returned nothing for this search (or is not responding).",
            "Hugging Face n'a rien renvoyé pour cette recherche (ou ne répond pas)."
        ));
    }
    let has = |m: &Value, ext: &str| {
        m["siblings"].as_array().into_iter().flatten().any(|s| {
            s["rfilename"]
                .as_str()
                .is_some_and(|n| n.to_ascii_lowercase().ends_with(ext))
        })
    };
    let downloads = |m: &Value| m["downloads"].as_u64().unwrap_or(0);
    let tags_of = |m: &Value| -> Vec<String> {
        m["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_str())
            .map(|t| t.strip_prefix("base_model:").unwrap_or(t).to_string())
            .collect()
    };

    let mut with_packs: Vec<&Value> = repos
        .iter()
        .filter(|m| has(m, ".basalt") && m["id"].as_str().is_some_and(models::repo_ok))
        .collect();
    with_packs.sort_by_key(|m| {
        std::cmp::Reverse((
            [app.cfg.pack_author.as_str(), UPSTREAM]
                .iter()
                .any(|a| m["id"].as_str().unwrap_or("").starts_with(&format!("{a}/"))),
            downloads(m),
        ))
    });
    let mut remarks = Vec::new();
    if with_packs.len() > 16 {
        remarks.push(tr!("{} pack repositories found: the first 16 are read. Narrow the search to see the others.", "{} dépôts de packs trouvés: les 16 premiers sont lus. Précisez la recherche pour voir les autres.", with_packs.len()));
        with_packs.truncate(16);
    }
    let ids: Vec<String> = with_packs
        .iter()
        .map(|m| m["id"].as_str().unwrap_or("").to_string())
        .collect();
    let read: Vec<Result<Vec<HfFile>, String>> =
        futures_util::future::join_all(ids.iter().map(|id| models::hf_files(app, id))).await;
    let trees: Vec<(&Value, Result<Vec<HfFile>, String>)> =
        with_packs.into_iter().zip(read).collect();

    let live = app.sys.live().await;
    let vram = live
        .gpus
        .first()
        .map_or(0.0, |g| g.mem_total_mib as f64 / 1024.0);
    let ram = live.ram_total_mib as f64 / 1024.0;
    let lockable = if cfg!(windows) {
        ram * 0.45
    } else {
        (ram - 6.0).max(0.0)
    };
    // The same name at the same size: a pack of ours converted under that name is another file.
    let local: Vec<(String, u64)> = models::packs(app)
        .into_iter()
        .map(|p| (p.name.to_ascii_lowercase(), p.bytes))
        .collect();

    let mut hits = Vec::new();
    for (m, tree) in trees {
        let repo = m["id"].as_str().unwrap_or("").to_string();
        let Ok(files) = tree else {
            remarks.push(tr!(
                "{repo}: file list unreadable.",
                "{repo}: liste des fichiers illisible."
            ));
            continue;
        };
        let tags = tags_of(m);
        let tag_refs: Vec<&str> = tags.iter().map(String::as_str).collect();
        let official = [app.cfg.pack_author.as_str(), UPSTREAM]
            .iter()
            .any(|a| repo.starts_with(&format!("{a}/")));
        let lower = repo.to_ascii_lowercase();
        let rtx40 = lower.contains("rtx40")
            || tag_refs
                .iter()
                .any(|t| t.to_ascii_lowercase().contains("rtx40"));
        for f in files.iter().filter(|f| {
            f.path.to_ascii_lowercase().ends_with(".basalt") && models::file_ok(&f.path)
        }) {
            let quant = quant_of(&f.path);
            let engine = engine_from(&f.path, &repo, &tag_refs);
            let gib = f.bytes as f64 / GIB;
            let (level, reason) = fit(engine, gib, vram, lockable);
            let mut cautions = Vec::new();
            let native_gguf = engine == Some("qwen4exp")
                && quant
                    .as_deref()
                    .is_some_and(|q| q.starts_with('Q') && q.contains("_K"));
            if native_gguf {
                cautions.push(tr!("Experts in GGUF Q*_K format: the Qwen4 engine installed here refused to load such a pack (tested on 2026-12-27).", "Experts au format GGUF Q*_K: le moteur Qwen4 installé ici a refusé de charger un tel pack (essai du 27/12/2026)."));
            }
            if !rtx40 {
                cautions.push(tr!("Made for the original Basalt (RTX 50 cards): loading on the RTX 40 version is not guaranteed.", "Fait pour le Basalt d'origine (cartes RTX 50): le chargement sur la version RTX 40 n'est pas garanti."));
            }
            if !official {
                cautions.push(tr!("Community release: neither Basalt nor this application has verified it.", "Publication de la communauté: ni Basalt ni cette application ne l'ont vérifiée."));
            }
            let score = match level {
                "ok" => 300,
                "tight" => 200,
                "unknown" => 150,
                "slow" => 100,
                _ => 0,
            } + if official { 40 } else { 0 }
                + if rtx40 { 25 } else { 0 }
                - if native_gguf { 80 } else { 0 }
                + ((downloads(m) as f64 + 1.0).ln() * 2.0).min(20.0) as i64;
            let name = f
                .path
                .rsplit('/')
                .next()
                .unwrap_or(&f.path)
                .to_ascii_lowercase();
            hits.push(Hit {
                repo: repo.clone(),
                file: f.path.clone(),
                bytes: f.bytes,
                quant,
                engine,
                official,
                rtx40,
                downloads: downloads(m),
                modified: m["lastModified"]
                    .as_str()
                    .map(|d| d.chars().take(10).collect()),
                fit: level,
                reason,
                cautions,
                local: local.contains(&(name, f.bytes)),
                advised: false,
                score: if native_gguf { score.min(120) } else { score },
            });
        }
    }
    hits.sort_by(|a, b| b.score.cmp(&a.score).then(a.bytes.cmp(&b.bytes)));
    if let Some(first) = hits
        .first_mut()
        .filter(|h| matches!(h.fit, "ok" | "tight") && h.score > 120)
    {
        first.advised = true;
    } else if hits.iter().any(|h| h.fit != "unknown") {
        remarks.push(tr!(
            "None of these packs seems a good fit for this machine: no recommendation.",
            "Aucun de ces packs ne semble bien convenir à cette machine: pas de conseil."
        ));
    }

    let mut others: Vec<Other> = repos
        .iter()
        .filter(|m| !has(m, ".basalt"))
        .filter_map(|m| {
            let repo = m["id"].as_str().filter(|r| models::repo_ok(r))?.to_string();
            let tags = tags_of(m);
            let refs: Vec<&str> = tags.iter().map(String::as_str).collect();
            let kind = if has(m, ".gguf") {
                "gguf"
            } else if has(m, ".safetensors") && engine_from("", &repo, &refs).is_some() {
                "checkpoint"
            } else {
                return None;
            };
            Some(Other {
                repo,
                kind,
                downloads: downloads(m),
            })
        })
        .collect();
    others.sort_by_key(|o| std::cmp::Reverse(o.downloads));
    others.truncate(12);
    if hits.is_empty() {
        remarks.push(tr!("No published Basalt pack for this search. The repositories below need a conversion.", "Aucun pack Basalt publié pour cette recherche. Les dépôts ci-dessous demandent une conversion."));
    }
    Ok(Found {
        query: q.to_string(),
        machine: json!({ "vram_gib": vram, "ram_gib": ram, "ram_lockable_gib": lockable }),
        hits,
        others,
        remarks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantizations_and_fit() {
        assert_eq!(
            quant_of("Agent-Venus-35BA3B-NVFP4.basalt").as_deref(),
            Some("NVFP4")
        );
        assert_eq!(
            quant_of("x/Agent-Venus-35B-A3B-Q4_K_M.basalt").as_deref(),
            Some("Q4_K_M")
        );
        assert_eq!(
            quant_of("Muse-Glimmer-1.5-30B-IQ3_S-Basalt-RTX40.basalt").as_deref(),
            Some("IQ3_S")
        );
        assert_eq!(quant_of("Qwen4-35B-A3B.basalt"), None);
        // The measured cases of the 16 GiB card with 32 GiB of RAM (14.4 GiB lockable).
        assert_eq!(fit(Some("qwen4exp"), 32.0, 16.0, 14.4).0, "ok");
        assert_eq!(fit(Some("mistral5"), 55.1, 16.0, 14.4).0, "slow");
        assert_eq!(fit(Some("gemma4"), 20.0, 16.0, 14.4).0, "no");
        assert_eq!(fit(None, 20.0, 16.0, 14.4).0, "unknown");
        assert_eq!(encode("Agent Venus/x"), "Agent%20Venus%2Fx");
    }
}
