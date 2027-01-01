//! Automatic tuning: which engine settings make one model of a profile fastest on this machine. The model is started
//! with the profile as it is and measured (a long answer for the decode speed, a long prompt for the prompt speed),
//! then once per candidate value of each chosen setting; a value is kept when it beats what is kept so far by more
//! than the noise threshold, and the next setting is tried on top of it. The result is advice: nothing changes in a
//! profile until the user applies it. One tuning at a time, never beside a benchmark; the profile that was running
//! before is started again at the end.

use crate::St;
use crate::bench::{health, name_of, stop_and_wait};
use crate::flags::FlagTable;
use crate::supervisor::{Phase, Profile};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// One setting the tuning may vary.
#[derive(Serialize, Clone)]
pub struct Dim {
    pub key: String,
    pub title: String,
    pub note: String,
    /// False when a value of it can change what the model answers.
    pub exact: bool,
    /// The values tried; null stands for the setting left out (the engine's own default).
    pub values: Vec<Value>,
    /// Added by the user: Basalt Control knows neither what it does nor whether it changes the answers.
    pub custom: bool,
}

/// A setting the user added to those a tuning can try, with the values to try.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Extra {
    pub key: String,
    pub values: Vec<Value>,
}

impl Extra {
    fn file(data_dir: &Path) -> PathBuf {
        data_dir.join("tune_dims.json")
    }

