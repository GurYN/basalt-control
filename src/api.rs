//! The HTTP surface: one page, and a JSON API behind the bearer token.

use crate::supervisor::{Phase, Profile, Supervisor, build_config};
use crate::{St, models, sys};
use axum::body::Bytes;
use axum::extract::{Path as UrlPath, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{any, delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;

pub struct ApiErr(StatusCode, String);
type R<T> = Result<T, ApiErr>;

impl IntoResponse for ApiErr {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}
fn bad(msg: impl Into<String>) -> ApiErr {
    ApiErr(StatusCode::BAD_REQUEST, msg.into())
}
fn conflict(msg: impl Into<String>) -> ApiErr {
    ApiErr(StatusCode::CONFLICT, msg.into())
}
fn failed(msg: impl std::fmt::Display) -> ApiErr {
    ApiErr(StatusCode::INTERNAL_SERVER_ERROR, msg.to_string())
}

/// Compares every byte whatever the first difference, so the time taken says nothing about the token.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn auth(State(app): State<St>, req: Request, next: Next) -> Response {
    let given = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    match given {
        Some(t) if same(t.as_bytes(), app.cfg.token.as_bytes()) => next.run(req).await,
        _ => ApiErr(
            StatusCode::UNAUTHORIZED,
            tr!("missing or wrong token", "jeton absent ou incorrect"),
        )
        .into_response(),
    }
}

/// Headers for every answer: no framing by another page, no type guessing, no address sent on to other sites; the page
/// itself may only run its own script, call its own API and frame the relayed console.
async fn hardened(State(app): State<St>, req: Request, next: Next) -> Response {
    let page = req.uri().path() == "/";
    let mut resp = next.run(req).await;
    let policy = if page {
        let frames = if app.cfg.console_port == 0 {
            "'none'".to_string()
        } else {
            format!("*:{}", app.cfg.console_port)
        };
        format!(
            "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-src {frames}; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
        )
    } else {
        "default-src 'none'; frame-ancestors 'none'".to_string()
    };
    let h = resp.headers_mut();
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::X_FRAME_OPTIONS,
        header::HeaderValue::from_static("DENY"),
    );
    h.insert(
        header::REFERRER_POLICY,
        header::HeaderValue::from_static("no-referrer"),
    );
    if let Ok(v) = header::HeaderValue::from_str(&policy) {
        h.insert(header::CONTENT_SECURITY_POLICY, v);
    }
    resp
}

pub fn router(app: St) -> Router {
    let api = Router::new()
        .route("/status", get(status))
        .route("/start", post(start))
        .route("/stop", post(stop))
        .route("/busy", post(busy_set))
        .route("/logs", get(logs))
        .route("/profiles", get(profiles_get).put(profiles_put))
        .route("/profiles/check", post(profile_check))
        .route("/schema", get(schema))
        .route("/suggest", get(suggest))
        .route("/models", get(models_get).delete(model_delete))
        .route("/work", get(work_get).delete(work_delete))
        .route("/hf/repos", get(hf_repos))
        .route("/hf/files", get(hf_files))
        .route("/downloads", get(downloads_get).post(download_start))
        .route("/downloads/{id}", delete(download_cancel))
        .route("/convert", post(convert))
        .route("/hf/inspect", get(hf_inspect))
        .route("/hf/search", get(hf_search))
        .route(
            "/sources",
            get(sources_get).post(source_start).delete(source_delete),
        )
        .route("/sources/{id}", delete(source_cancel))
        .route("/convert-checkpoint", post(convert_checkpoint))
        .route("/jobs", get(jobs_get))
        .route("/jobs/{id}", get(job_log))
        .route("/actions/{name}", post(action))
        .route("/system", get(system))
        .route("/processes", get(processes))
        .route("/processes/close", post(processes_close))
        .route("/basalt-key", get(basalt_key))
        .route("/console/session", post(console_session))
        .route("/language", get(language_get).put(language_put))
        .route("/autostart", put(autostart_put))
        .route("/bench", get(bench_get).post(bench_start))
        .route("/bench/cancel", post(bench_cancel))
        .route("/bench/suites/{id}", post(bench_suite_fetch))
        .route("/bench/{id}", get(bench_one).delete(bench_delete))
        .route("/tune", get(tune_get).post(tune_start))
        .route("/tune/cancel", post(tune_cancel))
        .route("/tune/tests", get(tune_tests_get).put(tune_tests_put))
        .route("/tune/dims", put(tune_dims_put))
        .route("/tune/{id}", get(tune_one).delete(tune_delete))
        .route("/tune/{id}/apply", post(tune_apply))
        .route(
            "/analysis/{kind}/{id}",
            get(analysis_get).post(analysis_ask).delete(analysis_delete),
        )
        .route("/basalt/{*path}", any(basalt_proxy))
        .layer(middleware::from_fn_with_state(app.clone(), auth));
    Router::new()
        .route(
            "/",
            get(|| async {
                (
                    [(header::CACHE_CONTROL, "no-cache")],
                    Html(include_str!("../ui/index.html")),
                )
            }),
        )
        .nest("/api", api)
        .layer(middleware::from_fn_with_state(app.clone(), hardened))
        .with_state(app)
}

async fn language_get() -> Json<Value> {
    Json(json!({ "language": crate::i18n::code(), "available": crate::i18n::LANGUAGES }))
}

#[derive(Deserialize)]
struct LanguageReq {
    language: String,
}

/// Changes the language of the whole application and keeps the choice in config.json.
async fn language_put(State(app): State<St>, Json(req): Json<LanguageReq>) -> R<Json<Value>> {
    if !crate::i18n::LANGUAGES.contains(&req.language.as_str()) {
        return Err(bad(tr!(
            "unknown language: {}",
            "langue inconnue: {}",
            req.language
        )));
    }
    crate::i18n::set(&req.language);
    crate::save_language(&app.data_dir, &req.language).map_err(failed)?;
    Ok(Json(json!({ "language": crate::i18n::code() })))
}

async fn status(State(app): State<St>) -> Json<Value> {
    let health = async {
        let r = app
            .http
            .get(app.basalt_url("/health"))
            .timeout(Duration::from_millis(1500))
            .send()
            .await
            .ok()?;
        Some(r.json::<Value>().await.unwrap_or(json!({})))
    };
    let (health, live) = tokio::join!(health, app.sys.live());
    // While busy, the port is answered by this program: that is not a Basalt to report on.
    let busy = app.busy.is();
    let health = if busy { None } else { health };
    Json(
        json!({ "basalt": app.sup.state(), "health": health, "live": live, "basalt_port": app.cfg.basalt_port,
        "busy": busy, "autostart_profile": app.autostart_profile() }),
    )
}

fn profiles_path(app: &St) -> PathBuf {
    app.data_dir.join("profiles.json")
}

