//! A comparison of profiles on the same requests: each profile is started in turn and answers the same requests at
//! temperature 0 (a long-answer speed test, a request of the user's own, public benchmarks). The run keeps the speed
//! Basalt reports, the answer, and for a benchmark problem whether its checks pass. One run at a time; the profile that was running before is started again at the end.

use crate::St;
use crate::supervisor::{Phase, Profile, Supervisor};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub struct Task {
    pub id: &'static str,
    pub title: &'static str,
    pub max_tokens: u64,
    pub prompt: &'static str,
    /// A Python script that imports the answer's code as "sol" and prints "passed total" on its last line.
    pub test: Option<&'static str>,
}

pub fn tasks() -> Vec<Task> {
    vec![Task {
        id: "long",
        title: crate::i18n::pick(
            "Long-answer speed test (a complete command-line program)",
            "Test de vitesse sur réponse longue (un programme complet en ligne de commande)",
        ),
        max_tokens: 12000,
        prompt: r#"Write a complete, runnable Python 3 command-line todo manager in a single file using only the standard library: argparse subcommands add, list, done, remove and stats; tasks stored in a JSON file given by --file (default todo.json) with id, title, priority (low/medium/high), created timestamp and done flag; list supports --all and --priority filters and sorts by priority then id; clear error messages and exit codes; type hints and docstrings. Return only one Python code block."#,
        test: None,
    }]
}

#[derive(Serialize, Deserialize, Clone)]
pub struct TaskView {
    pub id: String,
    pub title: String,
    pub prompt: String,
    pub has_test: bool,
    /// The public benchmark this problem belongs to; none for the built-in tasks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suite: Option<String>,
}

/// One request of a run, with what checks its answer.
pub struct Job {
    pub view: TaskView,
    pub max_tokens: u64,
    /// The script that prints "passed total".
    pub test: Option<String>,
    /// Lines put before the answer's code (the imports of the problem statement).
    pub prelude: String,
    /// The benchmark's own test code, written beside as plus.py for the script to run.
    pub plus: Option<String>,
    /// A tool-calling problem: the messages and tools sent instead of the prompt, and what the calls are checked against (case.json).
    pub tools: Option<ToolCase>,
}

pub struct ToolCase {
    pub messages: Value,
    pub tools: Value,
    pub case: String,
}

impl Job {
    /// A request made of a prompt, with its test script if any.
    pub fn plain(view: TaskView, max_tokens: u64, test: Option<String>) -> Job {
        Job {
            view,
            max_tokens,
            test,
            prelude: String::new(),
            plus: None,
            tools: None,
        }
    }
}

/// The checker of tool calls, after the rules of the Berkeley Function Calling Leaderboard.
const BFCL_CHECK: &str = include_str!("bfcl_check.py");
const BFCL_RAW: &str = "https://raw.githubusercontent.com/ShishirPatil/gorilla/6ea57973c7a6097fd7c5915698c54c17c5b1b6c8/berkeley-function-call-leaderboard/bfcl_eval/data";
/// The single-turn categories checked on the calls alone: (file name, title, has expected calls).
fn bfcl_cats() -> [(&'static str, &'static str, bool); 5] {
    [
        (
            "simple_python",
            crate::i18n::pick(
                "BFCL v4 · one tool, one call",
                "BFCL v4 · un outil, un appel",
            ),
            true,
        ),
        (
            "multiple",
            crate::i18n::pick(
                "BFCL v4 · choose among several tools",
                "BFCL v4 · choisir parmi plusieurs outils",
            ),
            true,
        ),
        (
            "parallel",
            crate::i18n::pick(
                "BFCL v4 · several calls to the same tool",
                "BFCL v4 · plusieurs appels du même outil",
            ),
            true,
        ),
        (
            "parallel_multiple",
            crate::i18n::pick(
                "BFCL v4 · several calls, several tools",
                "BFCL v4 · plusieurs appels, plusieurs outils",
            ),
            true,
        ),
        (
            "irrelevance",
            crate::i18n::pick(
                "BFCL v4 · no tool fits (do not call)",
                "BFCL v4 · aucun outil ne convient (ne pas appeler)",
            ),
            false,
        ),
    ]
}

#[derive(Serialize, Deserialize)]
pub struct ToolProblem {
    pub id: String,
    pub category: String,
    pub messages: Value,
    pub functions: Value,
    pub truth: Value,
}

/// BFCL's type names as JSON schema ones.
fn schema_type(t: &str) -> &'static str {
    match t {
        "integer" | "byte" | "short" | "long" | "Bigint" => "integer",
        "number" | "float" | "double" => "number",
        "boolean" | "bool" => "boolean",
        "array" | "list" | "tuple" | "ArrayList" | "Array" | "Queue" | "Stack" => "array",
        "dict" | "object" | "HashMap" | "Hashtable" => "object",
        _ => "string",
    }
}

