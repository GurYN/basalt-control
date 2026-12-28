# Changelog

All notable changes to this project are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/). While the version starts with 0, any release may change how things work.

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

[0.1.0]: https://github.com/GurYN/basalt-control/releases/tag/v0.1.0