fn read_profiles(app: &St) -> R<Vec<Profile>> {
    match std::fs::read_to_string(profiles_path(app)) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| failed(format!("profiles.json: {e}"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(failed(e)),
    }
}

/// The profile with this id, or failing that this name.
pub async fn profile_named(app: &St, wanted: &str) -> Option<Profile> {
    let _g = app.profiles_lock.lock().await;
    let all = read_profiles(app).ok()?;
    all.iter()
        .find(|p| p.id == wanted)
        .or_else(|| all.iter().find(|p| p.name == wanted))
        .cloned()
}

#[derive(Deserialize)]
struct BusyReq {
    busy: bool,
}

/// Marks the PC busy (Basalt stopped, nothing starts it, its port answers 503) or free again.
async fn busy_set(State(app): State<St>, Json(req): Json<BusyReq>) -> R<Json<Value>> {
    app.busy.set(&app, req.busy).await.map_err(conflict)?;
    Ok(Json(json!({ "busy": app.busy.is() })))
}

async fn profiles_get(State(app): State<St>) -> R<Json<Vec<Profile>>> {
    let _g = app.profiles_lock.lock().await;
    read_profiles(&app).map(Json)
}

fn check_profile(app: &St, p: &Profile) -> R<()> {
    if p.id.trim().is_empty() || p.name.trim().is_empty() {
        return Err(bad(tr!(
            "a profile needs a name",
            "un profil a besoin d'un nom"
        )));
    }
    if p.models.iter().any(|m| m.model.trim().is_empty()) {
        return Err(bad(tr!(
            "profile \"{}\": a model has no file",
            "profil « {} »: un modèle n'a pas de fichier",
            p.name
        )));
    }
    crate::supervisor::affinity_mask(&p.cpu_affinity).map_err(bad)?;
    match crate::guard::refusal(app, p) {
        Some(why) => Err(bad(why)),
        None => Ok(()),
    }
}

async fn profiles_put(State(app): State<St>, Json(list): Json<Vec<Profile>>) -> R<Json<Value>> {
    for p in &list {
        check_profile(&app, p)?;
    }
    let _g = app.profiles_lock.lock().await;
    write_profiles(&app, &list)?;
    Ok(Json(json!({ "saved": list.len() })))
}

/// Writes profiles.json; the caller holds the profiles lock.
fn write_profiles(app: &St, list: &[Profile]) -> R<()> {
    // Write beside, then rename: a crash mid-write never leaves half a file.
    let tmp = app.data_dir.join("profiles.json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(list).map_err(failed)?).map_err(failed)?;
    std::fs::rename(&tmp, profiles_path(app)).map_err(failed)
}

#[derive(Deserialize)]
struct AutostartReq {
    /// None or empty: no profile is started with this program.
    #[serde(default)]
    profile_id: Option<String>,
}

/// Chooses the profile started with this program, and again when the busy state ends. Kept in config.json; nothing
/// is started or stopped now.
async fn autostart_put(State(app): State<St>, Json(req): Json<AutostartReq>) -> R<Json<Value>> {
    let id = req
        .profile_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let chosen = match id {
        Some(id) => {
            let _g = app.profiles_lock.lock().await;
            Some(
                read_profiles(&app)?
                    .into_iter()
                    .find(|p| p.id == id)
                    .ok_or_else(|| bad(tr!("unknown profile", "profil inconnu")))?,
            )
        }
        None => None,
    };
    crate::save_autostart(&app.data_dir, chosen.as_ref().map(|p| p.id.as_str())).map_err(failed)?;
    *app.autostart.lock().unwrap() = chosen.as_ref().map(|p| p.id.clone());
    Ok(Json(
        json!({ "autostart_id": chosen.as_ref().map(|p| p.id.clone()), "autostart_name": chosen.map(|p| p.name) }),
    ))
}

#[derive(Deserialize)]
struct StartReq {
    profile_id: String,
}

async fn start(State(app): State<St>, Json(req): Json<StartReq>) -> R<Json<Value>> {
    let p = {
        let _g = app.profiles_lock.lock().await;
        read_profiles(&app)?
            .into_iter()
            .find(|p| p.id == req.profile_id)
            .ok_or_else(|| bad(tr!("unknown profile", "profil inconnu")))?
    };
    app.sup.start(&app, &p).await.map_err(conflict)?;
    Ok(Json(json!({ "started": p.name })))
}

async fn stop(State(app): State<St>) -> R<Json<Value>> {
    let how = app.sup.stop(&app).await.map_err(failed)?;
    Ok(Json(json!({ "status": how })))
}

fn since(q: &HashMap<String, String>) -> u64 {
    q.get("since").and_then(|s| s.parse().ok()).unwrap_or(0)
}

async fn logs(
    State(app): State<St>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<crate::jobs::LogPage> {
    Json(app.sup.log.lock().unwrap().since(since(&q)))
}

fn quiet(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut c = Command::new(program);
    c.stdin(std::process::Stdio::null());
    #[cfg(windows)]
    c.creation_flags(0x0800_0000);
    c
}

/// Runs Basalt's own config check on what this profile would start with.
async fn profile_check(State(app): State<St>, Json(p): Json<Profile>) -> R<Json<Value>> {
    check_profile(&app, &p)?;
    let cfg = build_config(&app, &p);
    let path = app.data_dir.join("check_config.json");
    std::fs::write(&path, serde_json::to_string_pretty(&cfg).map_err(failed)?).map_err(failed)?;
    let exe = app.basalt_exe();
    if !exe.is_file() {
        return Ok(Json(
            json!({ "config": cfg, "ran": false, "output": tr!("{} not found", "{} introuvable", exe.display()) }),
        ));
    }
    let mut c = quiet(&exe);
    c.current_dir(&app.cfg.basalt_dir)
        .args(["config", "check"])
        .arg(&path)
        .arg("--json");
    let out = tokio::time::timeout(Duration::from_secs(90), c.output())
        .await
        .map_err(|_| {
            failed(tr!(
                "the check is not responding",
                "la vérification ne répond pas"
            ))
        })?
        .map_err(failed)?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let missing: Vec<&str> = p
        .models
        .iter()
        .map(|m| m.model.as_str())
        .filter(|m| !Path::new(m).is_file())
        .collect();
    // The config check knows the program's flags, not which model takes which: the flag table does.
    let table = crate::flags::FlagTable::load(&app.cfg.basalt_dir);
    let mut rejected: Vec<Value> = Vec::new();
    for m in &p.models {
        let name = Path::new(&m.model)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let (Some(engine), Some(table)) = (crate::flags::engine_of(&name), table.as_ref()) {
            for key in m
                .settings
                .keys()
                .filter(|k| table.accepts(k, engine) == Some(false))
            {
                rejected.push(json!({ "model": name, "key": key, "engine": engine }));
            }
        }
    }
    Ok(Json(json!({
        "config": cfg,
        "ran": true,
        "code": out.status.code(),
        "report": serde_json::from_str::<Value>(&stdout).ok(),
        "output": format!("{stdout}{}", String::from_utf8_lossy(&out.stderr)),
        "missing_files": missing,
        "rejected": rejected,
    })))
}

async fn schema(State(app): State<St>) -> R<Response> {
    let path = app
        .cfg
        .basalt_dir
        .join("docs")
        .join("configuration")
        .join("basalt_config.schema.json");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| ApiErr(StatusCode::NOT_FOUND, format!("{}: {e}", path.display())))?;
    Ok(([(header::CONTENT_TYPE, "application/json")], text).into_response())
}

/// Settings proposed for one pack on this machine.
async fn suggest(
    State(app): State<St>,
    Query(q): Query<HashMap<String, String>>,
) -> R<Json<crate::suggest::Suggestion>> {
    let pack = PathBuf::from(
        q.get("pack")
            .ok_or_else(|| bad(tr!("missing pack", "pack manquant")))?,
    );
    if !pack.is_file() {
        return Err(bad(tr!(
            "first choose a pack that is on disk",
            "choisissez d'abord un pack présent sur le disque"
        )));
    }
    let context = match q.get("context").map(|c| c.trim()).filter(|c| !c.is_empty()) {
        Some(c) => Some(c.parse::<u64>().map_err(|_| {
            bad(tr!(
                "context: a whole number of tokens",
                "contexte: un nombre entier de tokens"
            ))
        })?),
        None => None,
    };
    let live = app.sys.live().await;
    let running = app.sup.state().phase != Phase::Stopped || Supervisor::answers(&app).await;
    let dir = app.cfg.basalt_dir.clone();
    tokio::task::spawn_blocking(move || {
        crate::suggest::suggest(&dir, &pack, context, &live, running)
    })
    .await
    .map(Json)
    .map_err(failed)
}

async fn models_get(State(app): State<St>) -> R<Json<Value>> {
    let a = app.clone();
    let (packs, ggufs, free) = tokio::task::spawn_blocking(move || {
        (
            models::packs(&a),
            models::ggufs(&a),
            sys::free_bytes(&a.cfg.store_dir),
        )
    })
    .await
    .map_err(failed)?;
    Ok(Json(json!({
        "packs": packs,
        "ggufs": ggufs,
        "store_dir": app.cfg.store_dir,
        "free_bytes": free,
        "converter_args_allowed": app.cfg.allow_converter_args,
    })))
}

async fn model_delete(
    State(app): State<St>,
    Query(q): Query<HashMap<String, String>>,
) -> R<Json<Value>> {
    let path = PathBuf::from(
        q.get("path")
            .ok_or_else(|| bad(tr!("missing path", "path manquant")))?,
    );
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !models::within(&app.cfg.store_dir, &path) || !matches!(ext.as_str(), "basalt" | "part") {
        return Err(bad(tr!(
            "only packs in the application's folder can be deleted from here",
            "seuls les packs du dossier de l'application peuvent être supprimés d'ici"
        )));
    }
    if app.sup.state().phase != Phase::Stopped {
        let in_use = std::fs::read_to_string(app.data_dir.join("basalt_config.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok());
        let used = in_use
            .iter()
            .flat_map(|c| c["models"].as_array().into_iter().flatten())
            .any(|m| m["model"].as_str().is_some_and(|m| Path::new(m) == path));
        if used {
            return Err(conflict(tr!(
                "this pack is in use by the running server: stop Basalt first",
                "ce pack est celui du serveur en cours: arrêter Basalt d'abord"
            )));
        }
    }
    std::fs::remove_file(&path).map_err(failed)?;
    Ok(Json(json!({ "deleted": path })))
}

/// What the store holds beside the packs: checkpoint sources, GGUFs, interrupted downloads.
async fn work_get(State(app): State<St>) -> R<Json<Value>> {
    let a = app.clone();
    let items = tokio::task::spawn_blocking(move || models::work_files(&a))
        .await
        .map_err(failed)?;
    let bytes: u64 = items.iter().map(|w| w.bytes).sum();
    Ok(Json(json!({ "items": items, "bytes": bytes })))
}

async fn work_delete(
    State(app): State<St>,
    Query(q): Query<HashMap<String, String>>,
) -> R<Json<Value>> {
    let path = PathBuf::from(
        q.get("path")
            .ok_or_else(|| bad(tr!("missing path", "path manquant")))?,
    );
    let a = app.clone();
    let items = tokio::task::spawn_blocking(move || models::work_files(&a))
        .await
        .map_err(failed)?;
    // Only what the list shows can go: nothing else of the disk, and never a pack.
    let Some(item) = items.iter().find(|w| Path::new(&w.path) == path) else {
        return Err(bad(tr!(
            "this file is not in the list of working files",
            "ce fichier n'est pas dans la liste des fichiers de travail"
        )));
    };
    if !models::within(&app.cfg.store_dir, &path) {
        return Err(bad(tr!(
            "outside the models folder",
            "hors du dossier de modèles"
        )));
    }
    if app.jobs.views().iter().any(|j| j.status == "running") {
        return Err(conflict(tr!(
            "a conversion is running: it may be reading this file",
            "une conversion est en cours: elle peut lire ce fichier"
        )));
    }
    let fetching = app
        .sources
        .views()
        .iter()
        .any(|f| f.status == "downloading" && Path::new(&f.dir) == path);
    let part_of = |dest: &str| path.to_string_lossy().starts_with(dest);
    let loading = app
        .downloads
        .views()
        .iter()
        .any(|d| matches!(d.status.as_str(), "downloading" | "verifying") && part_of(&d.dest));
    if fetching || loading {
        return Err(conflict(tr!(
            "this download is in progress: cancel it first",
            "ce téléchargement est en cours: l'annuler d'abord"
        )));
    }
    if item.kind == "source" {
        tokio::fs::remove_dir_all(&path).await.map_err(failed)?;
        let _ = std::fs::remove_file(crate::sources::complete_mark(&path));
    } else {
        tokio::fs::remove_file(&path).await.map_err(failed)?;
    }
    Ok(Json(json!({ "deleted": path, "bytes": item.bytes })))
}

async fn hf_repos(State(app): State<St>) -> R<Json<Vec<String>>> {
    models::hf_repos(&app)
        .await
        .map(Json)
        .map_err(|e| ApiErr(StatusCode::BAD_GATEWAY, e))
}

async fn hf_files(
    State(app): State<St>,
    Query(q): Query<HashMap<String, String>>,
) -> R<Json<Vec<models::HfFile>>> {
    let repo = q
        .get("repo")
        .ok_or_else(|| bad(tr!("missing repo", "repo manquant")))?;
    models::hf_files(&app, repo)
        .await
        .map(Json)
        .map_err(|e| ApiErr(StatusCode::BAD_GATEWAY, e))
}

async fn downloads_get(State(app): State<St>) -> Json<Vec<models::DownloadView>> {
    Json(app.downloads.views())
}

#[derive(Deserialize)]
struct DownloadReq {
    repo: String,
    file: String,
}

async fn download_start(State(app): State<St>, Json(req): Json<DownloadReq>) -> R<Json<Value>> {
    let id = app
        .downloads
        .start(app.clone(), req.repo.trim(), req.file.trim())
        .await
        .map_err(conflict)?;
    Ok(Json(json!({ "id": id })))
}

async fn download_cancel(State(app): State<St>, UrlPath(id): UrlPath<u64>) -> R<Json<Value>> {
    if app.downloads.cancel(id) {
        Ok(Json(json!({ "cancelled": id })))
    } else {
        Err(bad(tr!("unknown download", "téléchargement inconnu")))
    }
}

#[derive(Deserialize)]
struct ConvertReq {
    gguf: String,
    #[serde(default)]
    mmproj: String,
    #[serde(default)]
    drafter: String,
    out_name: String,
    /// A pack whose drafter and vision sections the new pack takes (convert.py --sections-from).
    #[serde(default)]
    sections_from: String,
    /// Only lays the pack out and prints its sections: nothing is written.
    #[serde(default)]
    dry_run: bool,
    /// Further arguments for convert.py, one per item.
    #[serde(default)]
    extra_args: Vec<String>,
}

/// Builds a .basalt pack from a GGUF with the converter the release ships.
async fn convert(State(app): State<St>, Json(req): Json<ConvertReq>) -> R<Json<Value>> {
    let source = |p: &str| -> R<PathBuf> {
        let path = PathBuf::from(p);
        if path.is_file() && models::within(&app.cfg.store_dir, &path) {
            Ok(path)
        } else {
            Err(bad(tr!(
                "{p}: file missing, or outside the models folders",
                "{p}: fichier absent, ou hors des dossiers de modèles"
            )))
        }
    };
    let name = req.out_name.trim().trim_end_matches(".basalt");
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        || name.starts_with('.')
    {
        return Err(bad(tr!(
            "pack name: letters, digits, hyphens, dots",
            "nom du pack: lettres, chiffres, tirets, points"
        )));
    }
    let uv = sys::uv_exe().ok_or_else(|| {
        conflict(tr!(
            "uv not found: install it first",
            "uv est introuvable: l'installer d'abord"
        ))
    })?;
    let dir = app.cfg.store_dir.join("converted");
    std::fs::create_dir_all(&dir).map_err(failed)?;
    let out = dir.join(format!("{name}.basalt"));
    if out.exists() {
        return Err(conflict(tr!(
            "{} already exists",
            "{} existe déjà",
            out.display()
        )));
    }
    let mut c = Command::new(uv);
    c.current_dir(&app.cfg.basalt_dir)
        .args(["run", "python"])
        .arg(Path::new("tools").join("convert").join("convert.py"));
    c.arg("--gguf").arg(source(&req.gguf)?);
    let base = req.sections_from.trim();
    if !base.is_empty() {
        let p = PathBuf::from(base);
        let ours = models::within(&app.cfg.store_dir, &p)
            || models::within(&app.cfg.basalt_dir.join("models"), &p);
        if !(p.is_file()
            && ours
            && p.extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("basalt")))
        {
            return Err(bad(tr!(
                "{base}: pack missing, or outside the models folders",
                "{base}: pack absent, ou hors des dossiers de modèles"
            )));
        }
        c.arg("--sections-from").arg(p);
    }
    if req.dry_run {
        c.arg("--dry-run");
    }
    if !req.mmproj.trim().is_empty() {
        c.arg("--mmproj").arg(source(req.mmproj.trim())?);
    }
    if !req.drafter.trim().is_empty() {
        c.arg("--drafter").arg(source(req.drafter.trim())?);
    }
    c.arg("--out")
        .arg(&out)
        .args(extra_args(&app, &req.extra_args)?);
    c.env("PYTHONUNBUFFERED", "1")
        .env("PYTHONIOENCODING", "utf-8");
    let id = app.jobs.run(
        if req.dry_run {
            tr!("Dry run of {name}.basalt", "Essai à blanc de {name}.basalt")
        } else {
            tr!(
                "Conversion to {name}.basalt",
                "Conversion vers {name}.basalt"
            )
        },
        c,
    );
    Ok(Json(json!({ "job": id, "out": out })))
}

async fn hf_search(
    State(app): State<St>,
    Query(q): Query<HashMap<String, String>>,
) -> R<Json<crate::search::Found>> {
    crate::search::search(&app, q.get("q").map(String::as_str).unwrap_or(""))
        .await
        .map(Json)
        .map_err(|e| ApiErr(StatusCode::BAD_GATEWAY, e))
}

async fn hf_inspect(
    State(app): State<St>,
    Query(q): Query<HashMap<String, String>>,
) -> R<Json<crate::sources::Report>> {
    let repo = q
        .get("repo")
        .ok_or_else(|| bad(tr!("missing repo", "repo manquant")))?;
    crate::sources::inspect(&app, repo)
        .await
        .map(Json)
        .map_err(bad)
}

async fn sources_get(State(app): State<St>) -> Json<Vec<crate::sources::FetchView>> {
    Json(app.sources.views())
}

#[derive(Deserialize)]
struct SourceReq {
    repo: String,
}

async fn source_start(State(app): State<St>, Json(req): Json<SourceReq>) -> R<Json<Value>> {
    let id = app
        .sources
        .start(app.clone(), &req.repo)
        .await
        .map_err(conflict)?;
    Ok(Json(json!({ "id": id })))
}

async fn source_cancel(State(app): State<St>, UrlPath(id): UrlPath<u64>) -> R<Json<Value>> {
    if app.sources.cancel(id) {
        Ok(Json(json!({ "cancelled": id })))
    } else {
        Err(bad(tr!("unknown download", "téléchargement inconnu")))
    }
}

/// The folder of a fetched checkpoint, once it is inside the store's "_sources".
fn source_of(app: &St, repo: &str) -> R<(String, PathBuf)> {
    let repo = crate::sources::repo_from(repo).ok_or_else(|| {
        bad(tr!(
            "repository expected as author/name",
            "dépôt attendu sous la forme auteur/nom"
        ))
    })?;
    let dir = crate::sources::source_dir(app, &repo);
    if !dir.is_dir() || !models::within(&app.cfg.store_dir.join("_sources"), &dir) {
        return Err(bad(tr!(
            "this source is not on disk",
            "cette source n'est pas sur le disque"
        )));
    }
    if app.sources.busy(&repo) {
        return Err(conflict(tr!(
            "this source is still downloading",
            "le téléchargement de cette source est en cours"
        )));
    }
    Ok((repo, dir))
}

async fn source_delete(
    State(app): State<St>,
    Query(q): Query<HashMap<String, String>>,
) -> R<Json<Value>> {
    let (_, dir) = source_of(
        &app,
        q.get("repo")
            .ok_or_else(|| bad(tr!("missing repo", "repo manquant")))?,
    )?;
    tokio::fs::remove_dir_all(&dir).await.map_err(failed)?;
    let _ = std::fs::remove_file(crate::sources::complete_mark(&dir));
    Ok(Json(json!({ "deleted": dir })))
}

#[derive(Deserialize)]
struct CheckpointReq {
    repo: String,
    out_name: String,
    #[serde(default)]
    extra_args: Vec<String>,
}

async fn convert_checkpoint(
    State(app): State<St>,
    Json(req): Json<CheckpointReq>,
) -> R<Json<Value>> {
    let (_, src) = source_of(&app, &req.repo)?;
    if crate::sources::has_parts(&src) || !crate::sources::complete_mark(&src).is_file() {
        return Err(conflict(tr!(
            "the source is incomplete: resume its download",
            "la source est incomplète: reprendre son téléchargement"
        )));
    }
    let name = req.out_name.trim().trim_end_matches(".basalt");
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        || name.starts_with('.')
    {
        return Err(bad(tr!(
            "pack name: letters, digits, hyphens, dots",
            "nom du pack: lettres, chiffres, tirets, points"
        )));
    }
    let uv = sys::uv_exe().ok_or_else(|| {
        conflict(tr!(
            "uv not found: install it first",
            "uv est introuvable: l'installer d'abord"
        ))
    })?;
    let dir = app.cfg.store_dir.join("converted");
    std::fs::create_dir_all(&dir).map_err(failed)?;
    let out = dir.join(format!("{name}.basalt"));
    if out.exists() {
        return Err(conflict(tr!(
            "{} already exists",
            "{} existe déjà",
            out.display()
        )));
    }
    let mut c = Command::new(uv);
    c.current_dir(&app.cfg.basalt_dir)
        .args(["run", "python"])
        .arg(Path::new("tools").join("convert").join("convert.py"));
    c.arg("--checkpoint")
        .arg(&src)
        .arg("--out")
        .arg(&out)
        .arg("--name")
        .arg(name);
    c.args(extra_args(&app, &req.extra_args)?);
    c.env("PYTHONUNBUFFERED", "1")
        .env("PYTHONIOENCODING", "utf-8");
    let id = app.jobs.run(
        tr!(
            "Checkpoint conversion to {name}.basalt",
            "Conversion du checkpoint vers {name}.basalt"
        ),
        c,
    );
    Ok(Json(json!({ "job": id, "out": out })))
}

async fn jobs_get(State(app): State<St>) -> Json<Vec<crate::jobs::JobView>> {
    Json(app.jobs.views())
}

async fn job_log(
    State(app): State<St>,
    UrlPath(id): UrlPath<u64>,
    Query(q): Query<HashMap<String, String>>,
) -> R<Json<Value>> {
    let job = app
        .jobs
        .get(id)
        .ok_or_else(|| bad(tr!("unknown job", "tâche inconnue")))?;
    let page = job.log.lock().unwrap().since(since(&q));
    let status = job.status.lock().unwrap().clone();
    Ok(Json(
        json!({ "status": status, "title": job.title, "next": page.next, "lines": page.lines }),
    ))
}

async fn action(State(app): State<St>, UrlPath(name): UrlPath<String>) -> R<Json<Value>> {
    let (title, mut c) = match name.as_str() {
        "uv-sync" => {
            let mut c = Command::new(sys::uv_exe().ok_or_else(|| {
                conflict(tr!(
                    "uv not found: install it first",
                    "uv est introuvable: l'installer d'abord"
                ))
            })?);
            c.arg("sync");
            (
                crate::i18n::pick(
                    "uv sync (Basalt's Python environment)",
                    "uv sync (environnement Python de Basalt)",
                ),
                c,
            )
        }
        "doctor" => {
            let mut c = Command::new(app.basalt_exe());
            c.arg("doctor").arg("--models-dir").arg(&app.cfg.store_dir);
            ("basalt doctor", c)
        }
        _ => return Err(bad(tr!("unknown action", "action inconnue"))),
    };
    c.current_dir(&app.cfg.basalt_dir)
        .env("NO_COLOR", "1")
        .env("PYTHONIOENCODING", "utf-8");
    Ok(Json(json!({ "job": app.jobs.run(title.into(), c) })))
}

fn bench_file(app: &St, id: &str) -> R<PathBuf> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad(tr!(
            "unexpected benchmark id",
            "identifiant de banc d'essai inattendu"
        )));
    }
    Ok(crate::bench::dir(app).join(format!("{id}.json")))
}

