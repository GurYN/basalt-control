# Changelog

All notable changes to this project are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/). While the version starts with 0, any release may change how things work.

## [Unreleased]

## [0.3.0] - 2027-01-01

### Added

- Tuning: four more settings it can try, on the packs that accept them: the choice of drafter (`drafter`), the longest window of the MTP drafter (`mtp-max-t`), the experts of the drafter (`draft-experts`) and the size of the prompt chunks (`prefill`).
- Analysis, on demand, of a tuning or a benchmark: the model Basalt has loaded reads tables prepared by the application (speeds, verdicts, settings of the profiles, what differs between them, earlier tunings of the same model, the engine's log lines about memory) and says what they show; follow-up questions can be asked. Nothing leaves the machine. The text is kept with the result (`analysis/` in the data folder) and is an opinion: the figures are what was measured.
- System tab: an application of the list of programs in memory can be closed, to free its RAM before starting a model. It is stopped at once, so what it had not saved is lost; the button asks twice. The system's programs, the services and Basalt cannot be closed from there.
- Tuning: settings of your own can be added to the list, by name (among those of Basalt's configuration schema) with the values to try. They are kept in `tune_dims.json` in the data folder, show for the models whose engine takes them, and go through the same checks as a profile (a value that names a file outside the allowed folders is refused).

### Changed

- Results of a tuning and of a benchmark read the same way, in one card: the summary first, then the analysis, then the detail (by try, by request) in a frame of its own.
- Tuning tab: the settings to try are in three tabs (same answers, can change the answers, added by you), each showing how many are ticked.
- A benchmark and a tuning keep the settings the model had when it was measured, so a later change to the profile does not blur what was compared.
- Tuning: two runs on the same model could keep different small settings, because gains of 3 to 5 % passed a threshold drawn from two measures only. The profile is now measured three times at the start (their spread is the threshold, their median the reference), and a value that beats what is kept is measured a second time, right after what is kept: it is kept only if the gain holds. A tuning takes one more start, and two more for each value checked this way.

## [0.2.0] - 2027-01-01

### Added

- Busy switch: marks the PC busy from the dashboard. Basalt is stopped, starts are refused, and Basalt's port answers HTTP 503 with the header `X-Basalt-Control: busy` until the state is ended. It survives a restart.
- `autostart_profile` in `config.json`: the profile to start when the application starts, and again when the busy state ends. It is chosen from the System tab ("Startup"), or by hand in the file.
- Tuning tab: measures a model with the profile as it is, then with each candidate value of the engine settings you tick, keeps what is faster by more than the noise it measured first (2 % at least), checks the result against the profile at the end, and suggests it. The requests it measures with can be replaced by your own (gear button; kept in `tune_tests.json` in the data folder). Nothing changes in a profile until you apply it (to the profile, or to a copy). One tuning at a time, never beside a benchmark or while the PC is marked busy; the profile that was running is started again at the end.
- System tab: the programs in memory, grouped by program with the RAM each holds (and the VRAM when the driver says), to see what sits beside Basalt. Read only.
- An icon: in the browser tab, in the page header, in the READMEs (`docs/icon.svg`) and on the Windows executable (`assets/icon.ico`).

### Changed

- Benchmark: the summary is drawn as one card per profile (overall score, the three marks with their bars, then throughput and the other figures) instead of a table. The scores and the weights work as before.
- Tested with Basalt-RTX40 v0.3.20 as well as v0.3.18.

## [0.1.1] - 2026-12-28

### Added

- Benchmark: a profile that holds several models asks which of them to test. Each chosen model is a column of its own, and Basalt switches from one to the next without restarting.
- A screenshot of the benchmark's summary card in the READMEs.

### Changed

- After a benchmark run, a profile that was already running is no longer restarted: the model loaded before the run is put back.

## [0.1.0] - 2026-12-28

First public version.

### Added

- Profiles: describe how Basalt is started, check a profile, start and stop the engine, one at a time.
- Suggested settings for a pack from the machine's VRAM, RAM and cores.
- Models: packs on disk, search of Hugging Face for converted packs with advice for the machine, downloads with resume and SHA-256 check, conversion of GGUF files and checkpoints, list and deletion of working files.
- Basalt's own console, relayed in a tab.
- Benchmark: the same requests on several profiles, a long-answer speed test, HumanEval+ and MBPP+ (EvalPlus), the single-turn categories of BFCL v4, and a summary card with an overall score and adjustable weights.
- System view: prerequisites, versions, folders, security settings in force.
- English and French.
- Windows support; Linux as a first step.

### Security

- Access token for the page and its API, and a separate API key for the programs that use the model.
- The page listens on the local machine only unless `config.json` says otherwise.
- Profiles can only point Basalt at files of the model store and of the Basalt release.
- Running code written by a model, and free arguments for the converter, are off unless `config.json` allows them.
- Public benchmark sets are pinned by SHA-256.

[0.3.0]: https://github.com/GurYN/basalt-control/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/GurYN/basalt-control/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/GurYN/basalt-control/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/GurYN/basalt-control/releases/tag/v0.1.0