/// Rewrites the properties of a BFCL function for an OpenAI-style tool, as BFCL does for such models.
fn cast_props(props: &mut Value) {
    let Some(map) = props.as_object_mut() else {
        return;
    };
    for v in map.values_mut() {
        let t = v["type"].as_str().unwrap_or("string").to_string();
        if t == "float" {
            v["format"] = json!("float");
            v["description"] = json!(format!(
                "{} This is a float type value.",
                v["description"].as_str().unwrap_or("")
            ));
        }
        v["type"] = json!(schema_type(&t));
        if v.get("properties").is_some() {
            cast_props(&mut v["properties"]);
        } else if v.get("items").is_some_and(|i| i.is_object()) {
            let it = &mut v["items"];
            it["type"] = json!(schema_type(it["type"].as_str().unwrap_or("string")));
            if it.get("properties").is_some() {
                cast_props(&mut it["properties"]);
            } else if it.get("items").is_some_and(|i| i.is_object()) {
                let inner = &mut it["items"];
                inner["type"] = json!(schema_type(inner["type"].as_str().unwrap_or("string")));
            }
        }
    }
}

/// The tools of a BFCL problem as the chat API takes them: no dot in a name, JSON schema types.
fn tools_of(functions: &Value) -> Value {
    functions
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| {
            let mut params = f["parameters"].clone();
            params["type"] = json!("object");
            cast_props(&mut params["properties"]);
            json!({ "type": "function", "function": { "name": f["name"].as_str().unwrap_or("").replace('.', "_"), "description": f["description"], "parameters": params } })
        })
        .collect()
}

async fn bfcl_lines(app: &St, path: &str) -> Result<Vec<Value>, String> {
    let r = app
        .http
        .get(format!("{BFCL_RAW}/{path}"))
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(tr!(
            "GitHub answered {} for {path}",
            "GitHub a répondu {} pour {path}",
            r.status()
        ));
    }
    let text = r.text().await.map_err(|e| e.to_string())?;
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).map_err(|e| format!("{path}: {e}")))
        .collect()
}

/// Reads the BFCL categories from its repository into the data folder; the number of problems kept.
async fn fetch_bfcl(app: &St) -> Result<usize, String> {
    let mut lines = String::new();
    let mut n = 0;
    for (cat, _, has_truth) in bfcl_cats() {
        let questions = bfcl_lines(app, &format!("BFCL_v4_{cat}.json")).await?;
        let truths = if has_truth {
            bfcl_lines(app, &format!("possible_answer/BFCL_v4_{cat}.json")).await?
        } else {
            Vec::new()
        };
        for q in questions {
            let id = q["id"]
                .as_str()
                .ok_or_else(|| {
                    tr!(
                        "BFCL problem without an id",
                        "problème BFCL sans identifiant"
                    )
                })?
                .to_string();
            let truth = truths
                .iter()
                .find(|t| t["id"] == q["id"])
                .map(|t| t["ground_truth"].clone())
                .unwrap_or(json!([]));
            if has_truth && truth.as_array().is_none_or(|t| t.is_empty()) {
                return Err(tr!(
                    "{id}: no expected calls in the suite",
                    "{id}: pas d'appels attendus dans le jeu"
                ));
            }
            let p = ToolProblem {
                id,
                category: cat.to_string(),
                messages: q["question"][0].clone(),
                functions: q["function"].clone(),
                truth,
            };
            lines.push_str(&serde_json::to_string(&p).map_err(|e| e.to_string())?);
            lines.push('\n');
            n += 1;
        }
    }
    keep(app, "bfcl", &lines)?;
    Ok(n)
}

/// The requests of BFCL kept on disk, at most `limit` per category.
fn bfcl_jobs(app: &St, limit: Option<usize>) -> Vec<Job> {
    let all: Vec<ToolProblem> = suite_text(app, "bfcl")
        .map(|t| {
            t.lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        })
        .unwrap_or_default();
    let mut jobs = Vec::new();
    for (cat, title, _) in bfcl_cats() {
        for p in all
            .iter()
            .filter(|p| p.category == cat)
            .take(limit.unwrap_or(usize::MAX))
        {
            let question = p
                .messages
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m["content"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let names = p
                .functions
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f["name"].as_str())
                .collect::<Vec<_>>()
                .join(", ");
            jobs.push(Job {
                view: TaskView { id: p.id.clone(), title: p.id.clone(), prompt: tr!("{question}\n\nTools offered: {names}\nExpected calls: {}", "{question}\n\nOutils proposés: {names}\nAppels attendus: {}", p.truth), has_test: true, suite: Some(title.to_string()) },
                max_tokens: 4000,
                test: Some(BFCL_CHECK.to_string()),
                prelude: String::new(),
                plus: None,
                tools: Some(ToolCase { messages: p.messages.clone(), tools: tools_of(&p.functions), case: json!({ "category": p.category, "functions": p.functions, "truth": p.truth }).to_string() }),
            });
        }
    }
    jobs
}