/// The built-in tasks, the run going on, and the past runs (newest first).
async fn bench_get(State(app): State<St>) -> Json<Value> {
    let tasks: Vec<Value> = crate::bench::tasks().iter().map(|t| json!({ "id": t.id, "title": t.title, "prompt": t.prompt, "has_test": t.test.is_some() })).collect();
    let suites: Vec<Value> = crate::bench::suites()
        .iter()
        .map(|s| json!({ "id": s.id, "title": s.title, "dataset": s.dataset, "problems": s.problems, "present": crate::bench::suite_file(&app, s.id).is_file() }))
        .collect();
    // The poll carries no answer and no statement of a benchmark problem: they are read with the run itself.
    let current = app.bench.current.lock().unwrap().clone().map(|mut r| {
        for c in &mut r.columns {
            for x in &mut c.cells {
                x.answer = String::new();
            }
        }
        for t in &mut r.tasks {
            if t.suite.is_some() {
                t.prompt = String::new();
            }
        }
        r
    });
    let mut runs: Vec<Value> = std::fs::read_dir(crate::bench::dir(&app))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| serde_json::from_str::<crate::bench::Run>(&std::fs::read_to_string(e.path()).ok()?).ok())
        .map(|r| json!({ "id": r.id, "started": r.started, "status": r.status, "profiles": r.columns.iter().map(|c| c.profile.clone()).collect::<Vec<_>>(), "tasks": r.tasks.len() }))
        .collect();
    runs.sort_by_key(|r| std::cmp::Reverse(r["started"].as_u64()));
    Json(
        json!({ "tasks": tasks, "suites": suites, "current": current, "busy": app.bench.busy(), "runs": runs, "code_tests_allowed": app.cfg.allow_code_tests }),
    )
}