    pub fn load(data_dir: &Path) -> Vec<Extra> {
        std::fs::read_to_string(Self::file(data_dir))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(data_dir: &Path, list: &[Extra]) -> std::io::Result<()> {
        if list.is_empty() {
            let _ = std::fs::remove_file(Self::file(data_dir));
            return Ok(());
        }
        std::fs::write(
            Self::file(data_dir),
            serde_json::to_string_pretty(list).unwrap_or_default(),
        )
    }

    /// The list as it may be kept: names of settings, a few plain values each, no setting twice.
    pub fn checked(list: Vec<Extra>) -> Result<Vec<Extra>, String> {
        let mut out: Vec<Extra> = Vec::new();
        if list.len() > 40 {
            return Err(tr!(
                "too many settings (40 at most)",
                "trop de réglages (40 au plus)"
            ));
        }
        for mut e in list {
            e.key = e.key.trim().trim_start_matches("--").to_string();
            let named = !e.key.is_empty()
                && e.key.len() <= 64
                && e.key
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
            if !named {
                return Err(tr!(
                    "\"{}\" is not the name of a setting",
                    "« {} » n'est pas un nom de réglage",
                    e.key
                ));
            }
            if matches!(e.key.as_str(), "model" | "alias") {
                return Err(tr!(
                    "\"{}\" cannot be tuned",
                    "« {} » ne se règle pas",
                    e.key
                ));
            }
            if out.iter().any(|o| o.key == e.key) {
                return Err(tr!(
                    "\"{}\" is there twice",
                    "« {} » est là deux fois",
                    e.key
                ));
            }
            let plain = |v: &Value| match v {
                Value::Null | Value::Bool(_) | Value::Number(_) => true,
                Value::String(s) => !s.is_empty() && s.len() <= 200,
                _ => false,
            };
            let mut values: Vec<Value> = Vec::new();
            for v in e.values {
                if !plain(&v) {
                    return Err(tr!(
                        "\"{}\": a value must be a number, on/off, a short text or the default",
                        "« {} »: une valeur est un nombre, oui/non, un texte court ou le défaut",
                        e.key
                    ));
                }
                if !values.contains(&v) {
                    values.push(v);
                }
            }
            if values.is_empty() || values.len() > 8 {
                return Err(tr!(
                    "\"{}\": one to eight values to try",
                    "« {} »: une à huit valeurs à essayer",
                    e.key
                ));
            }
            out.push(Extra { key: e.key, values });
        }
        Ok(out)
    }
}

/// The settings the user added, for a pack run by this engine: those the flag table does not refuse for it, and
/// that are not among the built-in ones.
pub fn extras(table: &FlagTable, engine: &str, list: &[Extra], built_in: &[Dim]) -> Vec<Dim> {
    list.iter()
        .filter(|e| table.accepts(&e.key, engine) != Some(false))
        .filter(|e| built_in.iter().all(|d| d.key != e.key))
        .map(|e| Dim {
            key: e.key.clone(),
            title: e.key.clone(),
            note: String::new(),
            exact: true,
            values: e.values.clone(),
            custom: true,
        })
        .collect()
}

fn dim(key: &'static str, exact: bool, values: Vec<Value>, title: String, note: String) -> Dim {
    Dim {
        key: key.to_string(),
        title,
        note,
        exact,
        values,
        custom: false,
    }
}

/// The KV formats worth comparing on an engine; empty when it has one sensible choice.
fn kv_formats(engine: &str) -> Vec<Value> {
    let names: &[&str] = match engine {
        "qwen4exp" | "qwen35" | "qwen35moe" => &["fp16", "int8", "nvfp4"],
        "museglimmer" | "inkling2" => &["fp16", "fp8", "int8", "nvfp4"],
        "mistral5" => &["fp8", "int8"],
        "gemma4" | "deepseek41" | "ernie55" => &["fp16", "fp8"],
        _ => &[],
    };
    names.iter().map(|n| json!(n)).collect()
}

/// The settings that can be tuned for a pack run by this engine, as the flag table of the installed release allows
/// them. cpus is the number of logical processors.
pub fn dims(table: &FlagTable, engine: &str, cpus: usize) -> Vec<Dim> {
    let workers: Vec<Value> = {
        let mut v = vec![Value::Null];
        for n in [cpus / 4, cpus / 2, cpus * 3 / 4] {
            if n >= 2 && !v.contains(&json!(n)) {
                v.push(json!(n));
            }
        }
        v
    };
    let all = vec![
        dim(
            "pool-affinity",
            true,
            vec![Value::Null, json!("p-cores"), json!("all")],
            tr!(
                "Processors of the CPU experts",
                "Processeurs des experts CPU"
            ),
            tr!(
                "Which cores compute the experts the card does not hold: the fast cores only, or all of them.",
                "Quels cœurs calculent les experts que la carte ne contient pas: les cœurs rapides seulement, ou tous."
            ),
        ),
        dim(
            "pool-workers",
            true,
            workers,
            tr!(
                "Threads of the CPU experts",
                "Fils d'exécution des experts CPU"
            ),
            tr!(
                "How many threads compute the experts held in RAM.",
                "Combien de fils d'exécution calculent les experts gardés en RAM."
            ),
        ),
        dim(
            "prefill-cpu-share",
            true,
            vec![Value::Null, json!(0.0), json!(0.2), json!(0.4), json!(0.6)],
            tr!(
                "CPU share of the prompt",
                "Part du processeur dans le prompt"
            ),
            tr!(
                "Share of the prompt's streamed experts computed by the CPU instead of being copied to the card.",
                "Part des experts du prompt calculée par le processeur au lieu d'être copiée sur la carte."
            ),
        ),
        dim(
            "ple-io",
            true,
            vec![json!("direct"), json!("ram")],
            tr!("N-gram table", "Table n-gram"),
            tr!(
                "Read from the SSD on demand (no RAM), or held whole in RAM (faster reads, takes the RAM).",
                "Lue sur le SSD à la demande (sans RAM), ou gardée entière en RAM (lectures plus rapides, prend la RAM)."
            ),
        ),
        dim(
            "resident-experts",
            true,
            vec![json!(true), json!(false)],
            tr!("Experts locked in RAM", "Experts verrouillés en RAM"),
            tr!(
                "Keep the experts the card does not hold in page-locked RAM, or leave them to a file mapping.",
                "Garder en RAM verrouillée les experts hors de la carte, ou les laisser à un mappage de fichier."
            ),
        ),
        dim(
            "drafter",
            true,
            vec![Value::Null, json!("dmtp"), json!("dflash2"), json!("mtp")],
            tr!("Drafter", "Brouillon utilisé"),
            tr!(
                "Which drafter proposes the tokens, when the pack holds several: DFlash 2 (blocks), MTP, or both together (dmtp). A pack without the one asked refuses to start; the trial then shows as failed.",
                "Quel brouillon propose les tokens, quand le pack en contient plusieurs: DFlash 2 (par blocs), MTP, ou les deux ensemble (dmtp). Un pack sans celui demandé refuse de démarrer; l'essai apparaît alors en échec."
            ),
        ),
        dim(
            "spec",
            true,
            vec![Value::Null, json!(4), json!(8), json!(12), json!(16)],
            tr!("Draft window", "Fenêtre de brouillon"),
            tr!(
                "How many tokens the drafter proposes at once; each is verified, so answers stay the same.",
                "Combien de tokens le brouillon propose d'un coup; chacun est vérifié, les réponses restent donc les mêmes."
            ),
        ),
        dim(
            "suffix-draft",
            true,
            vec![Value::Null, json!(0)],
            tr!(
                "Drafts from earlier text",
                "Brouillons tirés du texte précédent"
            ),
            tr!(
                "Fill draft windows from an earlier repeat of the same tokens, or use the drafter only.",
                "Remplir les fenêtres de brouillon depuis une répétition antérieure, ou n'utiliser que le brouillon du modèle."
            ),
        ),
        dim(
            "mtp-window",
            true,
            vec![Value::Null, json!(8192), json!(0)],
            tr!(
                "Context read by the drafter",
                "Contexte lu par le brouillon"
            ),
            tr!(
                "How far back the drafter looks: 32,768 cells by default, fewer, or everything (0).",
                "Jusqu'où le brouillon regarde en arrière: 32 768 cellules par défaut, moins, ou tout (0)."
            ),
        ),
        dim(
            "mtp-max-t",
            true,
            vec![Value::Null, json!(4), json!(6)],
            tr!(
                "Longest window of the MTP drafter",
                "Fenêtre maximale du brouillon MTP"
            ),
            tr!(
                "Caps the windows the MTP drafter fills itself; longer ones then come only from earlier text.",
                "Plafonne les fenêtres que le brouillon MTP remplit lui-même; les plus longues ne viennent alors que du texte précédent."
            ),
        ),
        dim(
            "draft-experts",
            true,
            vec![Value::Null, json!(64), json!(96), json!(128)],
            tr!("Experts of the drafter", "Experts du brouillon"),
            tr!(
                "How many experts the drafter keeps per stage: more make better drafts and take more VRAM.",
                "Combien d'experts le brouillon garde par étage: plus il y en a, meilleurs sont les brouillons, et plus ils prennent de VRAM."
            ),
        ),
        dim(
            "prefill",
            true,
            vec![
                Value::Null,
                json!("auto:8192"),
                json!("auto:32768"),
                json!("auto:65536"),
            ],
            tr!("Size of the prompt chunks", "Taille des blocs du prompt"),
            tr!(
                "A long prompt is read in chunks: the largest size a chunk may have. It changes the reading speed only.",
                "Un long prompt est lu par blocs: la taille maximale d'un bloc. Seule la vitesse de lecture change."
            ),
        ),
        dim(
            "kv",
            false,
            kv_formats(engine),
            tr!(
                "Format of the conversation memory (KV)",
                "Format de la mémoire de conversation (KV)"
            ),
            tr!(
                "Fewer bits take less VRAM and leave more room for experts, at a small cost in fidelity.",
                "Moins de bits prennent moins de VRAM et laissent plus de place aux experts, au prix d'un peu de fidélité."
            ),
        ),
        dim(
            "route-tail-skip",
            false,
            vec![Value::Null, json!(true)],
            tr!(
                "Skip the least useful experts",
                "Sauter les experts les moins utiles"
            ),
            tr!(
                "Skips low-ranked experts that no card holds. Faster, and it changes the answers.",
                "Saute les experts mal classés qu'aucune carte ne contient. Plus rapide, et cela change les réponses."
            ),
        ),
        dim(
            "route-prior",
            false,
            vec![Value::Null, json!(true)],
            tr!(
                "Prefer the experts on the card",
                "Préférer les experts sur la carte"
            ),
            tr!(
                "Nudges the routing towards experts already in VRAM. Faster, and it changes the answers.",
                "Pousse le routage vers les experts déjà en VRAM. Plus rapide, et cela change les réponses."
            ),
        ),
    ];
    all.into_iter()
        .filter(|d| d.values.len() > 1 && table.accepts(&d.key, engine) == Some(true))
        .collect()
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Trial {
    /// The setting tried; empty for the profile as it is.
    pub key: String,
    /// Its name, in the language of the moment.
    #[serde(default)]
    pub title: String,
    /// False when this value can change what the model answers.
    #[serde(default)]
    pub exact: bool,
    /// Its value; null when it was left out.
    pub value: Value,
    pub load_seconds: Option<f64>,
    /// Writing speed on prose.
    pub decode_tok_s: Option<f64>,
    /// Writing speed when the answer repeats text it was given (a file rewritten with a small change).
    #[serde(default)]
    pub code_tok_s: Option<f64>,
    pub prompt_tok_s: Option<f64>,
    pub prompt_tokens: u64,
    pub vram_mib: Option<u64>,
    pub ram_mib: Option<u64>,
    /// Against the profile as it is: 1 is the same speed.
    pub score: Option<f64>,
    /// Against what was kept when it was tried: 1 is the same speed.
    #[serde(default)]
    pub over_best: Option<f64>,
    /// Measured a second time right after what was kept, when the first measure beat it: this value against that
    /// one, 1 the same speed. A value is kept only when both measures clear the threshold.
    #[serde(default)]
    pub again: Option<f64>,
    pub kept: bool,
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Run {
    pub id: String,
    pub started: u64,
    pub finished: Option<u64>,
    /// "running", "done", "cancelled".
    pub status: String,
    pub step: String,
    pub profile_id: String,
    pub profile: String,
    pub model: String,
    pub repeats: u32,
    /// Weight of the decode speed in the score, 0 to 1; the rest is the prompt speed.
    pub decode_weight: f64,
    pub prompt_words: u32,
    /// What a value must gain over what is kept: at least 2 %, more when the measures are noisy.
    pub threshold_pct: f64,
    /// How far two measures of the same settings were apart, in percent of the score.
    #[serde(default)]
    pub noise_pct: Option<f64>,
    /// Whether the requests were not the built-in ones: such a tuning does not compare with the others.
    #[serde(default)]
    pub custom_tests: bool,
    /// Starts planned, the first one included; two more each time a value is measured again before it is kept.
    pub total: usize,
    /// Starts done so far.
    #[serde(default)]
    pub starts: usize,
    /// The settings the model had in the profile when the tuning started: the profile may change afterwards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Map<String, Value>>,
    pub baseline: Option<Trial>,
    /// The profile as it is and the suggested settings, measured again one after the other at the end.
    #[serde(default)]
    pub confirm: Option<Confirm>,
    pub trials: Vec<Trial>,
    /// What the tuning would change in the model's settings; null removes the setting.
    pub changes: Map<String, Value>,
    /// What each changed setting was before (null: left to Basalt's default).
    #[serde(default)]
    pub before: Map<String, Value>,
    pub gain_pct: Option<f64>,
    #[serde(default)]
    pub applied: bool,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Confirm {
    pub before: Trial,
    pub after: Trial,
    /// The gain of the second over the first, in percent; None when one of them could not be measured.
    pub gain_pct: Option<f64>,
    /// Whether that gain is above the threshold.
    pub confirmed: bool,
}

/// The requests a tuning measures with, as the user set them. An empty text means the built-in one.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(default)]
pub struct Tests {
    /// The question whose long answer gives the writing speed.
    pub write_prompt: String,
    pub write_tokens: u32,
    /// What is asked of the text to give back.
    pub rewrite_prompt: String,
    /// The text to give back; empty for a generated Python module.
    pub rewrite_text: String,
    pub rewrite_tokens: u32,
    /// The text whose reading is timed; empty for generated words, as many as the tuning asks.
    pub read_text: String,
    /// The least a value must gain to be kept, in percent, however quiet the measures are.
    pub min_gain_pct: f64,
}

impl Default for Tests {
    fn default() -> Self {
        Tests {
            write_prompt: String::new(),
            write_tokens: 400,
            rewrite_prompt: String::new(),
            rewrite_text: String::new(),
            rewrite_tokens: 400,
            read_text: String::new(),
            min_gain_pct: 2.0,
        }
    }
}

pub const TEXT_MAX: usize = 400_000;

impl Tests {
    /// The same, within bounds; an error when a text is too long.
    pub fn checked(mut self) -> Result<Tests, String> {
        for s in [
            &mut self.write_prompt,
            &mut self.rewrite_prompt,
            &mut self.rewrite_text,
            &mut self.read_text,
        ] {
            if s.len() > TEXT_MAX {
                return Err(tr!(
                    "a text is too long (400,000 characters at most)",
                    "un texte est trop long (400 000 caractères au plus)"
                ));
            }
            if s.trim().is_empty() {
                s.clear();
            }
        }
        self.write_tokens = self.write_tokens.clamp(50, 4000);
        self.rewrite_tokens = self.rewrite_tokens.clamp(50, 4000);
        self.min_gain_pct = if self.min_gain_pct.is_finite() {
            self.min_gain_pct.clamp(0.5, 20.0)
        } else {
            2.0
        };
        Ok(self)
    }
    pub fn load(dir: &std::path::Path) -> Tests {
        std::fs::read_to_string(dir.join("tune_tests.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<Tests>(&s).ok())
            .and_then(|t| t.checked().ok())
            .unwrap_or_default()
    }
    pub fn save(&self, dir: &std::path::Path) -> std::io::Result<()> {
        // Write beside, then rename: a crash mid-write never leaves half a file.
        let tmp = dir.join("tune_tests.json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, dir.join("tune_tests.json"))
    }
}

/// What a tuning is asked to do.
pub struct Plan {
    pub profile: Profile,
    /// Index of the model in the profile.
    pub index: usize,
    pub dims: Vec<Dim>,
    pub repeats: u32,
    pub decode_weight: f64,
    pub prompt_words: u32,
    pub tests: Tests,
}

#[derive(Default)]
pub struct Tune {
    pub current: Mutex<Option<Run>>,
    busy: AtomicBool,
    cancel: AtomicBool,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn dir(app: &St) -> PathBuf {
    app.data_dir.join("tune")
}

/// A text of about that many words, different for each seed, with the look of prose: the prompt whose reading is timed.
pub fn filler(words: u32, seed: u64) -> String {
    const WORDS: [&str; 96] = [
        "the", "engine", "reads", "a", "long", "prompt", "before", "it", "writes", "its", "answer",
        "and", "memory", "holds", "every", "token", "of", "context", "while", "experts", "wait",
        "in", "their", "layers", "for", "work", "that", "router", "sends", "them", "one", "by",
        "after", "another", "card", "keeps", "what", "fits", "rest", "stays", "on", "disk", "or",
        "system", "until", "needed", "again", "speed", "depends", "many", "small", "choices",
        "made", "at", "start", "such", "as", "where", "weights", "live", "how", "threads", "share",
        "cores", "which", "values", "are", "rounded", "when", "table", "is", "read", "from",
        "storage", "user", "asks", "question", "model", "answers", "with", "care", "then", "next",
        "request", "arrives", "cache", "helps", "because", "earlier", "text", "returns", "often",
        "measured", "numbers", "decide", "outcome",
    ];
    let mut x = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let mut next = move || {
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (x >> 33) as usize
    };
    let mut out = format!("Document {seed}.\n\n");
    let mut left = words as usize;
    while left > 0 {
        let n = (8 + next() % 9).min(left);
        for i in 0..n {
            let w = WORDS[next() % WORDS.len()];
            if i == 0 {
                let mut c = w.chars();
                if let Some(f) = c.next() {
                    out.extend(f.to_uppercase());
                    out.push_str(c.as_str());
                }
            } else {
                out.push(' ');
                out.push_str(w);
            }
        }
        out.push_str(if next() % 5 == 0 { ".\n\n" } else { ". " });
        left -= n;
    }
    out
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let m = v.len() / 2;
    Some(if v.len() % 2 == 1 {
        v[m]
    } else {
        (v[m - 1] + v[m]) / 2.0
    })
}

/// The speeds a trial is judged on.
#[derive(Clone, Copy)]
pub struct Speeds {
    pub prose: f64,
    /// None when the engine gave no speed for the rewriting request.
    pub code: Option<f64>,
    pub prompt: f64,
}

impl Speeds {
    pub fn of(t: &Trial) -> Option<Speeds> {
        if t.error.is_some() {
            return None;
        }
        Some(Speeds {
            prose: t.decode_tok_s?,
            code: t.code_tok_s,
            prompt: t.prompt_tok_s?,
        })
    }
}

/// The speed of a trial against a reference: the weighted geometric mean of the writing ratio (prose and rewriting
/// count for half each when both were measured) and the reading ratio.
pub fn score(s: Speeds, base: Speeds, decode_weight: f64) -> Option<f64> {
    if s.prose <= 0.0 || s.prompt <= 0.0 || base.prose <= 0.0 || base.prompt <= 0.0 {
        return None;
    }
    let prose = (s.prose / base.prose).ln();
    let writing = match (s.code, base.code) {
        (Some(c), Some(c0)) if c > 0.0 && c0 > 0.0 => (prose + (c / c0).ln()) / 2.0,
        _ => prose,
    };
    let w = decode_weight.clamp(0.0, 1.0);
    Some((w * writing + (1.0 - w) * (s.prompt / base.prompt).ln()).exp())
}

/// The threshold a value must beat, from how far apart the measures of the same settings were: that spread, up to
/// 15 %, and never under the least gain asked. A value that beats it is measured again before it is kept.
pub fn threshold(noise_pct: f64, least: f64) -> f64 {
    noise_pct.min(15.0).max(least)
}

/// A module of small functions, the same for a seed: the text a rewriting request is asked to give back.
pub fn module(functions: u32, seed: u64) -> String {
    let mut out = format!("# module {seed}\n");
    for i in 0..functions as u64 {
        let k = (seed.wrapping_mul(31).wrapping_add(i * 7)) % 97 + 3;
        out.push_str(&format!(
            "\ndef step_{i}(values, limit={k}):\n    total = 0\n    for index, value in enumerate(values):\n        if value % {k} == 0 and index < limit:\n            total += value * {}\n    return total\n",
            k % 5 + 2
        ));
    }
    out
}

/// The settings with one of them changed: null removes it.
pub fn with_value(settings: &Map<String, Value>, key: &str, value: &Value) -> Map<String, Value> {
    let mut s = settings.clone();
    if value.is_null() {
        s.remove(key);
    } else {
        s.insert(key.to_string(), value.clone());
    }
    s
}

async fn chat(app: &St, model: &str, content: &str, max_tokens: u32) -> Result<Value, String> {
    // Thinking off: the tokens timed are those of the answer, the same kind from one trial to the next.
    let body = json!({ "model": model, "max_tokens": max_tokens, "temperature": 0, "enable_thinking": false, "messages": [{ "role": "user", "content": content }] });
    let v: Value = app
        .http
        .post(app.basalt_url("/v1/chat/completions"))
        .bearer_auth(app.basalt_key())
        .timeout(Duration::from_secs(1800))
        .json(&body)
        .send()
        .await
        .map_err(|e| tr!("request failed: {e}", "requête impossible: {e}"))?
        .json()
        .await
        .map_err(|e| tr!("unreadable response: {e}", "réponse illisible: {e}"))?;
    if !v["error"].is_null() {
        return Err(v["error"]["message"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| v["error"].to_string()));
    }
    Ok(v)
}

pub const REWRITE_PROMPT: &str = "Give this Python module back in full, unchanged except that step_0 is renamed first_step. Reply with the code only.";
pub const WRITE_PROMPT: &str = "Explain in detail, in plain prose without lists, how a hash map works: hashing, buckets, collisions, load factor and resizing. Write at least six paragraphs.";

impl Tune {
    pub fn busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
    fn edit(&self, f: impl FnOnce(&mut Run)) {
        if let Some(r) = self.current.lock().unwrap().as_mut() {
            f(r);
        }
    }

    /// Starts a tuning in the background; Err when one is going on.
    pub fn start(&self, app: St, plan: Plan, all: Vec<Profile>) -> Result<String, String> {
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err(tr!(
                "a tuning is already running",
                "un réglage est déjà en cours"
            ));
        }
        self.cancel.store(false, Ordering::SeqCst);
        let id = now().to_string();
        let entry = &plan.profile.models[plan.index];
        let total = 5 + plan
            .dims
            .iter()
            .map(|d| {
                let cur = current(&plan.profile, &entry.settings, &d.key);
                d.values.iter().filter(|v| **v != cur).count()
            })
            .sum::<usize>();
        *self.current.lock().unwrap() = Some(Run {
            id: id.clone(),
            started: now(),
            finished: None,
            status: "running".into(),
            step: tr!("Preparing…", "Préparation…"),
            profile_id: plan.profile.id.clone(),
            profile: plan.profile.name.clone(),
            model: name_of(entry),
            repeats: plan.repeats,
            decode_weight: plan.decode_weight,
            prompt_words: plan.prompt_words,
            threshold_pct: plan.tests.min_gain_pct,
            noise_pct: None,
            custom_tests: plan.tests != Tests::default(),
            total,
            starts: 0,
            settings: Some(entry.settings.clone()),
            baseline: None,
            confirm: None,
            trials: Vec::new(),
            changes: Map::new(),
            before: Map::new(),
            gain_pct: None,
            applied: false,
        });
        tokio::spawn(async move {
            run(&app, plan, all).await;
            let t = &app.tune;
            t.edit(|r| {
                r.status = if t.cancelled() {
                    "cancelled".into()
                } else {
                    "done".into()
                };
                r.finished = Some(now());
                r.step = String::new();
            });
            if let Some(r) = t.current.lock().unwrap().clone() {
                let _ = save(&app, &r);
            }
            t.busy.store(false, Ordering::SeqCst);
        });
        Ok(id)
    }
}

pub fn save(app: &St, r: &Run) -> std::io::Result<()> {
    std::fs::create_dir_all(dir(app))?;
    let text = serde_json::to_string_pretty(r).map_err(std::io::Error::other)?;
    std::fs::write(dir(app).join(format!("{}.json", r.id)), text)
}

/// The value a setting has now: the model's own, else the profile's engine-wide one, else null.
fn current(p: &Profile, settings: &Map<String, Value>, key: &str) -> Value {
    settings
        .get(key)
        .or_else(|| p.engine.get(key))
        .cloned()
        .unwrap_or(Value::Null)
}

/// Starts the profile and waits for its model; the seconds it took, or why it did not load.
async fn load(app: &St, p: &Profile) -> Result<f64, String> {
    stop_and_wait(app).await;
    let t = Instant::now();
    app.sup.start(app, p).await?;
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if app.tune.cancelled() {
            return Err(tr!("cancelled", "annulé"));
        }
        if health(app)
            .await
            .is_some_and(|h| h["loaded"] == json!(true))
        {
            return Ok(t.elapsed().as_secs_f64());
        }
        let s = app.sup.state();
        if s.phase == Phase::Stopped {
            return Err(s.last_exit.unwrap_or_else(|| {
                tr!(
                    "Basalt stopped while loading",
                    "Basalt s'est arrêté pendant le chargement"
                )
            }));
        }
        if t.elapsed() > Duration::from_secs(900) {
            return Err(tr!(
                "model not loaded after 15 minutes",
                "modèle pas chargé après 15 minutes"
            ));
        }
    }
}

/// One start of the model with these settings, measured.
async fn trial(
    app: &St,
    plan: &Plan,
    settings: &Map<String, Value>,
    key: &str,
    value: &Value,
    salt: u64,
) -> Trial {
    let mut t = Trial {
        key: key.to_string(),
        value: value.clone(),
        ..Trial::default()
    };
    let mut entry = plan.profile.models[plan.index].clone();
    entry.settings = settings.clone();
    let model = name_of(&entry);
    // The one model, alone: the others of the profile would only take time and memory.
    let p = Profile {
        id: format!("tune-{}", plan.profile.id),
        name: tr!("Tuning · {}", "Réglage · {}", plan.profile.name),
        models: vec![entry],
        ..plan.profile.clone()
    };
    match load(app, &p).await {
        Ok(s) => t.load_seconds = Some(s),
        Err(e) => {
            t.error = Some(e);
            return t;
        }
    }
    let live = app.sys.live().await;
    t.vram_mib = live.gpus.first().map(|g| g.mem_used_mib);
    t.ram_mib = Some(live.ram_used_mib);
    // A first short request, not counted: graphs and buffers are made on it.
    if let Err(e) = chat(app, &model, "Say hello.", 16).await {
        t.error = Some(e);
        return t;
    }
    let ts = &plan.tests;
    let (mut decode, mut code, mut prompt) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..plan.repeats.max(1) as u64 {
        if app.tune.cancelled() {
            t.error = Some(tr!("cancelled", "annulé"));
            return t;
        }
        let ask = if ts.write_prompt.is_empty() {
            WRITE_PROMPT
        } else {
            &ts.write_prompt
        };
        match chat(app, &model, ask, ts.write_tokens).await {
            Ok(v) => decode.extend(v["timings"]["predicted_per_second"].as_f64()),
            Err(e) => {
                t.error = Some(e);
                return t;
            }
        }
        // An answer that repeats what it was given, as when a file is edited: drafting from earlier text shows here
        // and nowhere in prose. The same modules for every trial.
        let ask = format!(
            "{}\n\n{}",
            if ts.rewrite_prompt.is_empty() {
                REWRITE_PROMPT
            } else {
                &ts.rewrite_prompt
            },
            if ts.rewrite_text.is_empty() {
                module(14, i + 1)
            } else {
                ts.rewrite_text.clone()
            }
        );
        match chat(app, &model, &ask, ts.rewrite_tokens).await {
            Ok(v) => code.extend(v["timings"]["predicted_per_second"].as_f64()),
            Err(e) => {
                t.error = Some(e);
                return t;
            }
        }
        // A different text each time: a prompt already read would come back from the cache.
        let text = if ts.read_text.is_empty() {
            format!(
                "{}\nReply with the single word: done.",
                filler(plan.prompt_words, salt * 100 + i)
            )
        } else {
            // A first line of its own: the cache goes by what a prompt starts with.
            format!(
                "[measure {}]\n{}\nReply with the single word: done.",
                salt * 100 + i,
                ts.read_text
            )
        };
        match chat(app, &model, &text, 8).await {
            Ok(v) => {
                prompt.extend(v["timings"]["prompt_per_second"].as_f64());
                t.prompt_tokens = v["usage"]["prompt_tokens"].as_u64().unwrap_or(0);
            }
            Err(e) => {
                t.error = Some(e);
                return t;
            }
        }
    }
    t.decode_tok_s = median(decode);
    t.code_tok_s = median(code);
    t.prompt_tok_s = median(prompt);
    if t.decode_tok_s.is_none() || t.prompt_tok_s.is_none() {
        t.error = Some(tr!(
            "Basalt gave no speed for these requests",
            "Basalt n'a donné aucune vitesse pour ces requêtes"
        ));
    }
    t
}

async fn run(app: &St, plan: Plan, all: Vec<Profile>) {
    let tn = &app.tune;
    let before = app.sup.state();
    let previous = (before.phase != Phase::Stopped)
        .then_some(before.profile_id)
        .flatten();
    let original = plan.profile.models[plan.index].settings.clone();
    let mut best = original.clone();
    let mut salt = 1u64;
    tn.edit(|r| {
        r.step = tr!(
            "Measuring the profile as it is…",
            "Mesure du profil tel qu'il est…"
        )
    });
    let bump = || tn.edit(|r| r.starts += 1);
    let base = trial(app, &plan, &best, "", &Value::Null, salt).await;
    bump();
    let measured = Speeds::of(&base);
    tn.edit(|r| {
        r.baseline = Some(Trial {
            score: measured.map(|_| 1.0),
            kept: true,
            exact: true,
            ..base.clone()
        })
    });
    if let Some(first) = measured {
        // The same settings twice more, each on a start of its own: how far apart the three are is what a gain
        // must clear, and their median is what the values are compared with.
        let mut limit = plan.tests.min_gain_pct;
        let mut s0 = first;
        let mut same = vec![base.clone()];
        for n in 2..=3 {
            if tn.cancelled() {
                break;
            }
            tn.edit(|r| {
                r.step = tr!(
                    "Measuring the profile again, to know the noise ({}/3)…",
                    "Nouvelle mesure du profil, pour connaître le bruit ({}/3)…",
                    n
                )
            });
            salt += 1;
            let again = trial(app, &plan, &best, "", &Value::Null, salt).await;
            bump();
            if Speeds::of(&again).is_some() {
                same.push(again);
            }
        }
        if same.len() > 1 && !tn.cancelled() {
            let mid = |f: fn(&Trial) -> Option<f64>| median(same.iter().filter_map(f).collect());
            let reference = Trial {
                decode_tok_s: mid(|t| t.decode_tok_s),
                code_tok_s: mid(|t| t.code_tok_s),
                prompt_tok_s: mid(|t| t.prompt_tok_s),
                score: Some(1.0),
                kept: true,
                exact: true,
                ..base.clone()
            };
            s0 = Speeds::of(&reference).unwrap_or(first);
            let scores: Vec<f64> = same
                .iter()
                .filter_map(|t| Speeds::of(t).and_then(|s| score(s, s0, plan.decode_weight)))
                .collect();
            let (low, high) = scores
                .iter()
                .fold((f64::MAX, f64::MIN), |(l, h), s| (l.min(*s), h.max(*s)));
            if scores.len() > 1 && low > 0.0 {
                let noise = (high / low - 1.0) * 100.0;
                limit = threshold(noise, plan.tests.min_gain_pct);
                tn.edit(|r| {
                    r.baseline = Some(reference.clone());
                    r.noise_pct = Some(noise);
                    r.threshold_pct = limit;
                });
            }
        }
        let mut best_score = 1.0;
        'dims: for d in &plan.dims {
            let cur = current(&plan.profile, &best, &d.key);
            // The best value of this setting, when one beats what is kept so far.
            let mut winner: Option<(usize, f64, Value)> = None;
            for v in d.values.iter().filter(|v| **v != cur) {
                // Leaving out a setting the profile gives engine-wide would not bring the default back.
                if v.is_null() && plan.profile.engine.contains_key(&d.key) {
                    continue;
                }
                if tn.cancelled() {
                    break 'dims;
                }
                salt += 1;
                let shown = if v.is_null() {
                    tr!("default", "défaut")
                } else {
                    v.to_string()
                };
                tn.edit(|r| {
                    r.step = tr!(
                        "{}: {} ({}/{})",
                        "{}: {} ({}/{})",
                        d.title,
                        shown,
                        r.starts + 1,
                        r.total
                    )
                });
                let mut t = trial(app, &plan, &with_value(&best, &d.key, v), &d.key, v, salt).await;
                bump();
                // Cut short by a cancel: not a result.
                if tn.cancelled() {
                    break 'dims;
                }
                t.title = d.title.clone();
                t.exact = d.exact;
                t.score = Speeds::of(&t).and_then(|s| score(s, s0, plan.decode_weight));
                t.over_best = t.score.map(|s| s / best_score);
                let mut at = 0;
                tn.edit(|r| {
                    r.trials.push(t.clone());
                    at = r.trials.len() - 1;
                });
                if let Some(s) = t.score
                    && s > best_score * (1.0 + limit / 100.0)
                    && winner.as_ref().is_none_or(|w| s > w.1)
                {
                    winner = Some((at, s, v.clone()));
                }
            }
            if let Some((at, s, v)) = winner {
                // One measure that beats what is kept can be luck: both are measured again, one right after the
                // other, and the value is kept only when the gain holds.
                let cand = with_value(&best, &d.key, &v);
                let shown = if v.is_null() {
                    tr!("default", "défaut")
                } else {
                    v.to_string()
                };
                tn.edit(|r| {
                    r.total += 2;
                    r.step = tr!(
                        "{}: checking {} — what is kept, once more…",
                        "{}: vérification de {} — ce qui est gardé, encore une fois…",
                        d.title,
                        shown
                    )
                });
                salt += 1;
                let kept_again = trial(app, &plan, &best, "", &Value::Null, salt).await;
                bump();
                if tn.cancelled() {
                    break 'dims;
                }
                tn.edit(|r| {
                    r.step = tr!(
                        "{}: checking {} — the value, once more…",
                        "{}: vérification de {} — la valeur, encore une fois…",
                        d.title,
                        shown
                    )
                });
                salt += 1;
                let value_again = trial(app, &plan, &cand, &d.key, &v, salt).await;
                bump();
                if tn.cancelled() {
                    break 'dims;
                }
                let pair = Speeds::of(&value_again)
                    .zip(Speeds::of(&kept_again))
                    .and_then(|(a, b)| score(a, b, plan.decode_weight));
                tn.edit(|r| r.trials[at].again = pair);
                if !pair.is_some_and(|p| p > 1.0 + limit / 100.0) {
                    continue;
                }
                let s = Speeds::of(&value_again)
                    .and_then(|a| score(a, s0, plan.decode_weight))
                    .unwrap_or(s);
                let was = cur.clone();
                best = cand;
                best_score = s;
                tn.edit(|r| {
                    r.trials[at].kept = true;
                    r.changes.insert(d.key.to_string(), v.clone());
                    r.before.entry(d.key.to_string()).or_insert(was.clone());
                    r.gain_pct = Some((s - 1.0) * 100.0);
                });
            }
        }
        if !tn.cancelled() {
            tn.edit(|r| r.gain_pct = Some((best_score - 1.0) * 100.0));
        }
        // The two ends measured again, one right after the other: the gains above were measured over a long time,
        // each on top of the last, and only this says what the whole is worth.
        if !tn.cancelled() && best != original {
            tn.edit(|r| {
                r.step = tr!(
                    "Checking: the profile as it is, once more…",
                    "Vérification: le profil tel qu'il est, encore une fois…"
                )
            });
            salt += 1;
            let before = trial(app, &plan, &original, "", &Value::Null, salt).await;
            bump();
            if !tn.cancelled() {
                tn.edit(|r| {
                    r.step = tr!(
                        "Checking: the suggested settings…",
                        "Vérification: les réglages suggérés…"
                    )
                });
                salt += 1;
                let after = trial(app, &plan, &best, "", &Value::Null, salt).await;
                bump();
                if !tn.cancelled() {
                    let gain = Speeds::of(&after)
                        .zip(Speeds::of(&before))
                        .and_then(|(a, b)| score(a, b, plan.decode_weight))
                        .map(|s| (s - 1.0) * 100.0);
                    tn.edit(|r| {
                        if gain.is_some() {
                            r.gain_pct = gain;
                        }
                        r.confirm = Some(Confirm {
                            before,
                            after,
                            gain_pct: gain,
                            confirmed: gain.is_some_and(|g| g > limit),
                        });
                    });
                }
            }
        }
    }
    tn.edit(|r| {
        r.step = tr!(
            "Restoring the previous profile…",
            "Remise en place du profil d'avant…"
        )
    });
    stop_and_wait(app).await;
    if let Some(p) = previous.and_then(|id| all.iter().find(|p| p.id == id)) {
        let _ = app.sup.start(app, p).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dimensions_follow_the_flag_table() {
        let t = FlagTable::parse(
            "ple-io.flag = {models = [\"qwen4exp\"]}\nspec.flag = {models = [\"qwen4exp\", \"gemma4\"]}\nkv.flag = {models = [\"qwen4exp\", \"gemma4\", \"mistral5\"]}\npool-workers.flag = {value = \"N\"}\n",
        );
        let q: Vec<String> = dims(&t, "qwen4exp", 32)
            .into_iter()
            .map(|d| d.key)
            .collect();
        assert_eq!(q, ["pool-workers", "ple-io", "spec", "kv"]);
        let g: Vec<String> = dims(&t, "gemma4", 32).into_iter().map(|d| d.key).collect();
        assert_eq!(g, ["pool-workers", "spec", "kv"]);
        let d = dims(&t, "qwen4exp", 32);
        assert_eq!(d[0].values, [Value::Null, json!(8), json!(16), json!(24)]);
        assert!(d.iter().all(|x| x.exact == (x.key != "kv")));
        // Two processors leave nothing to choose between.
        assert!(
            dims(&t, "qwen4exp", 2)
                .iter()
                .all(|x| x.key != "pool-workers")
        );
    }

    #[test]
    fn settings_added_by_hand() {
        let ok = Extra::checked(vec![Extra {
            key: " --kv-resident ".into(),
            values: vec![Value::Null, json!(32768), json!(32768), json!("auto")],
        }])
        .unwrap();
        assert_eq!(ok[0].key, "kv-resident");
        assert_eq!(ok[0].values, [Value::Null, json!(32768), json!("auto")]);
        let bad = |key: &str, values: Vec<Value>| {
            Extra::checked(vec![Extra {
                key: key.into(),
                values,
            }])
            .is_err()
        };
        assert!(bad("model", vec![json!("x")]));
        assert!(bad("Not A Flag", vec![json!(1)]));
        assert!(bad("spec", vec![]));
        assert!(bad("spec", vec![json!([1, 2])]));
        // Only for the engines that take it, and never twice with a built-in one.
        let t = FlagTable::parse(
            "kv-resident.flag = {models = [\"qwen4exp\"]}\nspec.flag = {models = [\"qwen4exp\", \"gemma4\"]}\n",
        );
        let list = vec![
            Extra {
                key: "kv-resident".into(),
                values: vec![json!(32768)],
            },
            Extra {
                key: "spec".into(),
                values: vec![json!(20)],
            },
        ];
        let built = dims(&t, "qwen4exp", 32);
        let q = extras(&t, "qwen4exp", &list, &built);
        assert_eq!(q.len(), 1);
        assert!(q[0].custom && q[0].key == "kv-resident");
        assert!(extras(&t, "gemma4", &list, &dims(&t, "gemma4", 32)).is_empty());
    }

    #[test]
    fn scores_and_settings() {
        let sp = |prose, code, prompt| Speeds {
            prose,
            code,
            prompt,
        };
        let base = sp(100.0, Some(200.0), 1000.0);
        assert_eq!(score(base, base, 0.7), Some(1.0));
        let s = score(sp(121.0, None, 1000.0), sp(100.0, None, 1000.0), 0.5).unwrap();
        assert!((s - 1.1).abs() < 1e-9, "{s}");
        // Prose and rewriting are half of the writing each: one faster, the other as much slower, is no gain.
        let s = score(sp(125.0, Some(160.0), 1000.0), base, 1.0).unwrap();
        assert!((s - 1.0).abs() < 1e-9, "{s}");
        // A speed missing on one side leaves the rewriting out.
        let s = score(sp(121.0, None, 1000.0), base, 0.5).unwrap();
        assert!((s - 1.1).abs() < 1e-9, "{s}");
        assert_eq!(score(sp(0.0, None, 1.0), sp(1.0, None, 1.0), 0.5), None);
        assert_eq!(threshold(0.4, 2.0), 2.0);
        assert_eq!(threshold(4.0, 2.0), 4.0);
        assert_eq!(threshold(40.0, 2.0), 15.0);
        assert_eq!(threshold(40.0, 18.0), 18.0);
        let t = Tests {
            write_prompt: "  ".into(),
            write_tokens: 9,
            min_gain_pct: f64::NAN,
            ..Tests::default()
        }
        .checked()
        .unwrap();
        assert_eq!(
            (t.write_prompt.as_str(), t.write_tokens, t.min_gain_pct),
            ("", 50, 2.0)
        );
        assert!(
            Tests {
                read_text: "x".repeat(TEXT_MAX + 1),
                ..Tests::default()
            }
            .checked()
            .is_err()
        );
        assert_eq!(module(14, 1), module(14, 1));
        assert_ne!(module(14, 1), module(14, 2));
        assert_eq!(module(14, 1).matches("def step_").count(), 14);
        assert_eq!(median(vec![3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(vec![4.0, 1.0]), Some(2.5));
        assert_eq!(median(Vec::new()), None);
        let mut m = Map::new();
        m.insert("kv".into(), json!("nvfp4"));
        let a = with_value(&m, "spec", &json!(8));
        assert_eq!(a.get("spec"), Some(&json!(8)));
        assert!(with_value(&a, "kv", &Value::Null).get("kv").is_none());
    }

    #[test]
    fn filler_is_long_and_varies() {
        let a = filler(500, 1);
        assert_eq!(a.split_whitespace().count(), 502);
        assert_ne!(a, filler(500, 2));
        assert_eq!(a, filler(500, 1));
    }
}
