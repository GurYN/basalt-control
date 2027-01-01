# <img src="docs/icon.svg" width="30" height="30" alt=""> Basalt Control

A small web control panel for [Basalt-RTX40](https://github.com/FahadAlAlawi/basalt-RTX40), the local LLM engine for RTX 40 cards. It runs on the PC that holds the GPU and is used from a browser: on that PC by default, or from another machine of the local network once you allow it.

**Website: [basalt-control.vincidev.com](https://basalt-control.vincidev.com)** · *[Version française](README.fr.md)*

Basalt Control is an independent project: it is not part of Basalt and is not maintained by its authors.

![The benchmark's summary card: three profiles compared, with an overall score and adjustable weights](docs/benchmark.png)

*The summary card of a benchmark run: three profiles compared on an RTX 4080 SUPER (16 GB).*

## What it does

- **Profiles**: describe how Basalt is started (packs, context, engine and server flags), check a profile before starting it, and start or stop the engine. Only one profile runs at a time; nothing is started or stopped behind your back.
- **Busy switch**: one button marks the PC busy (a game, say). Basalt is stopped, nothing starts it, and its port answers a clear "PC busy" (HTTP 503 with the header `X-Basalt-Control: busy`, in the shape of an OpenAI error, without a key) until you end it. The state survives a restart.
- **Suggestions**: proposes settings for a pack from what the machine has (VRAM, RAM, cores). These are estimates drawn from Basalt's documentation: advice, never an obligation.
- **Models**: lists the packs on disk, searches Hugging Face for packs already converted for Basalt and says how each would fit the machine, downloads them, and converts GGUF files or checkpoints with Basalt's own converter. Leftover working files (sources, GGUFs, interrupted downloads) are listed and can be deleted.
- **Console**: Basalt's own web console, shown in a tab, without a second sign-in.
- **Benchmark**: runs the same requests on several profiles one after the other and compares speed and results, with a summary card: an overall score from three marks (code quality, tool-call quality, speed) whose weights you choose. Includes a long-answer speed test, a field for a request of your own, and three public benchmarks: HumanEval+ and MBPP+ ([EvalPlus](https://github.com/evalplus/evalplus)) and the single-turn categories of [BFCL v4](https://github.com/ShishirPatil/gorilla) for tool calls. A profile that holds several models asks which ones to test: each becomes a column, and Basalt switches from one to the next without restarting.
- **Tuning**: finds the engine settings that make a model fastest on this machine. The model is started once as the profile has it, then once for each candidate value of each setting you tick (CPU threads and cores of the experts, CPU share of the prompt, n-gram table on SSD or in RAM, draft window…), and measured each time: writing speed on a long answer and on code given back with a small change, reading speed on a long text. The profile is measured three times first, and how far apart the three are sets what a value must gain to be kept (2 % at least); a value that gains that much is measured a second time, right after what is kept, and kept only if the gain holds. At the end, the profile as it is and the suggested settings are measured again one after the other, and the result says whether the gain held. Settings of your own can be added to the list, by name with the values to try. The requests used for the measures (the question, the code to give back, the text to read) and the least gain can be replaced by your own, from the gear button of the tab. Settings that can change the answers (KV format, lossy routing) are listed apart and left out unless ticked. The result is a suggestion: the profile changes only when you apply it, to the profile or to a copy.
- **Analysis**: on a tuning or a benchmark, a button asks the model Basalt has loaded to read the result and say what it shows: what is measured, what is only a lead, what to try next. The application prepares the facts itself (tables of speeds, settings of the profiles and their differences, earlier runs, the engine's log lines about memory); the model only interprets them, and you can ask follow-up questions. Nothing leaves the machine, and the text is an opinion: the figures stay the reference.
- **System**: lists the programs in memory with the RAM they hold and can close an application to free it (at once: what it had not saved is lost), checks Basalt's prerequisites, shows versions and folders, the security settings in force and the API key to give to the programs that use the model.
- **Languages**: English and French, switched from the page header.

## Requirements

- A PC with an NVIDIA RTX 40 card and an extracted Basalt-RTX40 release. Basalt Control was written and tested against Basalt-RTX40 v0.3.18 and v0.3.20; it has not been tried with the original Basalt.
- **Windows** is where Basalt Control is used and tested. **Linux** is a first step: it builds, passes its tests and runs there, and starting and stopping an engine was checked with a stand-in program, but it has not been run with a real Basalt and GPU yet (see "Linux" below).
- [uv](https://docs.astral.sh/uv/), which Basalt's converter already needs. The benchmark uses it to run its checks.
- A recent stable [Rust](https://rustup.rs/) to build (developed with 1.99; older versions have not been tried).

## Build and run

```
cargo build --release
target\release\basalt-control.exe
```

The first run writes `config.json` in the data folder (`%LOCALAPPDATA%\basalt-control` on Windows, `~/.basalt-control` elsewhere; `--data-dir DIR` chooses another). On Windows the program has no console window, so open that file to read the token. Edit it if needed, then start again:

| Key | Meaning | Default |
|---|---|---|
| `listen` | Address of the control page. The default is this machine only; set `0.0.0.0:8787` to reach it from another one | `127.0.0.1:8787` |
| `token` | Access token of the page, generated at first run | random |
| `api_key` | API key Basalt asks of its clients, generated at first run. Without this key, the token is used | random |
| `allow_code_tests` | Lets the benchmark run the code the model writes | `false` |
| `allow_converter_args` | Lets a conversion take free arguments for Basalt's converter | `false` |
| `pack_author` | Hugging Face author whose packs are listed first | `FahadAlAlawi` |
| `release_repo` | GitHub repository whose releases are watched | `FahadAlAlawi/Basalt-RTX40` |
| `basalt_dir` | Extracted Basalt-RTX40 release | `~/opt/basalt-rtx40` |
| `store_dir` | Where packs are downloaded and converted | `~/models/basalt` |
| `basalt_port` | Port Basalt listens on | `8080` |
| `console_port` | Port of the relayed Basalt console (0: off) | `8788` |
| `hf_token` | Hugging Face token, for gated repositories | none |
| `autostart_profile` | Profile started when the application starts, by id or by name. Without it nothing starts by itself. Also chosen from the System tab | none |
| `language` | `en` or `fr` | `en` |

Then open `http://127.0.0.1:8787` (or `http://<pc-address>:8787` once `listen` is opened to the network) and paste the token. To keep it running, start it at logon, for example with a scheduled task.

Programs that use the model (an editor, an agent) connect to Basalt itself, on `basalt_port`, with the API key: the "System" tab shows it. A profile must be marked as reachable on the network for Basalt to answer other machines.

A `config.json` written by an earlier version has no `api_key`: the token keeps serving as the API key until you add one. The other new keys take their default.

## Linux

```
cargo build --release
./target/release/basalt-control
```

- The CPU affinity of a profile is applied with `taskset` (util-linux).
- The data folder, `config.json` and the API key file are readable by their owner only.
- To start it at boot, a user service works, for example `~/.config/systemd/user/basalt-control.service`:

```
[Unit]
Description=Basalt Control
After=network-online.target

[Service]
ExecStart=%h/basalt-control/basalt-control
Restart=on-failure

[Install]
WantedBy=default.target
```

  then `systemctl --user enable --now basalt-control` (and `loginctl enable-linger $USER` to run it without an open session). This unit is an example and has not been tested.
- Reports from people running it with Basalt on Linux are welcome.

## Security

Read this before exposing the page beyond your own machine. To report a vulnerability, see [SECURITY.md](SECURITY.md).

What protects the machine:

- By default the page answers on this machine only. Opening it to the network is a choice made in `config.json`.
- The page and its API ask for the token. The token travels over plain HTTP: use the page on a network you trust, never on the internet. For anything else, put it behind a VPN or a reverse proxy with TLS.
- Basalt's API key is a separate secret. A program that only talks to the model (an editor, an agent) gets the API key, which does not open the control page.
- A profile can only point Basalt at files inside the model store and the Basalt release: a setting that names a file, a folder or a program elsewhere is refused.
- The two riskiest abilities are off unless `config.json` on the machine turns them on, and the page cannot change that: running code written by a model (`allow_code_tests`) and passing free arguments to the converter (`allow_converter_args`).
- The public benchmark sets are checked against a fixed SHA-256 before they are kept or used, because the tests of a code benchmark are run as Python.

What the token still allows, by design:

- Start and stop Basalt with any profile, download model files from Hugging Face into the store, run Basalt's converter on them, and delete packs and working files there.
- Reach Basalt's own API and console through the relay. What those allow is Basalt's business, not limited by this program.
- With `allow_code_tests` on, the benchmark **runs code written by the model** on the PC, in a folder of its own with a time limit, but without a sandbox. Tool-call checks (BFCL) run nothing.

So the token is still a secret to protect: it controls the GPU, the disk space of the store and the programs of the Basalt release.

## Benchmark notes

- Requests are sent at temperature 0; two runs can still differ slightly.
- The public benchmarks use their original problems and pass rules, but this project's own runner and prompts, so scores are not strictly comparable to published leaderboards.
- Three problems whose own reference solution fails on Windows are left out (HumanEval/32, Mbpp/590, Mbpp/596).
- BFCL's multi-turn, memory and web-search categories are not included.
- Without `allow_code_tests` in `config.json`, the code benchmarks (HumanEval+, MBPP+) only measure speed: the answers are not run, so the code-quality mark is empty. Tool-call checks need nothing.
- Datasets are downloaded on request from Hugging Face (EvalPlus) and GitHub (BFCL, at a fixed commit); both are under the Apache-2.0 licence. Each set must match the SHA-256 this version was checked with: if its source is updated, the download is refused until a newer Basalt Control follows.
- The overall score depends on the weights and on the profiles of the run (speed is relative to the fastest one), so scores of different runs do not compare. The tool-call checker follows the rules of BFCL's `ast_checker.py`.

## Development

```
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo run -- --data-dir ./dev-data
```

The same checks run on Linux and Windows for every push and pull request (`.github/workflows/ci.yml`), with an audit of the dependencies.

The page is a single file, `ui/index.html`, built into the binary. Texts are written in English in the code; French lives in the `FR` dictionary of the page and as the second argument of `tr!` / `pick` in the Rust sources (`src/i18n.rs`).

## Licence

[MIT](LICENSE). The tool-call checker in `src/bfcl_check.py` follows rules from the Berkeley Function Calling Leaderboard (Apache-2.0), as its header says.