#[derive(Deserialize)]
struct BenchReq {
    profile_ids: Vec<String>,
    /// For a profile with several models: the ones to measure, by the name a request gives them.
    #[serde(default)]
    models: HashMap<String, Vec<String>>,
    #[serde(default)]
    task_ids: Vec<String>,
    #[serde(default)]
    custom_prompt: String,
    #[serde(default)]
    run_tests: bool,
    /// Public benchmarks to run, by id, and how many of their problems (all when absent).
    #[serde(default)]
    suites: Vec<String>,
    #[serde(default)]
    limit: Option<usize>,
}

/// Fetches a public benchmark into the data folder.
async fn bench_suite_fetch(State(app): State<St>, UrlPath(id): UrlPath<String>) -> R<Json<Value>> {
    let n = crate::bench::fetch_suite(&app, &id)
        .await
        .map_err(|e| ApiErr(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(json!({ "problems": n })))
}

async fn bench_start(State(app): State<St>, Json(req): Json<BenchReq>) -> R<Json<Value>> {
    let all = {
        let _g = app.profiles_lock.lock().await;
        read_profiles(&app)?
    };
    let mut chosen = Vec::new();
    for id in &req.profile_ids {
        let p = all
            .iter()
            .find(|p| &p.id == id)
            .cloned()
            .ok_or_else(|| bad(tr!("unknown profile", "profil inconnu")))?;
        if p.models.len() < 2 {
            chosen.push(crate::bench::Target {
                profile: p,
                model: None,
            });
            continue;
        }
        // Several models in the profile: one column for each of those chosen.
        let wanted = req.models.get(id).map(Vec::as_slice).unwrap_or(&[]);
        if wanted.is_empty() {
            return Err(bad(tr!(
                "profile \"{}\" has several models: choose which to test",
                "le profil « {} » contient plusieurs modèles: choisir lesquels tester",
                p.name
            )));
        }
        for name in wanted {
            if !p.models.iter().any(|m| &crate::bench::name_of(m) == name) {
                return Err(bad(tr!(
                    "profile \"{}\" has no model named {name}",
                    "le profil « {} » n'a pas de modèle nommé {name}",
                    p.name
                )));
            }
            chosen.push(crate::bench::Target {
                profile: p.clone(),
                model: Some(name.clone()),
            });
        }
    }
    if chosen.is_empty() {
        return Err(bad(tr!(
            "choose at least one profile",
            "choisir au moins un profil"
        )));
    }
    use crate::bench::{Job, TaskView};
    let mut tasks: Vec<Job> = crate::bench::tasks()
        .into_iter()
        .filter(|t| req.task_ids.iter().any(|id| id == t.id))
        .map(|t| {
            Job::plain(
                TaskView {
                    id: t.id.into(),
                    title: t.title.into(),
                    prompt: t.prompt.into(),
                    has_test: t.test.is_some(),
                    suite: None,
                },
                t.max_tokens,
                t.test.map(str::to_string),
            )
        })
        .collect();
    for id in &req.suites {
        let jobs = crate::bench::suite_jobs(&app, id, req.limit.filter(|n| *n > 0));
        if jobs.is_empty() {
            return Err(bad(tr!(
                "test suite \"{id}\" missing: download it first",
                "jeu de tests « {id} » absent: le télécharger d'abord"
            )));
        }
        tasks.extend(jobs);
    }
    let custom = req.custom_prompt.trim();
    if !custom.is_empty() {
        tasks.push(Job::plain(
            TaskView {
                id: "custom".into(),
                title: tr!("Custom prompt", "Requête personnelle"),
                prompt: custom.to_string(),
                has_test: false,
                suite: None,
            },
            12000,
            None,
        ));
    }
    if tasks.is_empty() {
        return Err(bad(tr!(
            "choose at least one prompt",
            "choisir au moins une requête"
        )));
    }
    if app.jobs.views().iter().any(|j| j.status == "running") {
        return Err(conflict(tr!(
            "a conversion is running: wait for it to finish",
            "une conversion est en cours: attendre sa fin"
        )));
    }
    if app.tune.busy() {
        return Err(conflict(tr!(
            "a tuning is running: wait for it to finish, or cancel it",
            "un réglage est en cours: attendre sa fin, ou l'annuler"
        )));
    }
    // Running what the model wrote is a choice made in config.json on the machine, not one the token can make.
    let run_tests = req.run_tests && app.cfg.allow_code_tests;
    let id = app
        .bench
        .start(app.clone(), chosen, all, tasks, run_tests)
        .map_err(conflict)?;
    Ok(Json(json!({ "id": id })))
}

async fn bench_cancel(State(app): State<St>) -> Json<Value> {
    app.bench.cancel();
    Json(json!({ "cancelling": app.bench.busy() }))
}

// ---------- tuning ----------

fn tune_file(app: &St, id: &str) -> R<PathBuf> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad(tr!(
            "unexpected tuning id",
            "identifiant de réglage inattendu"
        )));
    }
    Ok(crate::tune::dir(app).join(format!("{id}.json")))
}

