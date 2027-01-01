// No console window when Windows starts it at logon; what it would print is in the page.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[macro_use]
mod i18n;
mod analyze;
mod api;
mod bench;
mod busy;
mod console;
mod flags;
mod guard;
mod jobs;
mod models;
mod procs;
mod search;
mod sources;
mod suggest;
mod supervisor;
mod sys;
mod tune;

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    /// Address the control UI listens on.
    pub listen: String,
    /// Bearer token required by every /api route.
    pub token: String,
    /// The API key Basalt asks of its clients when a profile is reachable on the network. Kept apart from the token, so
    /// a program that only talks to the model cannot drive this application; absent in an older file, where the token is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Lets the benchmark run the code the model writes. Only set here, in the file: never from the page.
    #[serde(default)]
    pub allow_code_tests: bool,
    /// Lets a conversion take free arguments for Basalt's converter. Only set here, in the file: never from the page.
    #[serde(default)]
    pub allow_converter_args: bool,
    /// The Hugging Face author whose packs are listed first, and the GitHub repository whose releases are watched.
    #[serde(default = "default_pack_author")]
    pub pack_author: String,
    #[serde(default = "default_release_repo")]
    pub release_repo: String,
    /// Extracted Basalt-RTX40 release (holds bin/, serve/, tools/).
    pub basalt_dir: PathBuf,
    /// Where .basalt packs are downloaded and converted.
    pub store_dir: PathBuf,
    pub basalt_port: u16,
    /// Port where Basalt's own console is relayed for the control page (0: off).
    #[serde(default = "default_console_port")]
    pub console_port: u16,
    #[serde(default)]
    pub hf_token: Option<String>,
    /// The profile to start when this program starts, by id or by name. Only set here, in the file: without it nothing
    /// starts by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autostart_profile: Option<String>,
    /// Language of the application: "en" or "fr". Changed from the page, which writes it back here.
    #[serde(default = "default_language")]
    pub language: String,
}

fn default_pack_author() -> String {
    "FahadAlAlawi".into()
}

fn default_release_repo() -> String {
    "FahadAlAlawi/Basalt-RTX40".into()
}

fn default_language() -> String {
    "en".into()
}

/// Keeps the chosen language in config.json, leaving the rest of the file as it is.
pub fn save_language(data_dir: &Path, code: &str) -> std::io::Result<()> {
    let path = data_dir.join("config.json");
    let mut v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path)?).map_err(std::io::Error::other)?;
    v["language"] = serde_json::Value::String(code.to_string());
    write_private(
        &path,
        &serde_json::to_string_pretty(&v).map_err(std::io::Error::other)?,
    )
}

/// Keeps the profile to start with this program in config.json (none removes the key), leaving the rest as it is.
pub fn save_autostart(data_dir: &Path, profile: Option<&str>) -> std::io::Result<()> {
    let path = data_dir.join("config.json");
    let mut v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path)?).map_err(std::io::Error::other)?;
    let Some(o) = v.as_object_mut() else {
        return Err(std::io::Error::other("config.json is not an object"));
    };
    match profile {
        Some(p) => o.insert(
            "autostart_profile".into(),
            serde_json::Value::String(p.to_string()),
        ),
        None => o.remove("autostart_profile"),
    };
    write_private(
        &path,
        &serde_json::to_string_pretty(&v).map_err(std::io::Error::other)?,
    )
}

/// Writes a file only its owner can read (the token is in it), through a temporary file so a crash never leaves half of it.
/// On Windows the file takes the rights of its folder, which is inside the user's profile.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    write_owner_only(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// The same without the temporary file, for a file another program may have open.
fn write_owner_only(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut f = o.open(path)?;
    // A file that was already there keeps its old rights unless they are set again.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    f.write_all(text.as_bytes())
}

fn default_console_port() -> u16 {
    8788
}

pub struct App {
    pub cfg: Config,
    pub data_dir: PathBuf,
    pub http: reqwest::Client,
    pub sup: supervisor::Supervisor,
    pub jobs: jobs::Jobs,
    pub downloads: models::Downloads,
    pub sources: sources::Sources,
    pub console: console::Sessions,
    pub bench: bench::Bench,
    pub tune: tune::Tune,
    /// The profile started with this program (id or name): config.json's at first, then what the page chose.
    pub autostart: std::sync::Mutex<Option<String>>,
    pub busy: busy::Busy,
    pub sys: sys::SysCache,
    pub profiles_lock: tokio::sync::Mutex<()>,
}
pub type St = Arc<App>;

impl App {
    pub fn basalt_exe(&self) -> PathBuf {
        self.cfg.basalt_dir.join("bin").join(if cfg!(windows) {
            "basalt.exe"
        } else {
            "basalt"
        })
    }
    pub fn autostart_profile(&self) -> Option<String> {
        self.autostart
            .lock()
            .unwrap()
            .as_deref()
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .map(str::to_string)
    }
    /// The key Basalt asks of its clients: its own, or the token in a config.json that has none.
    pub fn basalt_key(&self) -> &str {
        self.cfg
            .api_key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
            .unwrap_or(&self.cfg.token)
    }
    pub fn api_key_file(&self) -> PathBuf {
        self.data_dir.join("basalt-api-key")
    }
    pub fn basalt_url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.cfg.basalt_port, path)
    }
}

