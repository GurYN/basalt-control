//! What the machine says: GPU, RAM, disk, and the things Basalt needs installed.

use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::process::Command;

#[derive(Serialize, Clone, Default)]
pub struct Gpu {
    pub name: String,
    pub mem_total_mib: u64,
    pub mem_used_mib: u64,
    pub util_pct: u64,
    pub temp_c: u64,
    pub power_w: f64,
}

#[derive(Serialize, Clone, Default)]
pub struct Live {
    pub gpus: Vec<Gpu>,
    /// Names of the programs computing on the GPU now (another engine shows here).
    pub gpu_apps: Vec<String>,
    pub ram_total_mib: u64,
    pub ram_used_mib: u64,
}

#[derive(Default)]
pub struct SysCache {
    live: Mutex<Option<(Instant, Live)>>,
    release: Mutex<Option<(Instant, Option<String>)>>,
    version: Mutex<Option<String>>,
}

fn quiet(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut c = Command::new(program);
    c.stdin(std::process::Stdio::null());
    #[cfg(windows)]
    c.creation_flags(0x0800_0000);
    c
}

async fn output(mut c: Command, limit: Duration) -> Option<String> {
    let out = tokio::time::timeout(limit, c.output()).await.ok()?.ok()?;
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    Some(s)
}

/// The VRAM held by each process, by pid, as far as the driver tells; empty without nvidia-smi.
pub async fn process_vram() -> std::collections::HashMap<u32, u64> {
    let mut q = quiet("nvidia-smi");
    q.args([
        "--query-compute-apps=pid,used_memory",
        "--format=csv,noheader,nounits",
    ]);
    output(q, Duration::from_secs(10))
        .await
        .map(|s| crate::procs::parse_vram(&s))
        .unwrap_or_default()
}

async fn read_live() -> Live {
    let mut live = Live::default();
    let mut q = quiet("nvidia-smi");
    q.args([
        "--query-gpu=name,memory.total,memory.used,utilization.gpu,temperature.gpu,power.draw",
        "--format=csv,noheader,nounits",
    ]);
    if let Some(text) = output(q, Duration::from_secs(5)).await {
        for line in text.lines() {
            let f: Vec<&str> = line.split(',').map(str::trim).collect();
            if f.len() >= 6 {
                live.gpus.push(Gpu {
                    name: f[0].into(),
                    mem_total_mib: f[1].parse().unwrap_or(0),
                    mem_used_mib: f[2].parse().unwrap_or(0),
                    util_pct: f[3].parse().unwrap_or(0),
                    temp_c: f[4].parse().unwrap_or(0),
                    power_w: f[5].parse().unwrap_or(0.0),
                });
            }
        }
    }
    let mut q = quiet("nvidia-smi");
    q.args(["--query-compute-apps=process_name", "--format=csv,noheader"]);
    if let Some(text) = output(q, Duration::from_secs(5)).await {
        for line in text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.contains("No running"))
        {
            let name = line.rsplit(['\\', '/']).next().unwrap_or(line).to_string();
            if !live.gpu_apps.contains(&name) {
                live.gpu_apps.push(name);
            }
        }
    }
    if let Ok(mut s) = sysinfo::System::new() {
        s.refresh_memory();
        live.ram_total_mib = s.total_memory() / 1_048_576;
        live.ram_used_mib = s.used_memory() / 1_048_576;
    }
    live
}

impl SysCache {
    /// GPU and RAM figures, read at most every 1.5 s however many pages ask.
    pub async fn live(&self) -> Live {
        if let Some((at, l)) = self.live.lock().unwrap().as_ref()
            && at.elapsed() < Duration::from_millis(1500)
        {
            return l.clone();
        }
        let l = read_live().await;
        *self.live.lock().unwrap() = Some((Instant::now(), l.clone()));
        l
    }

    pub async fn basalt_version(&self, exe: &Path) -> Option<String> {
        if let Some(v) = self.version.lock().unwrap().clone() {
            return Some(v);
        }
        let mut c = quiet(exe);
        c.arg("--version");
        let v = output(c, Duration::from_secs(10))
            .await?
            .lines()
            .next()?
            .trim()
            .to_string();
        if v.is_empty() {
            return None;
        }
        *self.version.lock().unwrap() = Some(v.clone());
        Some(v)
    }

    /// The newest release tag on GitHub, asked at most once an hour.
    pub async fn latest_release(&self, http: &reqwest::Client, repo: &str) -> Option<String> {
        if let Some((at, tag)) = self.release.lock().unwrap().as_ref()
            && at.elapsed() < Duration::from_secs(3600)
        {
            return tag.clone();
        }
        let tag = async {
            let r = http
                .get(format!(
                    "https://api.github.com/repos/{repo}/releases/latest"
                ))
                .timeout(Duration::from_secs(10))
                .send()
                .await
                .ok()?;
            let v: serde_json::Value = r.json().await.ok()?;
            v.get("tag_name")?.as_str().map(str::to_string)
        }
        .await;
        *self.release.lock().unwrap() = Some((Instant::now(), tag.clone()));
        tag
    }
}