/// A public benchmark of Python problems with tests, read from the Hugging Face dataset server and kept in the data folder.
pub struct Suite {
    pub id: &'static str,
    pub title: &'static str,
    pub dataset: &'static str,
    pub problems: usize,
    /// SHA-256 of the set as this program writes it. The tests of a code benchmark are run as Python: a set that is
    /// not the one this version was checked with (2026-12-27) is refused, at download and at use.
    pub sha256: &'static str,
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Writes a downloaded set, once it is the one expected.
fn keep(app: &St, id: &str, lines: &str) -> Result<(), String> {
    let want = suites()
        .into_iter()
        .find(|s| s.id == id)
        .map(|s| s.sha256)
        .unwrap_or("");
    let got = sha256_hex(lines);
    if got != want {
        return Err(tr!(
            "the downloaded set is not the one this version was checked with (its source may have been updated): not kept. Look for a newer Basalt Control. SHA-256 received: {got}",
            "le jeu téléchargé n'est pas celui avec lequel cette version a été vérifiée (sa source a pu être mise à jour): non conservé. Chercher une version plus récente de Basalt Control. SHA-256 reçu: {got}"
        ));
    }
    let path = suite_file(app, id);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, lines).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

/// The set on disk, when it is the expected one.
fn suite_text(app: &St, id: &str) -> Option<String> {
    let text = std::fs::read_to_string(suite_file(app, id)).ok()?;
    let want = suites().into_iter().find(|s| s.id == id)?.sha256;
    (sha256_hex(&text) == want).then_some(text)
}

/// Problems whose own reference solution fails its tests on this kind of machine (checked on Windows with Python 3.14 on 2026-12-27:
/// a test that calls the answer wrongly, a result that depends on the platform's float and object sizes). No model can pass them: left out.
const UNUSABLE: [&str; 3] = ["HumanEval/32", "Mbpp/590", "Mbpp/596"];

pub fn suites() -> [Suite; 3] {
    [
        Suite {
            id: "humanevalplus",
            title: "HumanEval+ (EvalPlus)",
            dataset: "evalplus/humanevalplus",
            problems: 163,
            sha256: "807b1cdd1c9ecd487b788cb57027cebd1540e88676efc5c5a963523ee66300d2",
        },
        Suite {
            id: "mbppplus",
            title: "MBPP+ (EvalPlus)",
            dataset: "evalplus/mbppplus",
            problems: 376,
            sha256: "98fe5454850a3700b1baf328c52120d2bc1a36116723b60881803668125655c1",
        },
        Suite {
            id: "bfcl",
            title: crate::i18n::pick("BFCL v4 (tool calls)", "BFCL v4 (appels d'outils)"),
            dataset: "ShishirPatil/gorilla",
            problems: 1240,
            sha256: "7a9cf9861365c92880044e3467c2ed528f76cbc0d9a5e6ca891daa9a2f030ad6",
        },
    ]
}

#[derive(Serialize, Deserialize)]
pub struct Problem {
    pub id: String,
    pub prompt: String,
    pub prelude: String,
    /// The function the tests call, for a test that defines check(candidate); empty when the test calls it by name.
    pub entry: String,
    pub plus: String,
}

pub fn suite_file(app: &St, id: &str) -> PathBuf {
    app.data_dir.join("bench-data").join(format!("{id}.jsonl"))
}

pub fn suite_problems(app: &St, id: &str) -> Vec<Problem> {
    suite_text(app, id)
        .map(|t| {
            t.lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// The imports a problem statement opens with: an answer that leaves them out still loads.
fn imports_of(prompt: &str) -> String {
    prompt
        .lines()
        .filter(|l| l.starts_with("import ") || l.starts_with("from "))
        .map(|l| format!("{l}\n"))
        .collect()
}

fn problem_of(suite: &str, row: &Value) -> Option<Problem> {
    let text = |k: &str| row[k].as_str().map(str::to_string);
    if suite == "humanevalplus" {
        let statement = text("prompt")?;
        Some(Problem {
            id: text("task_id")?,
            prompt: format!(
                "Complete the following Python function. Return the complete function, with the imports it needs, in a single Python code block and nothing else.\n\n```python\n{statement}```"
            ),
            prelude: imports_of(&statement),
            entry: text("entry_point")?,
            plus: text("test")?,
        })
    } else {
        let example = row["test_list"][0].as_str().unwrap_or("");
        Some(Problem {
            id: format!(
                "Mbpp/{}",
                row["task_id"]
                    .as_u64()
                    .map(|n| n.to_string())
                    .or_else(|| text("task_id"))?
            ),
            prompt: format!(
                "{} Your code must pass this test:\n{example}\nReturn the function, with the imports it needs, in a single Python code block and nothing else.",
                text("prompt")?
            ),
            prelude: row["test_imports"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| l.as_str())
                .map(|l| format!("{l}\n"))
                .collect(),
            entry: String::new(),
            plus: text("test")?,
        })
    }
}

/// Reads a benchmark from the dataset server, a page at a time, into the data folder; the number of problems kept.
pub async fn fetch_suite(app: &St, id: &str) -> Result<usize, String> {
    let suite = suites()
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| tr!("unknown test suite", "jeu de tests inconnu"))?;
    if id == "bfcl" {
        return fetch_bfcl(app).await;
    }
    let mut lines = String::new();
    let mut n = 0;
    loop {
        let url = format!(
            "https://datasets-server.huggingface.co/rows?dataset={}&config=default&split=test&offset={n}&length=100",
            suite.dataset.replace('/', "%2F")
        );
        // The dataset server limits how often it is asked: a refusal for that reason is tried again after a pause.
        let mut waits = [5u64, 20, 45].into_iter();
        let r = loop {
            let r = crate::models::hf_get(app, &url)
                .timeout(Duration::from_secs(120))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            match (r.status().as_u16(), waits.next()) {
                (429, Some(s)) => tokio::time::sleep(Duration::from_secs(s)).await,
                _ => break r,
            }
        };
        if r.status().as_u16() == 429 {
            return Err(tr!(
                "Hugging Face is rate-limiting reads for now: try again in a few minutes",
                "Hugging Face limite les lectures pour l'instant: réessayer dans quelques minutes"
            ));
        }
        if !r.status().is_success() {
            return Err(tr!(
                "Hugging Face answered {} for {}",
                "Hugging Face a répondu {} pour {}",
                r.status(),
                suite.dataset
            ));
        }
        let v: Value = r.json().await.map_err(|e| e.to_string())?;
        let rows = v["rows"].as_array().cloned().unwrap_or_default();
        if rows.is_empty() {
            break;
        }
        for row in &rows {
            if row["truncated_cells"]
                .as_array()
                .is_some_and(|t| !t.is_empty())
            {
                return Err(tr!(
                    "the dataset server truncated a problem: suite not saved",
                    "le serveur de jeux de données a tronqué un problème: jeu non enregistré"
                ));
            }
            let p = problem_of(id, &row["row"]).ok_or_else(|| {
                tr!(
                    "unreadable problem in the test suite",
                    "problème illisible dans le jeu de tests"
                )
            })?;
            lines.push_str(&serde_json::to_string(&p).map_err(|e| e.to_string())?);
            lines.push('\n');
        }
        n += rows.len();
        if n >= v["num_rows_total"].as_u64().unwrap_or(0) as usize {
            break;
        }
    }
    if n == 0 {
        return Err(tr!("empty test suite", "jeu de tests vide"));
    }
    keep(app, id, &lines)?;
    Ok(n)
}

/// The script that runs a benchmark's test code (plus.py) on the answer: one check, passed or not.
fn plus_runner(entry: &str) -> String {
    let call = if entry.is_empty() {
        String::new()
    } else {
        format!("    g[\"check\"](g[{entry:?}])\n")
    };
    format!(
        "import sys\nok = 0\ntry:\n    import sol\n    g = dict(vars(sol))\n    exec(compile(open(__file__.replace(\"test.py\", \"plus.py\"), encoding=\"utf-8\").read(), \"plus\", \"exec\"), g)\n{call}    ok = 1\nexcept BaseException as e:\n    sys.stderr.write(type(e).__name__ + \": \" + str(e)[:200] + \"\\n\")\nprint(ok, 1)\n"
    )
}

/// The requests of a benchmark kept on disk, at most `limit` of them.
pub fn suite_jobs(app: &St, id: &str, limit: Option<usize>) -> Vec<Job> {
    let Some(suite) = suites().into_iter().find(|s| s.id == id) else {
        return Vec::new();
    };
    if id == "bfcl" {
        return bfcl_jobs(app, limit);
    }
    suite_problems(app, id)
        .into_iter()
        .filter(|p| !UNUSABLE.contains(&p.id.as_str()))
        .take(limit.unwrap_or(usize::MAX))
        .map(|p| Job {
            view: TaskView {
                id: p.id.clone(),
                title: p.id,
                prompt: p.prompt,
                has_test: true,
                suite: Some(suite.title.to_string()),
            },
            max_tokens: 6000,
            test: Some(plus_runner(&p.entry)),
            prelude: p.prelude,
            plus: Some(p.plus),
            tools: None,
        })
        .collect()
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Cell {
    pub tok_s: Option<f64>,
    pub prompt_tok_s: Option<f64>,
    pub output_tokens: u64,
    pub thinking_tokens: u64,
    pub seconds: f64,
    pub draft_accept_pct: Option<f64>,
    pub finish: String,
    pub answer: String,
    pub tests_ok: Option<u32>,
    pub tests_total: Option<u32>,
    pub test_note: Option<String>,
    pub error: Option<String>,
    /// The tool calls of the reply, for the check; not kept.
    #[serde(skip)]
    pub calls: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Column {
    pub profile_id: String,
    pub profile: String,
    pub model: String,
    pub load_seconds: Option<f64>,
    pub error: Option<String>,
    /// The settings the model had in the profile when it was measured: the profile may change afterwards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<serde_json::Map<String, Value>>,
    /// One cell per task, in the order of the run's tasks; shorter while the run goes on.
    pub cells: Vec<Cell>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Run {
    pub id: String,
    pub started: u64,
    pub finished: Option<u64>,
    /// "running", "done", "cancelled".
    pub status: String,
    pub step: String,
    pub run_tests: bool,
    pub tasks: Vec<TaskView>,
    pub columns: Vec<Column>,
}

#[derive(Default)]
pub struct Bench {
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
    app.data_dir.join("bench")
}

/// The longest fenced code block of an answer, or the whole answer when it has none.
pub fn code_of(answer: &str) -> String {
    let mut best = "";
    for (i, part) in answer.split("```").enumerate() {
        if i % 2 == 1 {
            // The first line is the language tag.
            let body = part.split_once('\n').map_or("", |(_, b)| b);
            if body.len() > best.len() {
                best = body;
            }
        }
    }
    if best.is_empty() {
        answer.to_string()
    } else {
        best.to_string()
    }
}

impl Bench {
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

    /// Starts a run in the background; Err when one is going on.
    pub fn start(
        &self,
        app: St,
        chosen: Vec<Target>,
        all: Vec<Profile>,
        tasks: Vec<Job>,
        run_tests: bool,
    ) -> Result<String, String> {
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err(tr!(
                "a benchmark is already running",
                "un banc d'essai est déjà en cours"
            ));
        }
        self.cancel.store(false, Ordering::SeqCst);
        let id = now().to_string();
        *self.current.lock().unwrap() = Some(Run {
            id: id.clone(),
            started: now(),
            finished: None,
            status: "running".into(),
            step: tr!("Preparing…", "Préparation…"),
            run_tests,
            tasks: tasks.iter().map(|t| t.view.clone()).collect(),
            columns: Vec::new(),
        });
        tokio::spawn(async move {
            run(&app, chosen, all, tasks, run_tests).await;
            let b = &app.bench;
            b.edit(|r| {
                r.status = if b.cancelled() {
                    "cancelled".into()
                } else {
                    "done".into()
                };
                r.finished = Some(now());
                r.step = String::new();
            });
            if let Some(r) = b.current.lock().unwrap().clone() {
                let _ = std::fs::create_dir_all(dir(&app));
                if let Ok(text) = serde_json::to_string_pretty(&r) {
                    let _ = std::fs::write(dir(&app).join(format!("{}.json", r.id)), text);
                }
            }
            b.busy.store(false, Ordering::SeqCst);
        });
        Ok(id)
    }
}

pub(crate) async fn health(app: &St) -> Option<Value> {
    let r = app
        .http
        .get(app.basalt_url("/health"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .ok()?;
    r.json::<Value>().await.ok()
}

pub(crate) async fn stop_and_wait(app: &St) {
    let _ = app.sup.stop(app).await;
    for _ in 0..60 {
        if app.sup.state().phase == Phase::Stopped && !Supervisor::answers(app).await {
            return;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Starts the profile and waits for its model; the seconds it took, or why it did not load.
async fn load(app: &St, p: &Profile) -> Result<f64, String> {
    stop_and_wait(app).await;
    let t = Instant::now();
    app.sup.start(app, p).await?;
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if app.bench.cancelled() {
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

/// The tool calls of a reply as BFCL reads them: a list of {name: arguments}.
fn calls_of(message: &Value) -> Value {
    message["tool_calls"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let f = &c["function"];
            let args = f["arguments"]
                .as_str()
                .map(|s| serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!(s)))
                .unwrap_or_else(|| f["arguments"].clone());
            json!({ f["name"].as_str().unwrap_or(""): args })
        })
        .collect()
}

async fn ask(app: &St, model: &str, job: &Job) -> Cell {
    let t = Instant::now();
    let body = match &job.tools {
        Some(tc) => {
            json!({ "model": model, "max_tokens": job.max_tokens, "temperature": 0, "messages": tc.messages, "tools": tc.tools })
        }
        None => {
            json!({ "model": model, "max_tokens": job.max_tokens, "temperature": 0, "messages": [{ "role": "user", "content": job.view.prompt }] })
        }
    };
    let sent = app
        .http
        .post(app.basalt_url("/v1/chat/completions"))
        .bearer_auth(app.basalt_key())
        .timeout(Duration::from_secs(1800))
        .json(&body)
        .send()
        .await;
    let mut c = Cell::default();
    let v: Value = match sent {
        Ok(r) => match r.json().await {
            Ok(v) => v,
            Err(e) => {
                return Cell {
                    error: Some(tr!("unreadable response: {e}", "réponse illisible: {e}")),
                    ..c
                };
            }
        },
        Err(e) => {
            return Cell {
                error: Some(tr!("request failed: {e}", "requête impossible: {e}")),
                ..c
            };
        }
    };
    c.seconds = t.elapsed().as_secs_f64();
    if !v["error"].is_null() {
        c.error = Some(
            v["error"]["message"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| v["error"].to_string()),
        );
        return c;
    }
    let tm = &v["timings"];
    c.tok_s = tm["predicted_per_second"].as_f64();
    c.prompt_tok_s = tm["prompt_per_second"].as_f64();
    c.draft_accept_pct = match (tm["draft_n_accepted"].as_f64(), tm["draft_n"].as_f64()) {
        (Some(a), Some(n)) if n > 0.0 => Some(100.0 * a / n),
        _ => None,
    };
    c.output_tokens = v["usage"]["completion_tokens"].as_u64().unwrap_or(0);
    c.thinking_tokens = v["usage"]["completion_tokens_details"]["reasoning_tokens"]
        .as_u64()
        .unwrap_or(0);
    c.finish = v["choices"][0]["finish_reason"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let message = &v["choices"][0]["message"];
    c.answer = message["content"].as_str().unwrap_or("").to_string();
    if job.tools.is_some() {
        let calls = calls_of(message);
        c.calls = Some(calls.to_string());
        let shown = serde_json::to_string_pretty(&calls).unwrap_or_default();
        c.answer = if c.answer.trim().is_empty() {
            tr!("Calls:\n{shown}", "Appels:\n{shown}")
        } else {
            tr!(
                "Calls:\n{shown}\n\nText:\n{}",
                "Appels:\n{shown}\n\nTexte:\n{}",
                c.answer
            )
        };
    }
    c
}

/// Runs the checks of a task on the code of an answer, in a folder of its own: (passed, total), or why not.
async fn check(
    app: &St,
    answer: &str,
    job: &Job,
    test: &str,
    tag: &str,
) -> Result<(u32, u32, String), String> {
    let uv = crate::sys::uv_exe().ok_or_else(|| {
        tr!(
            "uv not found: tests not run",
            "uv introuvable: tests non lancés"
        )
    })?;
    let work = app.data_dir.join("bench-work").join(tag);
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    match &job.tools {
        // Tool calls are compared as data: nothing the model wrote is run.
        Some(t) => {
            std::fs::write(work.join("case.json"), &t.case).map_err(|e| e.to_string())?;
            std::fs::write(work.join("answer.json"), answer).map_err(|e| e.to_string())?;
        }
        None => std::fs::write(
            work.join("sol.py"),
            format!("{}{}", job.prelude, code_of(answer)),
        )
        .map_err(|e| e.to_string())?,
    }
    if let Some(plus) = &job.plus {
        std::fs::write(work.join("plus.py"), plus).map_err(|e| e.to_string())?;
    }
    std::fs::write(work.join("test.py"), test).map_err(|e| e.to_string())?;
    let mut c = tokio::process::Command::new(uv);
    // -E -s: the answer's code sees neither the environment's Python variables nor the user's site packages.
    c.current_dir(&app.cfg.basalt_dir)
        .args(["run", "python", "-E", "-s"])
        .arg(work.join("test.py"));
    c.stdin(std::process::Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    c.creation_flags(0x0800_0000);
    let out = tokio::time::timeout(Duration::from_secs(60), c.output()).await;
    let _ = std::fs::remove_dir_all(&work);
    let out = out
        .map_err(|_| {
            tr!(
                "the tests did not finish in 60 s (endless loop?)",
                "les tests n'ont pas fini en 60 s (boucle sans fin ?)"
            )
        })?
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout);
    let last = text
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("");
    let mut n = last
        .split_whitespace()
        .filter_map(|x| x.parse::<u32>().ok());
    match (n.next(), n.next()) {
        // What the script wrote about a failed check goes with the count.
        (Some(ok), Some(total)) => Ok((
            ok,
            total,
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .chars()
                .take(240)
                .collect(),
        )),
        _ => {
            let err = String::from_utf8_lossy(&out.stderr);
            Err(tr!(
                "the code does not load: {}",
                "le code ne se charge pas: {}",
                err.lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or(crate::i18n::pick("no output", "aucune sortie"))
            ))
        }
    }
}

/// What one column measures: a profile, and for a profile with several models the one to use.
pub struct Target {
    pub profile: Profile,
    pub model: Option<String>,
}

/// The name a request gives for a model of a profile: its alias, or its file's name.
pub fn name_of(m: &crate::supervisor::ModelEntry) -> String {
    let alias = m.alias.trim();
    if !alias.is_empty() {
        return alias.to_string();
    }
    std::path::Path::new(m.model.trim())
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Asks the running server for one of its models and waits until it is the loaded one; the seconds it took.
async fn switch(app: &St, model: &str) -> Result<f64, String> {
    let t = Instant::now();
    let loaded = |h: &Value| h["loaded"] == json!(true) && h["model"].as_str() == Some(model);
    if health(app).await.is_some_and(|h| loaded(&h)) {
        return Ok(0.0);
    }
    let asked = app
        .http
        .post(app.basalt_url("/v1/load"))
        .bearer_auth(app.basalt_key())
        .timeout(Duration::from_secs(900))
        .json(&json!({ "model": model }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !asked.status().is_success() {
        let status = asked.status();
        let text = asked.text().await.unwrap_or_default();
        return Err(tr!(
            "Basalt refused to load {model}: {status} {}",
            "Basalt a refusé de charger {model}: {status} {}",
            text.chars().take(200).collect::<String>()
        ));
    }
    loop {
        if health(app).await.is_some_and(|h| loaded(&h)) {
            return Ok(t.elapsed().as_secs_f64());
        }
        if app.bench.cancelled() {
            return Err(tr!("cancelled", "annulé"));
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
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn run(app: &St, chosen: Vec<Target>, all: Vec<Profile>, tasks: Vec<Job>, run_tests: bool) {
    let b = &app.bench;
    let before = app.sup.state();
    let previous = (before.phase != Phase::Stopped)
        .then_some(before.profile_id)
        .flatten();
    // The model in place before the run, put back at the end when its profile is still the one running.
    let model_before = match previous {
        Some(_) => health(app)
            .await
            .and_then(|h| h["model"].as_str().map(str::to_string)),
        None => None,
    };
    // The profile this run has started: the next column of the same profile only changes model.
    let mut started: Option<String> = None;
    for (ci, target) in chosen.iter().enumerate() {
        let p = &Profile {
            name: match &target.model {
                Some(m) => format!("{} · {m}", target.profile.name),
                None => target.profile.name.clone(),
            },
            ..target.profile.clone()
        };
        if b.cancelled() {
            break;
        }
        b.edit(|r| {
            r.step = tr!("Loading \"{}\"…", "Chargement de « {} »…", p.name);
            r.columns.push(Column {
                profile_id: p.id.clone(),
                profile: p.name.clone(),
                model: String::new(),
                load_seconds: None,
                error: None,
                settings: p
                    .models
                    .iter()
                    .find(|m| target.model.as_ref().is_none_or(|w| &name_of(m) == w))
                    .map(|m| m.settings.clone()),
                cells: Vec::new(),
            });
        });
        let running =
            started.as_deref() == Some(p.id.as_str()) && app.sup.state().phase == Phase::Running;
        let mut loaded = if running {
            Ok(0.0)
        } else {
            load(app, &target.profile).await
        };
        started = loaded.is_ok().then(|| p.id.clone());
        // With several models, the time that counts is the one to bring this model in.
        if let (Ok(_), Some(m)) = (&loaded, &target.model) {
            loaded = match switch(app, m).await {
                Ok(s) if s > 0.0 || running => Ok(s),
                Ok(_) => loaded,
                Err(e) => Err(e),
            };
        }
        let model = match target
            .model
            .clone()
            .or_else(|| p.models.first().map(name_of).filter(|a| !a.is_empty()))
        {
            Some(a) => a,
            None => health(app)
                .await
                .and_then(|h| h["model"].as_str().map(str::to_string))
                .unwrap_or_default(),
        };
        match loaded {
            Ok(s) => b.edit(|r| {
                r.columns[ci].load_seconds = Some(s);
                r.columns[ci].model = model.clone();
            }),
            Err(e) => {
                b.edit(|r| r.columns[ci].error = Some(e));
                continue;
            }
        }
        for (ti, job) in tasks.iter().enumerate() {
            let (view, test) = (&job.view, &job.test);
            if b.cancelled() {
                break;
            }
            b.edit(|r| {
                r.step = tr!(
                    "\"{}\": {} ({}/{})",
                    "« {} »: {} ({}/{})",
                    p.name,
                    view.title,
                    ti + 1,
                    tasks.len()
                )
            });
            let mut cell = ask(app, &model, job).await;
            // Tool calls are only compared with the expected ones, so that check runs whatever the choice about running code.
            if let (true, Some(test), None) = (run_tests || job.tools.is_some(), test, &cell.error)
            {
                b.edit(|r| {
                    r.step = tr!(
                        "\"{}\": tests of {}",
                        "« {} »: tests de {}",
                        p.name,
                        view.title
                    )
                });
                match check(
                    app,
                    cell.calls.as_deref().unwrap_or(&cell.answer),
                    job,
                    test,
                    &format!("{ci}-{ti}"),
                )
                .await
                {
                    Ok((ok, total, why)) => {
                        cell.tests_ok = Some(ok);
                        cell.tests_total = Some(total);
                        if ok < total && !why.is_empty() {
                            cell.test_note = Some(why);
                        }
                    }
                    Err(e) => cell.test_note = Some(e),
                }
            }
            b.edit(|r| r.columns[ci].cells.push(cell));
        }
    }
    b.edit(|r| {
        r.step = tr!(
            "Restoring the previous profile…",
            "Remise en place du profil d'avant…"
        )
    });
    // The profile of before is the one still running (a profile with several models): nothing to put back.
    let now_running = app.sup.state();
    if previous.is_some()
        && now_running.phase == Phase::Running
        && now_running.profile_id == previous
    {
        if let Some(m) = model_before {
            let _ = switch(app, &m).await;
        }
        return;
    }
    stop_and_wait(app).await;
    if let Some(p) = previous.and_then(|id| all.iter().find(|p| p.id == id)) {
        let _ = app.sup.start(app, p).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_blocks() {
        let fence = "```";
        let a = format!(
            "Intro\n{fence}python\nx = 1\n{fence}\ntext\n{fence}py\ndef f():\n    return 2\n{fence}\nend"
        );
        assert_eq!(code_of(&a), "def f():\n    return 2\n");
        assert_eq!(code_of("def g(): pass"), "def g(): pass");
        // The one built-in request measures speed on a long answer: quality is left to the public benchmarks.
        assert!(tasks().len() == 1 && tasks()[0].test.is_none());
        assert_eq!(
            imports_of("from typing import List\n\ndef f(x: List[int]):\n    import os\n"),
            "from typing import List\n"
        );
        assert!(plus_runner("f").contains("g[\"check\"](g[\"f\"])"));
        assert!(!plus_runner("").contains("check"));
        let tools = tools_of(
            &json!([{ "name": "a.b", "description": "d", "parameters": { "type": "dict", "properties": { "x": { "type": "float", "description": "X." }, "l": { "type": "tuple", "items": { "type": "dict" } } }, "required": ["x"] } }]),
        );
        let f = &tools[0]["function"];
        assert_eq!(
            (
                f["name"].as_str(),
                f["parameters"]["type"].as_str(),
                f["parameters"]["properties"]["x"]["type"].as_str()
            ),
            (Some("a_b"), Some("object"), Some("number"))
        );
        assert_eq!(
            (
                f["parameters"]["properties"]["l"]["type"].as_str(),
                f["parameters"]["properties"]["l"]["items"]["type"].as_str()
            ),
            (Some("array"), Some("object"))
        );
        let calls = calls_of(
            &json!({ "tool_calls": [{ "function": { "name": "a_b", "arguments": "{\"x\": 1}" } }] }),
        );
        assert_eq!(calls, json!([{ "a_b": { "x": 1 } }]));
        let row = json!({ "task_id": 2, "prompt": "Write f.", "test_list": ["assert f(1) == 1"], "test_imports": ["import math"], "test": "x = 1" });
        let p = problem_of("mbppplus", &row).unwrap();
        assert_eq!(
            (p.id.as_str(), p.prelude.as_str(), p.entry.as_str()),
            ("Mbpp/2", "import math\n", "")
        );
    }
}

#[cfg(test)]
mod pin_tests {
    use super::*;

    #[test]
    fn sets_are_pinned() {
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        for s in suites() {
            assert!(
                s.sha256.len() == 64 && s.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                "{}",
                s.id
            );
        }
        assert!(
            BFCL_RAW.contains("/gorilla/6ea57973c7a6097fd7c5915698c54c17c5b1b6c8/"),
            "BFCL is read at a fixed commit"
        );
    }
}
