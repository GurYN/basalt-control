//! An analysis of a tuning or a benchmark, asked for by the user and written by the model Basalt has loaded. The
//! facts are prepared here, as tables the model only has to read: it is asked to interpret them, never to compute.

use crate::St;
use crate::bench::name_of;
use crate::supervisor::Profile;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Serialize, Deserialize, Clone)]
pub struct Turn {
    /// "user" or "assistant".
    pub role: String,
    pub content: String,
}

/// What is kept of an analysis: the answers and the follow-up questions, not the tables they were drawn from.
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Saved {
    pub at: u64,
    pub model: String,
    pub turns: Vec<Turn>,
}

pub fn file(app: &St, kind: &str, id: &str) -> PathBuf {
    app.data_dir
        .join("analysis")
        .join(format!("{kind}-{id}.json"))
}

pub fn load(app: &St, kind: &str, id: &str) -> Option<Saved> {
    serde_json::from_str(&std::fs::read_to_string(file(app, kind, id)).ok()?).ok()
}

pub fn save(app: &St, kind: &str, id: &str, s: &Saved) -> std::io::Result<()> {
    let path = file(app, kind, id);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, serde_json::to_string_pretty(s).unwrap_or_default())
}

pub fn remove(app: &St, kind: &str, id: &str) {
    let _ = std::fs::remove_file(file(app, kind, id));
}

/// A moment as "2027-01-01 10:48 UTC".
fn when(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let (h, m) = ((secs % 86400) / 3600, (secs % 3600) / 60);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(mo <= 2);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02} UTC")
}

fn num(x: Option<f64>) -> String {
    match x {
        Some(v) if v >= 100.0 => format!("{v:.0}"),
        Some(v) => format!("{v:.1}"),
        None => "-".into(),
    }
}

fn pct(ratio: Option<f64>) -> String {
    ratio.map_or("-".into(), |r| format!("{:+.1} %", (r - 1.0) * 100.0))
}

fn gib(mib: Option<u64>) -> String {
    mib.map_or("-".into(), |m| format!("{:.1}", m as f64 / 1024.0))
}