/// The first directory of PATH (or of the extra ones) holding one of these file names.
pub fn find_file(names: &[&str], extra: &[PathBuf]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    extra
        .iter()
        .cloned()
        .chain(std::env::split_paths(&path))
        .find_map(|dir| names.iter().map(|n| dir.join(n)).find(|p| p.is_file()))
}

pub fn uv_exe() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    let mut extra: Vec<PathBuf> = home
        .iter()
        .flat_map(|h| [h.join(".local").join("bin"), h.join(".cargo").join("bin")])
        .collect();
    // Where winget links what it installs; a process started before the install has an older PATH.
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        extra.push(
            PathBuf::from(local)
                .join("Microsoft")
                .join("WinGet")
                .join("Links"),
        );
    }
    find_file(&["uv.exe", "uv"], &extra)
}

/// Free bytes on the volume holding this path.
pub fn free_bytes(path: &Path) -> Option<u64> {
    let path = std::fs::canonicalize(path).ok()?;
    let disks = sysinfo::Disks::new_with_refreshed_list().ok()?;
    disks
        .iter()
        .filter(|d| {
            path.starts_with(d.mount_point()) || strip_unc(&path).starts_with(d.mount_point())
        })
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| d.available_space())
}

/// Windows canonical paths start with \\?\, which no mount point does.
pub fn strip_unc(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s).to_string())
}

#[derive(Serialize)]
pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

pub fn prerequisites(basalt_dir: &Path, exe: &Path) -> Vec<Check> {
    let found = |p: Option<PathBuf>, missing: &str| match p {
        Some(p) => (true, p.display().to_string()),
        None => (false, missing.to_string()),
    };
    let bin = basalt_dir.join("bin");
    let uv_missing = if cfg!(windows) {
        crate::i18n::pick(
            "uv not found (winget install astral-sh.uv)",
            "uv introuvable (winget install astral-sh.uv)",
        )
    } else {
        crate::i18n::pick(
            "uv not found (see docs.astral.sh/uv for the install command)",
            "uv introuvable (voir docs.astral.sh/uv pour la commande d'installation)",
        )
    };
    let (uv_ok, uv) = found(uv_exe(), uv_missing);
    // Besides Basalt's bin and the PATH: where the CUDA libraries usually are on Linux.
    let mut lib_dirs = vec![bin.clone()];
    if !cfg!(windows) {
        lib_dirs.extend(
            std::env::var_os("LD_LIBRARY_PATH")
                .iter()
                .flat_map(std::env::split_paths),
        );
        lib_dirs.extend(
            [
                "/usr/local/cuda/lib64",
                "/usr/lib/x86_64-linux-gnu",
                "/usr/lib/aarch64-linux-gnu",
                "/usr/lib64",
                "/opt/cuda/lib64",
            ]
            .map(PathBuf::from),
        );
    }
    let cb_missing = if cfg!(windows) {
        crate::i18n::pick(
            "cublas64_13.dll not found: copy cublas64_13.dll and cublasLt64_13.dll into bin\\ or install the CUDA Toolkit 13",
            "cublas64_13.dll introuvable: copier cublas64_13.dll et cublasLt64_13.dll dans bin\\ ou installer le CUDA Toolkit 13",
        )
    } else {
        crate::i18n::pick(
            "libcublas.so.13 not found in the usual folders or LD_LIBRARY_PATH: install the CUDA Toolkit 13 (it may still be somewhere this check does not look)",
            "libcublas.so.13 introuvable dans les dossiers habituels ni dans LD_LIBRARY_PATH: installer le CUDA Toolkit 13 (il peut aussi se trouver là où ce contrôle ne regarde pas)",
        )
    };
    let (cb_ok, cb) = found(
        find_file(&["cublas64_13.dll", "libcublas.so.13"], &lib_dirs),
        cb_missing,
    );
    let venv = basalt_dir.join(".venv");
    vec![
        Check {
            name: crate::i18n::pick("Basalt engine", "Moteur Basalt"),
            ok: exe.is_file(),
            detail: exe.display().to_string(),
        },
        Check {
            name: "uv",
            ok: uv_ok,
            detail: uv,
        },
        Check {
            name: crate::i18n::pick("Python environment (.venv)", "Environnement Python (.venv)"),
            ok: venv.is_dir(),
            detail: if venv.is_dir() {
                venv.display().to_string()
            } else {
                tr!("missing: run \"uv sync\"", "absent: lancer « uv sync »")
            },
        },
        Check {
            name: "cuBLAS 13",
            ok: cb_ok,
            detail: cb,
        },
    ]
}
