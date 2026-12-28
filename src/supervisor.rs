//! Starts and stops the Basalt server, and keeps what it prints.

use crate::App;
use crate::jobs::{Log, spawn_logged};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::process::Command;

#[derive(Serialize, Deserialize, Clone)]
pub struct ModelEntry {
    /// Path of the .basalt pack.
    pub model: String,
    #[serde(default)]
    pub alias: String,
    /// Engine flags and model settings, keyed as in Basalt's config file (flag names without dashes in front).
    #[serde(default)]
    pub settings: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Profile {
    pub id: String,
    pub name: String,
    /// Serve Basalt on the network, behind its API key.
    #[serde(default)]
    pub expose: bool,
    pub models: Vec<ModelEntry>,
    #[serde(default)]
    pub engine: Map<String, Value>,
    #[serde(default)]
    pub server: Map<String, Value>,
    /// Logical CPUs the server and its engine may run on, as "0-7,16"; empty for all (taskset's equivalent).
    #[serde(default)]
    pub cpu_affinity: String,
}

/// The config file Basalt is started with for this profile.
pub fn build_config(app: &App, p: &Profile) -> Value {
    let models: Vec<Value> = p
        .models
        .iter()
        .map(|m| {
            let mut o = m.settings.clone();
            o.insert("model".into(), json!(m.model));
            if !m.alias.trim().is_empty() {
                o.insert("alias".into(), json!(m.alias.trim()));
            }
            Value::Object(o)
        })
        .collect();
    let mut server = p.server.clone();
    server.insert("port".into(), json!(app.cfg.basalt_port));
    server.insert(
        "host".into(),
        json!(if p.expose { "0.0.0.0" } else { "127.0.0.1" }),
    );
    if p.expose && !server.contains_key("allowed-host") {
        server.insert("allowed-host".into(), json!(["*"]));
    }
    server.entry("log-colors").or_insert(json!("off"));
    let mut cfg = Map::new();
    cfg.insert("version".into(), json!(2));
    cfg.insert("models".into(), Value::Array(models));
    if !p.engine.is_empty() {
        cfg.insert("engine".into(), Value::Object(p.engine.clone()));
    }
    cfg.insert("server".into(), Value::Object(server));
    Value::Object(cfg)
}

/// "0-7,16" as a bit mask of logical CPUs; None when empty, an error when malformed.
pub fn affinity_mask(spec: &str) -> Result<Option<u64>, String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Ok(None);
    }
    let mut mask = 0u64;
    for part in spec.split(',') {
        let (a, b) = part
            .trim()
            .split_once('-')
            .unwrap_or((part.trim(), part.trim()));
        let parse = |s: &str| {
            s.trim()
                .parse::<u32>()
                .ok()
                .filter(|n| *n < 64)
                .ok_or_else(|| {
                    tr!(
                        "CPU affinity: \"{part}\" is not a CPU number between 0 and 63",
                        "affinité CPU: « {part} » n'est pas un numéro de CPU entre 0 et 63"
                    )
                })
        };
        let (a, b) = (parse(a)?, parse(b)?);
        if a > b {
            return Err(tr!(
                "CPU affinity: range \"{part}\" is reversed",
                "affinité CPU: plage « {part} » inversée"
            ));
        }
        for n in a..=b {
            mask |= 1u64 << n;
        }
    }
    Ok(Some(mask))
}

#[cfg(windows)]
mod affinity {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessAffinityMask, SetProcessAffinityMask,
    };
    /// A child inherits its parent's affinity: narrow ours for the spawn, then put it back.
    pub fn with<T>(mask: u64, spawn: impl FnOnce() -> T) -> Result<T, String> {
        unsafe {
            let me = GetCurrentProcess();
            let (mut mine, mut system) = (0usize, 0usize);
            if GetProcessAffinityMask(me, &mut mine, &mut system) == 0 {
                return Err(tr!(
                    "CPU affinity: cannot read the mask",
                    "affinité CPU: lecture du masque impossible"
                ));
            }
            let wanted = mask as usize & system;
            if wanted == 0 || SetProcessAffinityMask(me, wanted) == 0 {
                return Err(tr!(
                    "CPU affinity: none of these CPUs exists on this machine",
                    "affinité CPU: aucun de ces CPU n'existe sur cette machine"
                ));
            }
            let out = spawn();
            SetProcessAffinityMask(me, mine);
            Ok(out)
        }
    }
}
#[cfg(not(windows))]
mod affinity {
    pub fn with<T>(_mask: u64, spawn: impl FnOnce() -> T) -> Result<T, String> {
        Ok(spawn()) // Linux sets it with taskset on the command itself (see start); nothing elsewhere
    }
}