fn home() -> PathBuf {
    PathBuf::from(
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .unwrap_or_else(|| ".".into()),
    )
}

fn new_token() -> String {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).expect("no system randomness");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn load_config(data_dir: &Path) -> std::io::Result<Config> {
    let path = data_dir.join("config.json");
    if let Ok(text) = std::fs::read_to_string(&path) {
        return serde_json::from_str(&text)
            .map_err(|e| std::io::Error::other(format!("{}: {e}", path.display())));
    }
    let h = home();
    let cfg = Config {
        // This machine only: reaching the page from another one is a choice to make in the file ("0.0.0.0:8787").
        listen: "127.0.0.1:8787".into(),
        token: new_token(),
        api_key: Some(new_token()),
        allow_code_tests: false,
        allow_converter_args: false,
        pack_author: default_pack_author(),
        release_repo: default_release_repo(),
        basalt_dir: h.join("opt").join("basalt-rtx40"),
        store_dir: h.join("models").join("basalt"),
        basalt_port: 8080,
        console_port: default_console_port(),
        hf_token: None,
        autostart_profile: None,
        language: default_language(),
    };
    write_private(
        &path,
        &serde_json::to_string_pretty(&cfg).map_err(std::io::Error::other)?,
    )?;
    println!(
        "first run: wrote {} (the access token is in it)",
        path.display()
    );
    Ok(cfg)
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let mut data_dir = std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("basalt-control"))
        .unwrap_or_else(|| home().join(".basalt-control"));
    while let Some(a) = args.next() {
        match a.as_str() {
            "--data-dir" => match args.next() {
                Some(d) => data_dir = PathBuf::from(d),
                None => {
                    eprintln!("--data-dir needs a path; usage: basalt-control [--data-dir DIR]");
                    std::process::exit(2);
                }
            },
            "--version" => {
                println!("basalt-control {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            other => {
                eprintln!("unknown argument {other}; usage: basalt-control [--data-dir DIR]");
                std::process::exit(2);
            }
        }
    }
    std::fs::create_dir_all(&data_dir)?;
    // The folder holds the token, the API key and the profiles: for its owner only.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&data_dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let cfg = load_config(&data_dir)?;
    // A config.json written by an earlier version, or by hand, may be readable by others.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            data_dir.join("config.json"),
            std::fs::Permissions::from_mode(0o600),
        )?;
    }
    i18n::set(&cfg.language);
    std::fs::create_dir_all(&cfg.store_dir)?;
    // Basalt reads its API key from this file, so the key never shows in the process list.
    let key = cfg
        .api_key
        .as_deref()
        .filter(|k| !k.trim().is_empty())
        .unwrap_or(&cfg.token);
    write_owner_only(&data_dir.join("basalt-api-key"), key)?;

    let autostart = cfg.autostart_profile.clone();
    let http = reqwest::Client::builder()
        .user_agent("basalt-control")
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(std::io::Error::other)?;
    let listen = cfg.listen.clone();
    let app: St = Arc::new(App {
        cfg,
        data_dir,
        http,
        sup: supervisor::Supervisor::new(),
        jobs: jobs::Jobs::default(),
        downloads: models::Downloads::default(),
        sources: sources::Sources::default(),
        console: console::Sessions::default(),
        bench: bench::Bench::default(),
        tune: tune::Tune::default(),
        autostart: std::sync::Mutex::new(autostart),
        busy: busy::Busy::default(),
        sys: sys::SysCache::default(),
        profiles_lock: tokio::sync::Mutex::new(()),
    });
    if app.cfg.console_port != 0 {
        // The relayed console answers on the same address, on its own port.
        let at = format!(
            "{}:{}",
            listen.rsplit_once(':').map_or("127.0.0.1", |(h, _)| h),
            app.cfg.console_port
        );
        match tokio::net::TcpListener::bind(&at).await {
            Ok(l) => {
                println!("basalt console relayed on http://{at}");
                let relay = console::router(app.clone());
                tokio::spawn(async move {
                    let _ = axum::serve(l, relay).await;
                });
            }
            Err(e) => eprintln!("console relay not started on {at}: {e}"),
        }
    }
    let listener = tokio::net::TcpListener::bind(&listen).await?;
    println!("basalt-control listening on http://{listen}");
    // The state left at the last stop first; then the profile to start by itself, if the file names one.
    let early = app.clone();
    tokio::spawn(async move {
        early.busy.restore(&early).await;
        busy::autostart(&early).await;
    });
    let stop_app = app.clone();
    axum::serve(listener, api::router(app))
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            // Do not leave an engine holding the GPU behind us.
            let _ = stop_app.sup.stop(&stop_app).await;
        })
        .await
}
