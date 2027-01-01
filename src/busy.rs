//! The "busy" state: the machine is kept for something else (a game, say). While it lasts, Basalt is stopped, nothing
//! starts it, and this program answers on Basalt's port so that clients get a clear refusal instead of a dead port.

use crate::{App, St};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde_json::json;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The header that tells a refusal of ours from an answer of Basalt.
pub const HEADER: &str = "x-basalt-control";

type Server = (
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
);

#[derive(Default)]
pub struct Busy {
    on: AtomicBool,
    change: tokio::sync::Mutex<()>,
    server: Mutex<Option<Server>>,
}

/// Its presence is the state: it survives a restart of this program and of the machine.
fn flag(app: &App) -> PathBuf {
    app.data_dir.join("busy")
}

/// What every route of the port answers while busy, in the shape of an OpenAI error; no key is asked for it.
fn refusal() -> Response {
    let body = json!({ "error": {
        "message": tr!(
            "This PC is busy with something else: its models are not available for now. Try again later.",
            "Ce PC est occupé à autre chose: ses modèles ne sont pas disponibles pour l'instant. Réessayer plus tard."
        ),
        "type": "service_unavailable",
        "code": "pc_busy",
    }});
    let mut r = (StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response();
    r.headers_mut()
        .insert(HEADER, HeaderValue::from_static("busy"));
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

impl Busy {
    pub fn is(&self) -> bool {
        self.on.load(Ordering::SeqCst)
    }

    /// Answers on Basalt's port, on the address this program itself listens on.
    async fn serve(&self, app: &App) -> Result<(), String> {
        let host = app
            .cfg
            .listen
            .rsplit_once(':')
            .map_or("127.0.0.1", |(h, _)| h);
        let at = format!("{host}:{}", app.cfg.basalt_port);
        // The port is Basalt's until its process has gone.
        let mut tries = 0;
        let listener = loop {
            match tokio::net::TcpListener::bind(&at).await {
                Ok(l) => break l,
                Err(e) if tries >= 40 => return Err(format!("{at}: {e}")),
                Err(_) => {
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
        };
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, Router::new().fallback(|| async { refusal() }))
                .with_graceful_shutdown(async move {
                    let _ = stopped.await;
                })
                .await;
        });
        *self.server.lock().unwrap() = Some((stop, task));
        Ok(())
    }

    async fn release_port(&self) {
        let server = self.server.lock().unwrap().take();
        if let Some((stop, mut task)) = server {
            let _ = stop.send(());
            // A client that keeps its connection open must not hold the port.
            if tokio::time::timeout(Duration::from_secs(3), &mut task)
                .await
                .is_err()
            {
                task.abort();
                let _ = task.await;
            }
        }
    }

    /// At startup: takes the state back as it was left.
    pub async fn restore(&self, app: &App) {
        if !flag(app).exists() {
            return;
        }
        self.on.store(true, Ordering::SeqCst);
        match self.serve(app).await {
            Ok(()) => println!(
                "busy: Basalt is not started; port {} answers 503",
                app.cfg.basalt_port
            ),
            Err(e) => eprintln!("busy: cannot answer on Basalt's port: {e}"),
        }
    }

    pub async fn set(&self, app: &St, on: bool) -> Result<(), String> {
        let _one = self.change.lock().await;
        if on == self.is() {
            return Ok(());
        }
        if on {
            if app.bench.busy() {
                return Err(tr!(
                    "a benchmark is running: cancel it first",
                    "un banc d'essai est en cours: l'annuler d'abord"
                ));
            }
            if app.tune.busy() {
                return Err(tr!(
                    "a tuning is running: cancel it first",
                    "un réglage est en cours: l'annuler d'abord"
                ));
            }
            std::fs::write(flag(app), "").map_err(|e| e.to_string())?;
            // From here on nothing starts Basalt, whatever happens next.
            self.on.store(true, Ordering::SeqCst);
            app.sup.log.lock().unwrap().push(tr!(
                "=== PC marked busy: Basalt stays stopped ===",
                "=== PC marqué occupé: Basalt reste arrêté ==="
            ));
            app.sup.stop(app).await?;
            self.serve(app).await
        } else {
            match std::fs::remove_file(flag(app)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
                _ => {}
            }
            self.release_port().await;
            self.on.store(false, Ordering::SeqCst);
            app.sup.log.lock().unwrap().push(tr!(
                "=== PC no longer busy ===",
                "=== PC de nouveau disponible ==="
            ));
            autostart(app).await;
            Ok(())
        }
    }
}

/// Starts the profile chosen to start with this program (by id or by name), when there is one and the PC is free.
pub async fn autostart(app: &St) {
    let Some(wanted) = app.autostart_profile() else {
        return;
    };
    let wanted = wanted.as_str();
    if app.busy.is() {
        return;
    }
    let outcome = match crate::api::profile_named(app, wanted).await {
        Some(p) => app.sup.start(app, &p).await.map(|()| p.name),
        None => Err(tr!(
            "no profile has this id or name",
            "aucun profil n'a cet identifiant ou ce nom"
        )),
    };
    let line = match outcome {
        Ok(name) => tr!(
            "=== autostart: \"{}\" ===",
            "=== démarrage automatique: « {} » ===",
            name
        ),
        Err(e) => tr!(
            "=== autostart of \"{}\" failed: {} ===",
            "=== échec du démarrage automatique de « {} »: {} ===",
            wanted,
            e
        ),
    };
    println!("{line}");
    app.sup.log.lock().unwrap().push(line);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_shape() {
        let r = refusal();
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(r.headers()[HEADER], "busy");
    }
}