fn tune_read(app: &St, id: &str) -> R<crate::tune::Run> {
    let text = std::fs::read_to_string(tune_file(app, id)?)
        .map_err(|_| bad(tr!("unknown tuning", "réglage inconnu")))?;
    serde_json::from_str(&text).map_err(failed)
}

/// The settings a tuning can vary for one model of a profile.
fn tune_dims(app: &St, p: &Profile, index: usize) -> Vec<crate::tune::Dim> {
    let Some(entry) = p.models.get(index) else {
        return Vec::new();
    };
    let file = Path::new(entry.model.trim())
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
    match (
        crate::flags::FlagTable::load(&app.cfg.basalt_dir),
        crate::flags::engine_of(&file),
    ) {
        (Some(table), Some(engine)) => {
            let mut dims = crate::tune::dims(&table, engine, cpus);
            let more = crate::tune::extras(
                &table,
                engine,
                &crate::tune::Extra::load(&app.data_dir),
                &dims,
            );
            dims.extend(more);
            dims
        }
        _ => Vec::new(),
    }
}

/// The model of a profile a request names (its first one when it names none): its index.
fn tune_index(p: &Profile, model: &str) -> R<usize> {
    if model.trim().is_empty() {
        return Ok(0);
    }
    p.models
        .iter()
        .position(|m| crate::bench::name_of(m) == model)
        .ok_or_else(|| {
            bad(tr!(
                "profile \"{}\" has no model named {model}",
                "le profil « {} » n'a pas de modèle nommé {model}",
                p.name
            ))
        })
}

