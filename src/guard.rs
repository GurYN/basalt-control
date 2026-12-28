//! What a profile may point Basalt at. A setting that names a file, a folder or a program is only accepted inside the
//! model store or the Basalt release, so the control token cannot make Basalt read, write or run something elsewhere.

use crate::App;
use crate::supervisor::Profile;
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

/// The path with its links resolved as far as it exists; None when it climbs with "..".
fn resolved(path: &Path) -> Option<PathBuf> {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        if let Ok(c) = std::fs::canonicalize(at) {
            return Some(rest.iter().rev().fold(c, |p, s| p.join(s)));
        }
        rest.push(at.file_name()?);
        at = at.parent()?;
    }
}

/// True when the path, existing or not, lies under one of the roots.
pub fn inside(roots: &[PathBuf], path: &Path) -> bool {
    let Some(p) = resolved(path) else {
        return false;
    };
    roots
        .iter()
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .any(|r| p.starts_with(r))
}

/// Whether a setting names a file, a folder or a program: by its name, or by the flag table the release ships.
fn takes_path(table: Option<&str>, key: &str) -> bool {
    const KNOWN: [&str; 16] = [
        "model",
        "adapter",
        "ablate",
        "draft-log",
        "draft-vocab",
        "control-vector",
        "control-vector-scaled",
        "kv-disk",
        "expert-profile",
        "expert-profile-save",
        "shared-expert-arena",
        "spec-oracle",
        "tokenizer",
        "image",
        "config",
        "logs",
    ];
    if KNOWN.contains(&key)
        || key.starts_with("dump-")
        || ["-file", "-dir", "-exe", "-path"]
            .iter()
            .any(|e| key.ends_with(e))
    {
        return true;
    }
    let (flag, doc) = (format!("{key}.flag = "), format!("{key}.doc = "));
    table.is_some_and(|t| {
        t.lines().any(|l| {
            l.strip_prefix(&flag).is_some_and(|r| {
                [
                    "value = \"FILE",
                    "value = \"DIR",
                    "value = \"PATH",
                    "path = true",
                ]
                .iter()
                .any(|m| r.contains(m))
            }) || l.strip_prefix(&doc).is_some_and(|r| {
                ["type = \"file", "type = \"path", "type = \"directory"]
                    .iter()
                    .any(|m| r.contains(m))
            })
        })
    })
}

/// The paths a value holds: one, a comma-separated list, or an array; "FILE:SCALE" loses its scale.
fn paths_of(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) => s
            .split(',')
            .map(str::trim)
            .filter(|x| {
                !x.is_empty()
                    && !matches!(
                        x.to_ascii_lowercase().as_str(),
                        "none" | "off" | "on" | "auto" | "default"
                    )
            })
            .map(|x| match x.rsplit_once(':') {
                Some((path, scale)) if scale.trim().parse::<f64>().is_ok() => path.to_string(),
                _ => x.to_string(),
            })
            .collect(),
        Value::Array(a) => a.iter().flat_map(paths_of).collect(),
        _ => Vec::new(),
    }
}

/// Why this profile is refused, or None when every file it names is where it may be.
pub fn refusal(app: &App, p: &Profile) -> Option<String> {
    let release = app.cfg.basalt_dir.clone();
    let anywhere = [app.cfg.store_dir.clone(), release.clone()];
    let packs = [app.cfg.store_dir.clone(), release.join("models")];
    let programs = [release.clone()];
    let table = std::fs::read_to_string(release.join("data").join("flags.toml")).ok();
    // Basalt runs in the release's folder: a relative path is read from there.
    let full = |s: &str| {
        if Path::new(s).is_absolute() {
            PathBuf::from(s)
        } else {
            release.join(s)
        }
    };
    for m in &p.models {
        if !inside(&packs, &full(m.model.trim())) {
            return Some(tr!(
                "profile \"{}\": the model {} is outside the model store ({}) and the release's models folder",
                "profil « {} »: le modèle {} est hors du dossier de modèles ({}) et du dossier models de Basalt",
                p.name,
                m.model,
                app.cfg.store_dir.display()
            ));
        }
    }
    let settings = p
        .models
        .iter()
        .flat_map(|m| m.settings.iter())
        .chain(p.engine.iter())
        .chain(p.server.iter());
    for (key, value) in settings {
        if !takes_path(table.as_deref(), key) {
            continue;
        }
        let roots: &[PathBuf] = if key.ends_with("-exe") {
            &programs
        } else {
            &anywhere
        };
        if let Some(bad) = paths_of(value)
            .into_iter()
            .find(|s| !inside(roots, &full(s)))
        {
            return Some(tr!(
                "profile \"{}\": the setting \"{key}\" names {bad}, outside the folders Basalt may be pointed at from here (the model store and the Basalt release)",
                "profil « {} »: le réglage « {key} » désigne {bad}, hors des dossiers vers lesquels Basalt peut être dirigé d'ici (le dossier de modèles et celui de Basalt)",
                p.name
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn paths_stay_inside_their_roots() {
        let base = std::env::temp_dir().join(format!("bc-guard-{}", std::process::id()));
        let store = base.join("store");
        std::fs::create_dir_all(store.join("sub")).unwrap();
        let roots = [store.clone()];
        assert!(inside(&roots, &store.join("sub").join("a.basalt")));
        assert!(inside(
            &roots,
            &store.join("not").join("there").join("yet.log")
        ));
        assert!(!inside(&roots, &base.join("elsewhere.txt")));
        assert!(!inside(&roots, &store.join("..").join("elsewhere.txt")));
        assert!(!inside(&roots, Path::new("relative.txt")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn settings_that_name_files() {
        assert!(takes_path(None, "vision-exe"));
        assert!(takes_path(None, "chat-template-file"));
        assert!(takes_path(None, "dump-routing"));
        assert!(!takes_path(None, "max-context"));
        assert!(!takes_path(None, "conversation-cache-disk-mib"));
        let table = "ple-io.flag = {value = \"direct|ram\", type = \"string\"}\nnew-thing.flag = {value = \"FILE\", type = \"string\"}\nother.doc = {type = \"directory\", text = \"x\"}";
        assert!(takes_path(Some(table), "new-thing"));
        assert!(takes_path(Some(table), "other"));
        assert!(!takes_path(Some(table), "ple-io"));
        assert_eq!(paths_of(&json!("a.bin:0.5, b.bin")), ["a.bin", "b.bin"]);
        assert_eq!(paths_of(&json!("C:\\x\\v.bin:2")), ["C:\\x\\v.bin"]);
        assert_eq!(paths_of(&json!(["none", "x.txt"])), ["x.txt"]);
        assert!(paths_of(&json!(true)).is_empty());
    }
}