fn shown(v: &Value) -> String {
    match v {
        Value::Null => "default".into(),
        Value::Bool(true) => "on".into(),
        Value::Bool(false) => "off".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn settings_line(s: &Map<String, Value>) -> String {
    if s.is_empty() {
        return "(none: Basalt defaults)".into();
    }
    s.iter()
        .map(|(k, v)| format!("{k}={}", shown(v)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The settings of a model in a profile as it is now, by profile id and model name.
fn settings_of<'a>(
    profiles: &'a [Profile],
    id: &str,
    model: &str,
) -> Option<(&'a Profile, &'a Map<String, Value>)> {
    let p = profiles.iter().find(|p| p.id == id)?;
    let m = p
        .models
        .iter()
        .find(|m| name_of(m) == model)
        .or_else(|| p.models.first())?;
    Some((p, &m.settings))
}

/// The settings a benchmark column was measured with: those recorded with the run (true), or failing that those
/// of the profile as it is now (false).
fn measured_settings<'a>(
    c: &'a crate::bench::Column,
    profiles: &'a [Profile],
) -> Option<(&'a Map<String, Value>, bool)> {
    c.settings
        .as_ref()
        .map(|s| (s, true))
        .or_else(|| settings_of(profiles, &c.profile_id, &c.model).map(|x| (x.1, false)))
}

/// The machine and the engine, in a few lines.
pub struct Machine {
    pub gpu: String,
    pub vram_mib: u64,
    pub ram_mib: u64,
    pub cpus: usize,
    pub basalt: String,
}

fn machine_lines(m: &Machine) -> String {
    format!(
        "Machine: {} with {:.0} GiB of VRAM, {:.0} GiB of RAM, {} logical processors. Engine: Basalt {}.\n",
        if m.gpu.is_empty() {
            "unknown GPU"
        } else {
            &m.gpu
        },
        m.vram_mib as f64 / 1024.0,
        m.ram_mib as f64 / 1024.0,
        m.cpus,
        if m.basalt.is_empty() {
            "(version unknown)"
        } else {
            &m.basalt
        }
    )
}

/// The lines of the engine's start-up log that say how memory was shared out, and its warnings.
pub fn log_facts(lines: &[String]) -> Vec<String> {
    let mut out: Vec<String> = lines
        .iter()
        .filter(|l| {
            let low = l.to_ascii_lowercase();
            low.contains("warning")
                || low.contains("] auto ")
                || low.contains("] ram ")
                || low.contains("] kv ")
                || low.contains("] placed ")
                || low.contains("] loaded ")
                || low.contains("experts on ssd")
        })
        .filter(|l| !l.contains("AVX-512") && !l.contains("Host check"))
        .map(|l| l.chars().take(240).collect())
        .collect();
    let skip = out.len().saturating_sub(16);
    out.drain(..skip);
    out
}

fn one_tuning(out: &mut String, r: &crate::tune::Run, full: bool) {
    let _ = writeln!(
        out,
        "Tuning of {} · profile \"{}\" · model {} · {} measures per value · writing counts for {:.0} % of the score, reading for the rest · {} starts of Basalt{}",
        when(r.started),
        r.profile,
        r.model,
        r.repeats,
        r.decode_weight * 100.0,
        if r.starts > 0 {
            r.starts
        } else {
            r.trials.len() + 1
        },
        if r.custom_tests {
            " · custom test requests"
        } else {
            ""
        }
    );
    match r.noise_pct {
        Some(n) => {
            let _ = writeln!(
                out,
                "Noise: the measures of the unchanged profile spread over {n:.1} %. Threshold to keep a value: {:.1} %{}.",
                r.threshold_pct,
                if r.starts > 0 {
                    ", on two measures (the second right after what is kept)"
                } else {
                    ", on one measure only (older method: small gains are unreliable)"
                }
            );
        }
        None => {
            let _ = writeln!(
                out,
                "Noise: not measured. Threshold: {:.1} %.",
                r.threshold_pct
            );
        }
    }
    if full {
        let _ = writeln!(
            out,
            "\nSpeeds in tokens per second. Each value is tried on top of the values kept above it."
        );
        let _ = writeln!(
            out,
            "| setting | value | writing | rewriting code | reading | VRAM GiB | RAM GiB | vs kept (1st measure) | vs kept (2nd measure) | verdict |"
        );
        let _ = writeln!(out, "|---|---|---|---|---|---|---|---|---|---|");
        if let Some(b) = &r.baseline {
            let _ = writeln!(
                out,
                "| profile as it is | | {} | {} | {} | {} | {} | | | reference |",
                num(b.decode_tok_s),
                num(b.code_tok_s),
                num(b.prompt_tok_s),
                gib(b.vram_mib),
                gib(b.ram_mib)
            );
        }
        for t in &r.trials {
            let verdict = if let Some(e) = &t.error {
                format!("failed: {}", e.chars().take(140).collect::<String>())
            } else if t.kept {
                "kept".into()
            } else if t.again.is_some() {
                "not confirmed by the second measure".into()
            } else {
                "no gain".into()
            };
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                t.key,
                shown(&t.value),
                num(t.decode_tok_s),
                num(t.code_tok_s),
                num(t.prompt_tok_s),
                gib(t.vram_mib),
                gib(t.ram_mib),
                pct(t.over_best),
                pct(t.again),
                verdict
            );
        }
    }
    if r.changes.is_empty() {
        let _ = writeln!(out, "Result: nothing beat the profile as it is.");
    } else {
        let list: Vec<String> = r
            .changes
            .iter()
            .map(|(k, v)| {
                format!(
                    "{k}: {} -> {}",
                    r.before.get(k).map_or("default".into(), shown),
                    shown(v)
                )
            })
            .collect();
        let _ = writeln!(
            out,
            "Suggested changes: {}.{}",
            list.join("; "),
            if r.applied {
                " Applied to the profile."
            } else {
                ""
            }
        );
    }
    if let Some(c) = &r.confirm {
        let _ = writeln!(
            out,
            "Final check (both measured again, one right after the other): writing {} -> {}, rewriting code {} -> {}, reading {} -> {}, RAM in use {} -> {} GiB; overall {} ({}).",
            num(c.before.decode_tok_s),
            num(c.after.decode_tok_s),
            num(c.before.code_tok_s),
            num(c.after.code_tok_s),
            num(c.before.prompt_tok_s),
            num(c.after.prompt_tok_s),
            gib(c.before.ram_mib),
            gib(c.after.ram_mib),
            c.gain_pct.map_or("-".into(), |g| format!("{g:+.1} %")),
            if c.confirmed {
                "confirmed"
            } else {
                "not confirmed"
            }
        );
    }
}

/// The facts of a tuning: the run in full, the profile as it is now, the earlier tunings of the same model.
pub fn tune_digest(
    m: &Machine,
    r: &crate::tune::Run,
    earlier: &[crate::tune::Run],
    profiles: &[Profile],
    log: &[String],
) -> String {
    let mut out = machine_lines(m);
    out.push_str("\n## The tuning to analyse\n");
    one_tuning(&mut out, r, true);
    if let Some(s) = &r.settings {
        let _ = writeln!(
            out,
            "\nSettings of this model when the tuning started: {}",
            settings_line(s)
        );
    }
    if let Some((p, s)) = settings_of(profiles, &r.profile_id, &r.model) {
        let _ = writeln!(
            out,
            "{}Settings of this model in profile \"{}\" as it is NOW (the profile may have been edited since the tuning): {}",
            if r.settings.is_some() { "" } else { "\n" },
            p.name,
            settings_line(s)
        );
        if !p.engine.is_empty() {
            let _ = writeln!(
                out,
                "Engine-wide settings of the profile: {}",
                settings_line(&p.engine)
            );
        }
    }
    if !earlier.is_empty() {
        out.push_str("\n## Earlier tunings of the same model (most recent first)\n");
        for e in earlier {
            one_tuning(&mut out, e, false);
            let near: Vec<String> = e
                .trials
                .iter()
                .filter(|t| t.error.is_none() && t.over_best.is_some_and(|o| o > 1.02 || o < 0.97))
                .take(14)
                .map(|t| {
                    format!(
                        "{}={} {}{}",
                        t.key,
                        shown(&t.value),
                        pct(t.over_best),
                        if t.kept { " kept" } else { "" }
                    )
                })
                .collect();
            if !near.is_empty() {
                let _ = writeln!(
                    out,
                    "Values that moved the score by more than about 2-3 % there: {}.",
                    near.join("; ")
                );
            }
            out.push('\n');
        }
    }
    log_section(&mut out, log);
    out
}

fn log_section(out: &mut String, log: &[String]) {
    let facts = log_facts(log);
    if !facts.is_empty() {
        out.push_str("\n## Lines of the engine's log about memory (from the model loaded now, which may not be the one measured)\n");
        out.push_str("How to read them: \"placed\" lines say where the weights went (cuda0 = the card's VRAM, ram = the copy of the experts in RAM, n-gram table = the table that ple-io=ram holds in RAM); \"N experts on SSD\" are experts that fit neither on the card nor in RAM and are read from the disk while generating; \"kv a/b\" is the conversation memory in use over what the context would take when full.\n");
        for l in facts {
            let _ = writeln!(out, "- {l}");
        }
    }
}

/// The facts of a benchmark: for each profile its settings and, by group of requests, pass rate and speeds.
pub fn bench_digest(
    m: &Machine,
    r: &crate::bench::Run,
    profiles: &[Profile],
    log: &[String],
) -> String {
    let mut out = machine_lines(m);
    let _ = writeln!(
        out,
        "\n## The benchmark to analyse\nRun of {} · {} requests sent to each profile, one profile after the other, at temperature 0{}.",
        when(r.started),
        r.tasks.len(),
        if r.run_tests {
            "; the code of the answers was run against its tests"
        } else {
            "; the code of the answers was NOT run (speed only for code)"
        }
    );
    // Groups of requests, in the order they first appear.
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (i, t) in r.tasks.iter().enumerate() {
        let name = t
            .suite
            .clone()
            .unwrap_or_else(|| format!("built-in: {}", t.title));
        match groups.iter_mut().find(|g| g.0 == name) {
            Some(g) => g.1.push(i),
            None => groups.push((name, vec![i])),
        }
    }
    for c in &r.columns {
        let _ = writeln!(out, "\n### Profile \"{}\" · model {}", c.profile, c.model);
        if let Some(e) = &c.error {
            let _ = writeln!(out, "Failed: {e}");
            continue;
        }
        match measured_settings(c, profiles) {
            Some((s, true)) => {
                let _ = writeln!(
                    out,
                    "Settings of the model during the run: {}",
                    settings_line(s)
                );
            }
            Some((s, false)) => {
                let _ = writeln!(
                    out,
                    "Settings of the model as the profile has them NOW (this run did not record them: the profile may have been edited since, so they may not be what was measured): {}",
                    settings_line(s)
                );
            }
            None => {}
        }
        if let Some(l) = c.load_seconds {
            let _ = writeln!(out, "Loaded in {l:.0} s.");
        }
        let _ = writeln!(
            out,
            "| group | requests | passed | tok/s written | s per request | share of thinking | drafts accepted |"
        );
        let _ = writeln!(out, "|---|---|---|---|---|---|---|");
        for (name, idx) in &groups {
            let (
                mut n,
                mut tested,
                mut ok,
                mut tok,
                mut sec,
                mut wall,
                mut think,
                mut acc,
                mut accn,
                mut cut,
            ) = (0, 0, 0, 0u64, 0.0, 0.0, 0u64, 0.0, 0, 0);
            for i in idx {
                let Some(x) = c.cells.get(*i).filter(|x| x.error.is_none()) else {
                    continue;
                };
                n += 1;
                if let (Some(a), Some(b)) = (x.tests_ok, x.tests_total) {
                    tested += 1;
                    if a == b {
                        ok += 1;
                    }
                }
                wall += x.seconds;
                think += x.thinking_tokens;
                if let Some(s) = x.tok_s.filter(|s| *s > 0.0) {
                    tok += x.output_tokens;
                    sec += x.output_tokens as f64 / s;
                }
                if let Some(a) = x.draft_accept_pct {
                    acc += a;
                    accn += 1;
                }
                if x.finish == "length" {
                    cut += 1;
                }
            }
            let _ = writeln!(
                out,
                "| {} | {}{} | {} | {} | {} | {} | {} |",
                name,
                n,
                if cut > 0 {
                    format!(" ({cut} cut at the token limit)")
                } else {
                    String::new()
                },
                if tested > 0 {
                    format!("{ok}/{tested}")
                } else {
                    "-".into()
                },
                if sec > 0.0 {
                    format!("{:.0}", tok as f64 / sec)
                } else {
                    "-".into()
                },
                if n > 0 {
                    format!("{:.2}", wall / n as f64)
                } else {
                    "-".into()
                },
                if tok > 0 {
                    format!("{:.0} %", 100.0 * think as f64 / tok as f64)
                } else {
                    "-".into()
                },
                if accn > 0 {
                    format!("{:.0} %", acc / accn as f64)
                } else {
                    "-".into()
                }
            );
        }
    }
    // What differs between the profiles: settings, answers, and the problems only some of them pass.
    let good: Vec<&crate::bench::Column> = r.columns.iter().filter(|c| c.error.is_none()).collect();
    if good.len() > 1 {
        out.push_str("\n### Between the profiles\n");
        for (a, ca) in good.iter().enumerate() {
            for cb in good.iter().skip(a + 1) {
                let (mut both, mut same) = (0, 0);
                for (x, y) in ca.cells.iter().zip(&cb.cells) {
                    if x.error.is_none() && y.error.is_none() {
                        both += 1;
                        if x.answer == y.answer {
                            same += 1;
                        }
                    }
                }
                let _ = writeln!(
                    out,
                    "\"{}\" and \"{}\": the same answer, character for character, on {same} of {both} requests.",
                    ca.profile, cb.profile
                );
                let (sa, sb) = (
                    measured_settings(ca, profiles),
                    measured_settings(cb, profiles),
                );
                if let (Some((sa, ka)), Some((sb, kb))) = (sa, sb) {
                    if !(ka && kb) {
                        out.push_str("The settings of this run were not recorded: the comparison below uses the profiles as they are NOW and may not be what was measured.\n");
                    }
                    let mut keys: Vec<&String> = sa.keys().chain(sb.keys()).collect();
                    keys.sort();
                    keys.dedup();
                    let diff: Vec<String> = keys
                        .into_iter()
                        .filter(|k| sa.get(*k) != sb.get(*k))
                        .map(|k| {
                            format!(
                                "{k}: {} vs {}",
                                sa.get(k).map_or("default".into(), shown),
                                sb.get(k).map_or("default".into(), shown)
                            )
                        })
                        .collect();
                    let _ = writeln!(
                        out,
                        "Settings that differ (first vs second): {}.",
                        if diff.is_empty() {
                            "none".into()
                        } else {
                            diff.join("; ")
                        }
                    );
                }
            }
        }
        let mixed: Vec<String> = r
            .tasks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| {
                let marks: Vec<Option<bool>> = good
                    .iter()
                    .map(|c| {
                        c.cells
                            .get(i)
                            .and_then(|x| Some(x.tests_ok? == x.tests_total?))
                    })
                    .collect();
                let known: Vec<bool> = marks.iter().flatten().copied().collect();
                (known.len() > 1 && known.iter().any(|k| *k) && known.iter().any(|k| !*k)).then(
                    || {
                        format!(
                            "{} ({})",
                            t.title,
                            marks
                                .iter()
                                .map(|m| match m {
                                    Some(true) => "pass",
                                    Some(false) => "fail",
                                    None => "-",
                                })
                                .collect::<Vec<_>>()
                                .join("/")
                        )
                    },
                )
            })
            .take(30)
            .collect();
        let _ = writeln!(
            out,
            "Problems passed by some profiles only, in the order of the profiles: {}.",
            if mixed.is_empty() {
                "none".into()
            } else {
                mixed.join("; ")
            }
        );
    }
    log_section(&mut out, log);
    out
}

/// What the model is told before the facts.
pub fn system(french: bool) -> String {
    format!(
        "You analyse measurements of a local LLM inference engine (Basalt) for the person who owns the machine. \
You are given facts prepared by the control panel: tables of speeds, settings, earlier runs and a few log lines. \
Rules:\n\
- Use only the figures you are given, and quote them. Never invent a figure, a setting or a cause.\n\
- Separate what is measured from what is only a lead: a cause the figures suggest without proving it must be called a lead.\n\
- A gap smaller than the stated noise or threshold is not a difference. A value \"not confirmed by the second measure\" is noise, not a gain.\n\
- A pass rate over a handful of problems is not a ranking: give the counts, and say when a gap of a few problems can be chance.\n\
- Two profiles that do not give the same answers were not running the same text: say so before comparing their quality.\n\
- Watch the memory: RAM and VRAM close to the machine's total, experts left on the SSD, a setting that trades one speed for another.\n\
- A value \"not confirmed\" was already measured twice: do not propose to measure it again.\n\
- Do not propose to give up a capability (a shorter context, vision off, fewer models) unless the figures show what it costs.\n\
- Settings marked as read NOW may have been edited since the run: do not conclude from them that two profiles were identical.\n\
- End with at most three concrete next steps, each naming the setting and the value.\n\
Write for someone who has not seen the tables: plain sentences, short paragraphs, at most two small Markdown tables, no more than about 350 words. \
Answer in {}.",
        if french { "French" } else { "English" }
    )
}

/// Asks the loaded model; the whole answer, thinking left out.
pub async fn ask(
    app: &St,
    model: &str,
    french: bool,
    digest: &str,
    turns: &[Turn],
    question: &str,
) -> Result<String, String> {
    let mut messages = vec![
        json!({ "role": "system", "content": system(french) }),
        json!({ "role": "user", "content": format!("{digest}\n\nAnalyse these results.") }),
    ];
    for t in turns {
        messages.push(json!({ "role": t.role, "content": t.content }));
    }
    if !question.is_empty() {
        messages.push(json!({ "role": "user", "content": question }));
    }
    let body =
        json!({ "model": model, "max_tokens": 6000, "temperature": 0.2, "messages": messages });
    let v: Value = app
        .http
        .post(app.basalt_url("/v1/chat/completions"))
        .bearer_auth(app.basalt_key())
        .timeout(Duration::from_secs(900))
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
    let text = v["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    if text.is_empty() {
        return Err(tr!(
            "the model gave no answer (it may have spent all its tokens thinking)",
            "le modèle n'a rien répondu (il a peut-être dépensé tous ses tokens à réfléchir)"
        ));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_lines_kept() {
        let lines: Vec<String> = [
            "[server] warning: full AVX-512 expert support is unavailable",
            "[server] auto     ram-experts=5.8GB pool=23",
            "[server] ram      floor 4.5 GiB of 10.2 GiB free",
            "[server] warning: 588 experts on SSD (1.0 GiB)",
            "[server] listening on 8080",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let f = log_facts(&lines);
        assert_eq!(f.len(), 3);
        assert!(f[2].contains("588 experts"));
    }

    #[test]
    fn figures_as_text() {
        assert_eq!(when(1_798_800_500), "2027-01-01 10:48 UTC");
        assert_eq!(when(951_782_400), "2000-02-29 00:00 UTC");
        assert_eq!(num(Some(196.4)), "196");
        assert_eq!(num(Some(43.94)), "43.9");
        assert_eq!(pct(Some(1.105)), "+10.5 %");
        assert_eq!(pct(Some(0.98)), "-2.0 %");
        assert_eq!(shown(&Value::Null), "default");
        assert_eq!(shown(&json!("auto:8192")), "auto:8192");
        assert!(system(true).ends_with("French."));
    }
}