/// The tuning going on, the past ones (newest first), and with ?profile_id= (and &model=) what can be tuned there.
async fn tune_get(
    State(app): State<St>,
    Query(q): Query<HashMap<String, String>>,
) -> R<Json<Value>> {
    let dims = match q.get("profile_id") {
        Some(id) => {
            let all = {
                let _g = app.profiles_lock.lock().await;
                read_profiles(&app)?
            };
            let p = all
                .iter()
                .find(|p| &p.id == id)
                .ok_or_else(|| bad(tr!("unknown profile", "profil inconnu")))?;
            let index = tune_index(p, q.get("model").map_or("", String::as_str))?;
            let settings = p
                .models
                .get(index)
                .map(|m| m.settings.clone())
                .unwrap_or_default();
            let dims: Vec<Value> = tune_dims(&app, p, index)
                .into_iter()
                .map(|d| {
                    let current = settings.get(&d.key).or_else(|| p.engine.get(&d.key)).cloned().unwrap_or(Value::Null);
                    json!({ "key": d.key, "title": d.title, "note": d.note, "exact": d.exact, "custom": d.custom, "values": d.values, "current": current })
                })
                .collect();
            Some(dims)
        }
        None => None,
    };
    let mut runs: Vec<Value> = std::fs::read_dir(crate::tune::dir(&app))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| serde_json::from_str::<crate::tune::Run>(&std::fs::read_to_string(e.path()).ok()?).ok())
        .map(|r| json!({ "id": r.id, "started": r.started, "status": r.status, "profile": r.profile, "model": r.model, "trials": r.trials.len(), "starts": if r.starts > 0 { r.starts } else { r.trials.len() + 1 + usize::from(r.noise_pct.is_some()) + if r.confirm.is_some() { 2 } else { 0 } }, "gain_pct": r.gain_pct, "changes": r.changes.len(), "applied": r.applied }))
        .collect();
    runs.sort_by_key(|r| std::cmp::Reverse(r["started"].as_u64().unwrap_or(0)));
    let current = app.tune.current.lock().unwrap().clone();
    Ok(Json(
        json!({ "dims": dims, "extras": crate::tune::Extra::load(&app.data_dir), "current": current, "busy": app.tune.busy(), "runs": runs }),
    ))
}

#[derive(Deserialize)]
struct TuneReq {
    profile_id: String,
    #[serde(default)]
    model: String,
    /// The settings to vary, by key.
    dims: Vec<String>,
    #[serde(default)]
    repeats: Option<u32>,
    /// Weight of the decode speed in the score, in percent.
    #[serde(default)]
    decode_weight: Option<f64>,
    #[serde(default)]
    prompt_words: Option<u32>,
}

async fn tune_start(State(app): State<St>, Json(req): Json<TuneReq>) -> R<Json<Value>> {
    let all = {
        let _g = app.profiles_lock.lock().await;
        read_profiles(&app)?
    };
    let profile = all
        .iter()
        .find(|p| p.id == req.profile_id)
        .cloned()
        .ok_or_else(|| bad(tr!("unknown profile", "profil inconnu")))?;
    check_profile(&app, &profile)?;
    let index = tune_index(&profile, &req.model)?;
    let dims: Vec<crate::tune::Dim> = tune_dims(&app, &profile, index)
        .into_iter()
        .filter(|d| req.dims.contains(&d.key))
        .collect();
    for d in dims.iter().filter(|d| d.custom) {
        for v in &d.values {
            let mut tried = profile.clone();
            tried.models[index].settings =
                crate::tune::with_value(&tried.models[index].settings, &d.key, v);
            check_profile(&app, &tried)?;
        }
    }
    if dims.is_empty() {
        return Err(bad(tr!(
            "choose at least one setting to tune",
            "choisir au moins un réglage à faire varier"
        )));
    }
    if app.busy.is() {
        return Err(conflict(tr!(
            "the PC is marked busy: end that first (Dashboard)",
            "le PC est marqué occupé: lever cet état d'abord (Tableau de bord)"
        )));
    }
    if app.bench.busy() {
        return Err(conflict(tr!(
            "a benchmark is running: wait for it to finish, or cancel it",
            "un banc d'essai est en cours: attendre sa fin, ou l'annuler"
        )));
    }
    if app.jobs.views().iter().any(|j| j.status == "running") {
        return Err(conflict(tr!(
            "a conversion is running: wait for it to finish",
            "une conversion est en cours: attendre sa fin"
        )));
    }
    let plan = crate::tune::Plan {
        profile,
        index,
        dims,
        repeats: req.repeats.unwrap_or(3).clamp(1, 5),
        decode_weight: req.decode_weight.unwrap_or(70.0).clamp(0.0, 100.0) / 100.0,
        prompt_words: req.prompt_words.unwrap_or(6000).clamp(500, 40000),
        tests: crate::tune::Tests::load(&app.data_dir),
    };
    let id = app.tune.start(app.clone(), plan, all).map_err(conflict)?;
    Ok(Json(json!({ "id": id })))
}

/// The settings the user adds to those a tuning can try.
async fn tune_dims_put(
    State(app): State<St>,
    Json(list): Json<Vec<crate::tune::Extra>>,
) -> R<Json<Value>> {
    let list = crate::tune::Extra::checked(list).map_err(bad)?;
    crate::tune::Extra::save(&app.data_dir, &list).map_err(|e| bad(e.to_string()))?;
    Ok(Json(json!({ "extras": list })))
}

fn tune_tests_json(t: &crate::tune::Tests) -> Value {
    json!({ "tests": t, "custom": *t != crate::tune::Tests::default(),
        "builtin": { "write_prompt": crate::tune::WRITE_PROMPT, "rewrite_prompt": crate::tune::REWRITE_PROMPT } })
}

/// The requests the tunings measure with.
async fn tune_tests_get(State(app): State<St>) -> Json<Value> {
    Json(tune_tests_json(&crate::tune::Tests::load(&app.data_dir)))
}