#[derive(Serialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Stopped,
    Running,
    Stopping,
}

#[derive(Serialize, Clone)]
pub struct SupState {
    pub phase: Phase,
    pub pid: Option<u32>,
    pub profile: Option<String>,
    pub profile_id: Option<String>,
    /// Seconds since the epoch at which it was started.
    pub started: Option<u64>,
    pub last_exit: Option<String>,
    pub uses_key: bool,
}

pub struct Supervisor {
    state: std::sync::Arc<Mutex<SupState>>,
    pub log: Log,
    starting: tokio::sync::Mutex<()>,
}

/// The last refusal for want of VRAM: (profile id, context, MiB needed). Two refusals of one profile give the slope.
static LAST_REFUSAL: Mutex<Option<(String, f64, f64)>> = Mutex::new(None);

/// Basalt's refusal "--max-context N needs X MiB, Y MiB available", put in plain words with a context to try. Part of
/// the need does not shrink with the context, and one refusal does not say how much: the first figure is a guess, and
/// a second refusal of the same profile gives the exact one.
fn refusal_hint(lines: &[String], earlier: Option<(f64, f64)>) -> Option<(String, f64, f64)> {
    let line = lines
        .iter()
        .rev()
        .find(|l| l.contains(" needs ") && l.contains("MiB available"))?;
    let number_after = |mark: &str| -> Option<f64> {
        let rest = &line[line.find(mark)? + mark.len()..];
        rest.split_whitespace()
            .next()?
            .trim_matches(|c: char| !c.is_ascii_digit())
            .parse()
            .ok()
    };
    let (ctx, need) = (number_after("--max-context ")?, number_after(" needs ")?);
    let have: f64 = line[..line.find(" MiB available")?]
        .rsplit(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()?;
    // MiB per token, from two refusals at different contexts; else as if all but Basalt's own reserve shrank.
    let measured = earlier
        .filter(|(c, n)| (*c - ctx).abs() >= 1024.0 && (n - need) / (c - ctx) > 0.0)
        .map(|(c, n)| (n - need) / (c - ctx));
    let reserve = number_after("MiB (").unwrap_or(0.0).min(need * 0.9);
    let per_token = measured.unwrap_or((need - reserve) / ctx);
    // 48 MiB of margin: what other programs hold on the card moves between two starts.
    let fits = (((ctx - (need - have + 48.0) / per_token).max(4096.0)) as u64 / 4096) * 4096;
    let advice = if measured.is_some() {
        tr!(
            "a context of {fits} should fit (worked out from this refusal and the one before)",
            "un contexte de {fits} devrait tenir (calculé à partir de ce refus et du précédent)"
        )
    } else {
        tr!(
            "try a context of about {fits}; if that is refused too, the next message gives the exact figure",
            "essayer un contexte d'environ {fits}; s'il est refusé aussi, le message suivant donnera le chiffre exact"
        )
    };
    let text = tr!(
        "the {ctx:.0}-token context needs {need:.0} MiB of VRAM and {have:.0} remain after the model ({:.0} MiB short). Options: lower \"vram-reserve-mib\" if the profile sets one, or lower the context: {advice}",
        "le contexte de {ctx:.0} tokens demande {need:.0} Mio de VRAM et il en reste {have:.0} après le modèle (il manque {:.0} Mio). Pistes: baisser « vram-reserve-mib » si le profil en fixe une, ou baisser le contexte: {advice}",
        need - have
    );
    Some((text, ctx, need))
}

fn exit_text(code: Option<i32>) -> String {
    match code {
        Some(0) => tr!("normal stop", "arrêt normal"),
        Some(78) => tr!(
            "code 78: start refused because of its settings (KV floor, context or slots that do not fit) — see the log",
            "code 78: démarrage refusé pour ses réglages (plancher KV, contexte ou slots qui ne tiennent pas) — voir le journal"
        ),
        Some(c) => tr!("code {c} — see the log", "code {c} — voir le journal"),
        None => tr!("ended by a signal", "terminé par un signal"),
    }
}

impl Supervisor {
    pub fn new() -> Self {
        Supervisor {
            state: std::sync::Arc::new(Mutex::new(SupState {
                phase: Phase::Stopped,
                pid: None,
                profile: None,
                profile_id: None,
                started: None,
                last_exit: None,
                uses_key: false,
            })),
            log: Log::default(),
            starting: tokio::sync::Mutex::new(()),
        }
    }

    pub fn state(&self) -> SupState {
        self.state.lock().unwrap().clone()
    }

    /// Whether some Basalt answers on the port, ours or not.
    pub async fn answers(app: &App) -> bool {
        app.http
            .get(app.basalt_url("/health"))
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .is_ok()
    }

    pub async fn start(&self, app: &App, p: &Profile) -> Result<(), String> {
        let _one = self.starting.lock().await;
        if app.busy.is() {
            return Err(tr!(
                "the PC is marked busy: end that first (Dashboard)",
                "le PC est marqué occupé: lever cet état d'abord (Tableau de bord)"
            ));
        }
        if self.state().phase != Phase::Stopped {
            return Err(tr!(
                "Basalt is already running: stop it first",
                "Basalt tourne déjà: l'arrêter d'abord"
            ));
        }
        if Self::answers(app).await {
            return Err(tr!(
                "a server already answers on port {}: stop it first",
                "un serveur répond déjà sur le port {}: l'arrêter d'abord",
                app.cfg.basalt_port
            ));
        }
        if p.models.is_empty() {
            return Err(tr!(
                "the profile has no model",
                "le profil n'a aucun modèle"
            ));
        }
        let exe = app.basalt_exe();
        if !exe.is_file() {
            return Err(tr!("{} not found", "{} introuvable", exe.display()));
        }
        let mask = affinity_mask(&p.cpu_affinity)?;
        if let Some(why) = crate::guard::refusal(app, p) {
            return Err(why);
        }
        let cfg_path = app.data_dir.join("basalt_config.json");
        let text =
            serde_json::to_string_pretty(&build_config(app, p)).map_err(|e| e.to_string())?;
        std::fs::write(&cfg_path, text).map_err(|e| format!("{}: {e}", cfg_path.display()))?;

        // Linux: taskset (util-linux) starts the engine on the chosen CPUs and becomes it, so the process id is the engine's.
        #[cfg(target_os = "linux")]
        let mut cmd = match mask {
            Some(m) => {
                let mut c = Command::new("taskset");
                c.arg(format!("{m:#x}")).arg(&exe);
                c
            }
            None => Command::new(&exe),
        };
        #[cfg(not(target_os = "linux"))]
        let mut cmd = Command::new(&exe);
        cmd.current_dir(&app.cfg.basalt_dir)
            .arg("serve")
            .arg("--config")
            .arg(&cfg_path);
        if p.expose {
            cmd.arg("--api-key-file").arg(app.api_key_file());
        }
        cmd.env("NO_COLOR", "1")
            .env("PYTHONUNBUFFERED", "1")
            .env("PYTHONIOENCODING", "utf-8");
        let log = self.log.clone();
        log.lock().unwrap().push(tr!(
            "=== starting profile \"{}\" ===",
            "=== démarrage du profil « {} » ===",
            p.name
        ));
        let spawned = match mask {
            Some(m) => affinity::with(m, || spawn_logged(cmd, &log))?,
            None => spawn_logged(cmd, &log),
        };
        let mut child =
            spawned.map_err(|e| tr!("could not start: {e}", "lancement impossible: {e}"))?;
        {
            let mut s = self.state.lock().unwrap();
            s.phase = Phase::Running;
            s.pid = child.id();
            s.profile = Some(p.name.clone());
            s.profile_id = Some(p.id.clone());
            s.started = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs());
            s.last_exit = None;
            s.uses_key = p.expose;
        }
        let state = self.state.clone();
        let profile_id = p.id.clone();
        tokio::spawn(async move {
            let mut text = match child.wait().await {
                Ok(st) => exit_text(st.code()),
                Err(e) => tr!("could not wait: {e}", "attente impossible: {e}"),
            };
            // The output readers may hold the last lines a moment after the exit.
            tokio::time::sleep(Duration::from_millis(300)).await;
            let tail = log.lock().unwrap().tail(40);
            let since_start = tail
                .rsplit(|l| l.starts_with("=== starting profile") || l.starts_with("=== démarrage"))
                .next()
                .unwrap_or(&tail);
            let earlier = LAST_REFUSAL
                .lock()
                .unwrap()
                .clone()
                .filter(|(id, _, _)| *id == profile_id)
                .map(|(_, c, n)| (c, n));
            if let Some((hint, ctx, need)) = refusal_hint(since_start, earlier) {
                text = tr!("start refused: {hint}", "démarrage refusé: {hint}");
                *LAST_REFUSAL.lock().unwrap() = Some((profile_id, ctx, need));
            }
            log.lock().unwrap().push(tr!(
                "=== Basalt stopped: {text} ===",
                "=== Basalt s'est arrêté: {text} ==="
            ));
            let mut s = state.lock().unwrap();
            s.phase = Phase::Stopped;
            s.pid = None;
            s.started = None;
            s.last_exit = Some(text);
        });
        Ok(())
    }

    async fn ask_shutdown(app: &App) -> bool {
        let r = app
            .http
            .post(app.basalt_url("/shutdown"))
            .bearer_auth(app.basalt_key())
            .header("content-type", "application/json")
            .body("{}")
            .timeout(Duration::from_secs(5))
            .send()
            .await;
        matches!(r, Ok(resp) if resp.status().is_success())
    }

    /// Asks for the graceful stop, then ends the process tree if it has not gone within 30 s.
    pub async fn stop(&self, app: &App) -> Result<&'static str, String> {
        let pid = {
            let mut s = self.state.lock().unwrap();
            if s.phase == Phase::Stopped {
                None
            } else {
                s.phase = Phase::Stopping;
                s.pid
            }
        };
        let Some(pid) = pid else {
            // Not ours (started by hand, or before this program restarted): it still takes the request.
            return if Self::ask_shutdown(app).await {
                Ok(crate::i18n::pick(
                    "stop requested from the unsupervised server",
                    "arrêt demandé au serveur non supervisé",
                ))
            } else {
                Ok(crate::i18n::pick("already stopped", "déjà arrêté"))
            };
        };
        self.log
            .lock()
            .unwrap()
            .push(tr!("=== stop requested ===", "=== arrêt demandé ==="));
        let asked = Self::ask_shutdown(app).await;
        let rounds = if asked { 60 } else { 6 };
        for _ in 0..rounds {
            if self.state().phase == Phase::Stopped {
                return Ok(crate::i18n::pick("stopped", "arrêté"));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        self.log.lock().unwrap().push(tr!(
            "=== no stop in time: killing the process and its children ===",
            "=== pas d'arrêt à temps: fin forcée du processus et de ses enfants ==="
        ));
        kill_tree(pid).await;
        for _ in 0..20 {
            if self.state().phase == Phase::Stopped {
                return Ok(crate::i18n::pick("stopped (forced)", "arrêté (forcé)"));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Err(tr!(
            "the process does not stop",
            "le processus ne s'arrête pas"
        ))
    }
}

async fn kill_tree(pid: u32) {
    #[cfg(windows)]
    let mut c = {
        let mut c = Command::new("taskkill");
        c.args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(0x0800_0000);
        c
    };
    #[cfg(not(windows))]
    let mut c = {
        // The engine's direct children first, then the engine: the nearest to taskkill /T without a process group.
        let mut c = Command::new("sh");
        c.args(["-c", &format!("pkill -9 -P {pid}; kill -9 {pid}")]);
        c
    };
    let _ = c.stdin(std::process::Stdio::null()).output().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_the_context_refusal() {
        // The two refusals met with Gemma 4 12B on a 16 GB card: 96 MiB per 16,384 tokens, so about 92,000 fit.
        let first = vec!["[server] error: m did not load: --max-context 131072 needs 3147 MiB (1024 MiB of it VRAM reserve), 2921 MiB available; lower --max-context".to_string()];
        let (h, ctx, need) = refusal_hint(&first, None).unwrap();
        assert!(
            (h.contains("226 MiB short") || h.contains("manque 226")) && h.contains("2921"),
            "{h}"
        );
        assert_eq!((ctx, need), (131072.0, 3147.0));
        let second = vec!["[server] error: m did not load: --max-context 114688 needs 3051 MiB (1024 MiB of it VRAM reserve), 2921 MiB available; lower --max-context".to_string()];
        let (h, _, _) = refusal_hint(&second, Some((ctx, need))).unwrap();
        assert!(h.contains(" 81920 "), "{h}");
        assert!(refusal_hint(&["[server] stopped".to_string()], None).is_none());
    }
    #[test]
    fn affinity() {
        assert_eq!(affinity_mask("0-3,8").unwrap(), Some(0b1_0000_1111));
        assert_eq!(affinity_mask(" ").unwrap(), None);
        assert!(affinity_mask("3-1").is_err() && affinity_mask("64").is_err());
    }
}