async fn tune_tests_put(
    State(app): State<St>,
    Json(req): Json<crate::tune::Tests>,
) -> R<Json<Value>> {
    let t = req.checked().map_err(bad)?;
    t.save(&app.data_dir).map_err(failed)?;
    Ok(Json(tune_tests_json(&t)))
}

async fn tune_cancel(State(app): State<St>) -> Json<Value> {
    app.tune.cancel();
    Json(json!({ "cancelling": app.tune.busy() }))
}

async fn tune_one(State(app): State<St>, UrlPath(id): UrlPath<String>) -> R<Json<Value>> {
    if let Some(r) = app
        .tune
        .current
        .lock()
        .unwrap()
        .clone()
        .filter(|r| r.id == id)
    {
        return Ok(Json(json!(r)));
    }
    Ok(Json(json!(tune_read(&app, &id)?)))
}

async fn tune_delete(State(app): State<St>, UrlPath(id): UrlPath<String>) -> R<Json<Value>> {
    std::fs::remove_file(tune_file(&app, &id)?)
        .map_err(|_| bad(tr!("unknown tuning", "réglage inconnu")))?;
    crate::analyze::remove(&app, "tune", &id);
    Ok(Json(json!({ "deleted": id })))
}

#[derive(Deserialize)]
struct TuneApply {
    /// Write the settings into a copy of the profile instead of the profile itself.
    #[serde(default)]
    copy: bool,
}

/// Writes what a tuning found into its profile, or into a copy of it: the user's own decision, never automatic.
async fn tune_apply(
    State(app): State<St>,
    UrlPath(id): UrlPath<String>,
    Json(req): Json<TuneApply>,
) -> R<Json<Value>> {
    if app.tune.busy() {
        return Err(conflict(tr!(
            "a tuning is running: wait for it to finish",
            "un réglage est en cours: attendre sa fin"
        )));
    }
    let mut run = tune_read(&app, &id)?;
    if run.changes.is_empty() {
        return Err(bad(tr!(
            "this tuning found nothing to change",
            "ce réglage n'a rien trouvé à changer"
        )));
    }
    let _g = app.profiles_lock.lock().await;
    let mut all = read_profiles(&app)?;
    let at = all
        .iter()
        .position(|p| p.id == run.profile_id)
        .ok_or_else(|| {
            bad(tr!(
                "the profile of this tuning no longer exists",
                "le profil de ce réglage n'existe plus"
            ))
        })?;
    let mut p = all[at].clone();
    let index = tune_index(&p, &run.model)?;
    let settings = &mut p.models[index].settings;
    for (k, v) in &run.changes {
        *settings = crate::tune::with_value(settings, k, v);
    }
    let name = if req.copy {
        p.id = format!(
            "p{:x}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis())
        );
        p.name = tr!("{} (tuned)", "{} (réglé)", p.name);
        all.push(p.clone());
        p.name.clone()
    } else {
        all[at] = p.clone();
        p.name.clone()
    };
    check_profile(&app, &p)?;
    write_profiles(&app, &all)?;
    run.applied = true;
    crate::tune::save(&app, &run).map_err(failed)?;
    Ok(Json(json!({ "profile": name, "copy": req.copy })))
}

async fn bench_one(State(app): State<St>, UrlPath(id): UrlPath<String>) -> R<Json<Value>> {
    if let Some(r) = app
        .bench
        .current
        .lock()
        .unwrap()
        .clone()
        .filter(|r| r.id == id)
    {
        return Ok(Json(json!(r)));
    }
    let text = std::fs::read_to_string(bench_file(&app, &id)?)
        .map_err(|_| bad(tr!("unknown benchmark", "banc d'essai inconnu")))?;
    serde_json::from_str::<Value>(&text)
        .map(Json)
        .map_err(failed)
}

async fn bench_delete(State(app): State<St>, UrlPath(id): UrlPath<String>) -> R<Json<Value>> {
    std::fs::remove_file(bench_file(&app, &id)?)
        .map_err(|_| bad(tr!("unknown benchmark", "banc d'essai inconnu")))?;
    crate::analyze::remove(&app, "bench", &id);
    Ok(Json(json!({ "deleted": id })))
}

/// The kind of result an analysis is about, and its id, checked.
fn analysis_of(kind: &str, id: &str) -> R<()> {
    if !matches!(kind, "tune" | "bench") || id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(bad(tr!("unexpected analysis", "analyse inattendue")));
    }
    Ok(())
}

/// The model Basalt has loaded now, when it answers.
async fn loaded_model(app: &St) -> Option<String> {
    let h = crate::bench::health(app).await?;
    (h["loaded"].as_bool() == Some(true))
        .then(|| h["model"].as_str().map(str::to_string))
        .flatten()
}

/// The analysis kept for a result, and the model that would write one now.
async fn analysis_get(
    State(app): State<St>,
    UrlPath((kind, id)): UrlPath<(String, String)>,
) -> R<Json<Value>> {
    analysis_of(&kind, &id)?;
    Ok(Json(
        json!({ "saved": crate::analyze::load(&app, &kind, &id), "model": loaded_model(&app).await }),
    ))
}

async fn analysis_delete(
    State(app): State<St>,
    UrlPath((kind, id)): UrlPath<(String, String)>,
) -> R<Json<Value>> {
    analysis_of(&kind, &id)?;
    crate::analyze::remove(&app, &kind, &id);
    Ok(Json(json!({ "deleted": id })))
}

#[derive(Deserialize)]
struct AnalysisAsk {
    /// A follow-up question; empty for the analysis itself, which starts over.
    #[serde(default)]
    question: String,
}

/// Has the loaded model analyse a tuning or a benchmark, or answer a question about it, from facts prepared here.
async fn analysis_ask(
    State(app): State<St>,
    UrlPath((kind, id)): UrlPath<(String, String)>,
    Json(req): Json<AnalysisAsk>,
) -> R<Json<Value>> {
    analysis_of(&kind, &id)?;
    if app.tune.busy() || app.bench.busy() {
        return Err(conflict(tr!(
            "a tuning or a benchmark is running: an analysis now would disturb its measures",
            "un réglage ou un banc d'essai est en cours: une analyse maintenant fausserait ses mesures"
        )));
    }
    let question = req.question.trim().to_string();
    if question.len() > 4000 {
        return Err(bad(tr!(
            "the question is too long",
            "la question est trop longue"
        )));
    }
    let model = loaded_model(&app).await.ok_or_else(|| {
        conflict(tr!(
            "no model is loaded: start a profile first, the analysis is written by the model Basalt runs",
            "aucun modèle n'est chargé: démarrer un profil d'abord, l'analyse est écrite par le modèle que Basalt fait tourner"
        ))
    })?;
    let profiles = {
        let _g = app.profiles_lock.lock().await;
        read_profiles(&app)?
    };
    let live = app.sys.live().await;
    let machine = crate::analyze::Machine {
        gpu: live
            .gpus
            .first()
            .map(|g| g.name.clone())
            .unwrap_or_default(),
        vram_mib: live.gpus.first().map_or(0, |g| g.mem_total_mib),
        ram_mib: live.ram_total_mib,
        cpus: std::thread::available_parallelism().map_or(1, |n| n.get()),
        basalt: app
            .sys
            .basalt_version(&app.basalt_exe())
            .await
            .unwrap_or_default(),
    };
    let log = app.sup.log.lock().unwrap().since(0).lines;
    let digest = if kind == "tune" {
        let run = tune_read(&app, &id)?;
        let mut earlier: Vec<crate::tune::Run> = std::fs::read_dir(crate::tune::dir(&app))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                serde_json::from_str::<crate::tune::Run>(&std::fs::read_to_string(e.path()).ok()?)
                    .ok()
            })
            .filter(|r| {
                r.id != run.id
                    && r.model == run.model
                    && r.started < run.started
                    && r.baseline.is_some()
            })
            .collect();
        earlier.sort_by_key(|r| std::cmp::Reverse(r.started));
        earlier.truncate(4);
        crate::analyze::tune_digest(&machine, &run, &earlier, &profiles, &log)
    } else {
        let text = std::fs::read_to_string(bench_file(&app, &id)?)
            .map_err(|_| bad(tr!("unknown benchmark", "banc d'essai inconnu")))?;
        let run: crate::bench::Run = serde_json::from_str(&text).map_err(failed)?;
        crate::analyze::bench_digest(&machine, &run, &profiles, &log)
    };
    // A question continues the analysis kept; no question starts it over.
    let mut saved = if question.is_empty() {
        crate::analyze::Saved::default()
    } else {
        crate::analyze::load(&app, &kind, &id).ok_or_else(|| {
            bad(tr!(
                "ask for the analysis first",
                "demander l'analyse d'abord"
            ))
        })?
    };
    let answer = crate::analyze::ask(
        &app,
        &model,
        crate::i18n::french(),
        &digest,
        &saved.turns,
        &question,
    )
    .await
    .map_err(|e| ApiErr(StatusCode::BAD_GATEWAY, e))?;
    if !question.is_empty() {
        saved.turns.push(crate::analyze::Turn {
            role: "user".into(),
            content: question,
        });
    }
    saved.turns.push(crate::analyze::Turn {
        role: "assistant".into(),
        content: answer,
    });
    saved.at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    saved.model = model;
    crate::analyze::save(&app, &kind, &id, &saved).map_err(failed)?;
    Ok(Json(
        json!({ "saved": saved, "digest_chars": digest.len() }),
    ))
}

/// The API key to give to the programs that talk to the model (not the control token, unless config.json has no key of its own).
async fn basalt_key(State(app): State<St>) -> Json<Value> {
    Json(json!({ "key": app.basalt_key(), "separate": app.basalt_key() != app.cfg.token }))
}

/// Free arguments reach Basalt's converter only when config.json on the machine allows it.
fn extra_args(app: &St, args: &[String]) -> R<Vec<String>> {
    let args: Vec<String> = args
        .iter()
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty())
        .collect();
    if !args.is_empty() && !app.cfg.allow_converter_args {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            tr!(
                "extra converter arguments are turned off: set \"allow_converter_args\": true in config.json on the machine, then restart",
                "les arguments libres du convertisseur sont désactivés: mettre \"allow_converter_args\": true dans config.json sur la machine, puis redémarrer"
            ),
        ));
    }
    Ok(args)
}

/// Opens a session for the relayed console: the cookie stands for the token there, since a frame sends no header.
async fn console_session(State(app): State<St>) -> R<Response> {
    if app.cfg.console_port == 0 {
        return Err(conflict(tr!(
            "the console relay is disabled (console_port: 0 in config.json)",
            "le relais de la console est désactivé (console_port: 0 dans config.json)"
        )));
    }
    let cookie = format!(
        "{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=43200",
        crate::console::COOKIE,
        app.console.open()
    );
    Ok((
        [(header::SET_COOKIE, cookie)],
        Json(json!({ "port": app.cfg.console_port })),
    )
        .into_response())
}

#[derive(Deserialize)]
struct CloseReq {
    /// The file the application runs from, as the list gives it.
    exe: String,
}

/// Closes an application of the list, by force. Only what the list calls an application: the system's programs,
/// the services and Basalt are refused, since the processes are looked up again by kind.
async fn processes_close(Json(req): Json<CloseReq>) -> R<Json<Value>> {
    let own = std::process::id();
    let done = tokio::task::spawn_blocking(move || crate::procs::close(&req.exe, own))
        .await
        .map_err(failed)?;
    if done.found == 0 {
        return Err(bad(tr!(
            "no application runs from this file any more (or it is not one that can be closed from here)",
            "plus aucune application ne tourne depuis ce fichier (ou ce n'en est pas une qui se ferme d'ici)"
        )));
    }
    Ok(Json(json!(done)))
}

/// The programs in memory, grouped by executable, the heaviest first.
async fn processes() -> Json<Value> {
    let (procs, vram) = tokio::join!(
        tokio::task::spawn_blocking(crate::procs::read),
        sys::process_vram()
    );
    let groups = crate::procs::group(&procs.unwrap_or_default(), std::process::id(), &vram);
    let sum = |kind: &str| -> u64 {
        groups
            .iter()
            .filter(|g| g.kind == kind)
            .map(|g| g.ram_bytes)
            .sum()
    };
    Json(json!({
        "ram": { "basalt": sum("basalt"), "app": sum("app"), "service": sum("service"), "system": sum("system") },
        "vram_known": !vram.is_empty(),
        "groups": groups,
    }))
}

async fn system(State(app): State<St>) -> Json<Value> {
    let exe = app.basalt_exe();
    let (version, latest) = tokio::join!(
        app.sys.basalt_version(&exe),
        app.sys.latest_release(&app.http, &app.cfg.release_repo)
    );
    let a = app.clone();
    let (checks, free) = tokio::task::spawn_blocking(move || {
        (
            sys::prerequisites(&a.cfg.basalt_dir, &a.basalt_exe()),
            sys::free_bytes(&a.cfg.store_dir),
        )
    })
    .await
    .unwrap_or((Vec::new(), None));
    let wanted = app.autostart_profile();
    let chosen = match &wanted {
        Some(w) => profile_named(&app, w).await,
        None => None,
    };
    Json(json!({
        "control_version": env!("CARGO_PKG_VERSION"),
        "basalt_version": version,
        "latest_release": latest,
        "checks": checks,
        "basalt_dir": app.cfg.basalt_dir,
        "store_dir": app.cfg.store_dir,
        "data_dir": app.data_dir,
        "free_bytes": free,
        "listen": app.cfg.listen,
        "api_key_separate": app.basalt_key() != app.cfg.token,
        "allow_code_tests": app.cfg.allow_code_tests,
        "allow_converter_args": app.cfg.allow_converter_args,
        "autostart_profile": wanted,
        "autostart_id": chosen.as_ref().map(|p| p.id.clone()),
        "autostart_name": chosen.map(|p| p.name),
    }))
}

/// Passes a request on to the Basalt server of this machine, with its API key: the model list, load, unload.
async fn basalt_proxy(
    State(app): State<St>,
    method: Method,
    UrlPath(path): UrlPath<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> R<Response> {
    if !Supervisor::answers(&app).await {
        return Err(ApiErr(
            StatusCode::SERVICE_UNAVAILABLE,
            tr!(
                "Basalt is not responding (stopped, or still starting)",
                "Basalt ne répond pas (arrêté, ou encore en démarrage)"
            ),
        ));
    }
    let mut url = app.basalt_url(&format!("/{path}"));
    if let Some(f) = q.get("format") {
        url.push_str(&format!(
            "?format={}",
            f.chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
        ));
    }
    // A load reads tens of GiB from disk: it may take minutes.
    let limit = if method == Method::GET { 20 } else { 900 };
    let mut req = app
        .http
        .request(method, url)
        .bearer_auth(app.basalt_key())
        .timeout(Duration::from_secs(limit));
    if !body.is_empty() {
        let ct = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/json");
        req = req.header("content-type", ct).body(body);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| ApiErr(StatusCode::BAD_GATEWAY, e.to_string()))?;
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| ApiErr(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok((status, [(header::CONTENT_TYPE, ct)], bytes).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_comparison() {
        assert!(same(b"abc", b"abc"));
        assert!(!same(b"abc", b"abd"));
        assert!(!same(b"abc", b"abcd"));
        assert!(!same(b"", b"a"));
    }
}
