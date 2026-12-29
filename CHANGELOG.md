# Changelog

Notable changes to the MeshLLM tray. Versions follow [Semantic Versioning](https://semver.org/) and each one is a `vX.Y.Z` tag with a [GitHub release](https://github.com/Mesh-LLM/mesh-llm-tray/releases).

## 0.4.6 (2026-12-29)

- Automatic game mode no longer takes a desktop app built on a browser, such as Claude, Discord or Teams, for a game. Their windows can cross the 15 % threshold with no game running. A game made with the same tools still counts when it is in a game store's folder or in exclusive full screen.
- Windows shows the name and the version of the tray in Task Manager, in its list of startup apps and in the properties of the file. Before, it only had the name of the file.

## 0.4.5 (2026-12-24)

- When an update of the NVIDIA driver restarts the GPU under a running node, that node gets no GPU memory any more, and refused its models after the next game until someone restarted it. The tray now restarts it by itself, once, and the menu says so. It does so only when the card has started again since the node did, at least half of its memory is free, the node serves no model, no game runs and nothing pauses the node. A node that the `mesh-llm` scheduled task did not start is left alone, and the menu asks to restart it.
- A node that still runs but serves nobody any more is no longer called running. After a minute without an answer, the menu says "MeshLLM does not answer" and the icon turns grey. Before, the icon stayed green, since Windows itself takes the connections of such a node.
- The tray restarts such a node by itself, at most once a day, and the menu says so. It does so only when a request has waited for 10 minutes on the console and another on the port of the clients, the node used less than 1 % of a processor core meanwhile, no game runs, nothing pauses or stops the node, no model is being loaded or unloaded, and the `mesh-llm` scheduled task started that node. A node that is only slow answers in the end, and the 10 minutes start again when the PC slept.
- A frozen node is also restarted when the PC slept, or was too busy to run the tray, after the node had been silent for about 8 minutes. Windows takes no new connection to such a node by then, so the tray keeps the requests it had left open instead of asking again.
- A node that takes more than 5 seconds to exit when the tray restarts it is started again as soon as it has gone, instead of staying stopped.
- A restart after a driver update no longer uses up the one restart a day of a frozen node.
- A node that someone stops with `mesh-llm stop` just after the tray restarted it, before its models are back, stays stopped. The tray does not take it for a start that failed.

## 0.4.4 (2026-12-23)

- A `settings.json` that does not read, after an edit by hand for instance, is kept as `settings.broken.json` and the log says so. Before, the tray started from the defaults without a word and the next click wrote them over the file, with the names under `not_games` and the models game mode had to load back.
- With `response = "reduce_priority"` in the node config, the menu says that a pause only lowers the priority of the node. Before, it asked to set `enabled = true`, which was already there.
- When a running node does not answer, the menu says so. Before, it could read "Paused", "Not sharing" or "Game mode: models unloaded" while the node did the opposite.
- **Not a game** also works for a program in exclusive full screen, such as a video player. Before, the menu could not name it, and a program already left out started game mode again as soon as it went full screen.
- A node that stops and starts again while game mode gives its models back is not asked at once for models it loads by itself as it starts. A model the node dies on is given up after 5 tries; before, each restart started the count again.
- An icon that Windows does not take back after Explorer restarts comes back within about a minute. Before, it stayed missing until the icon or its text had to change.
- A model the node refuses to load after a long try is asked for again a minute later. Before, the tray took a slow refusal for a load still running and waited 10 minutes.
- A node that has taken its port but does not answer yet is no longer called running.

## 0.4.3 (2026-12-22)

- **Stop node** also ends the background service when its scheduled task runs a script of your own instead of mesh-llm's service host. Before, such a script started the node again.

## 0.4.2 (2026-12-22)

- Unticking game mode while the node is still unloading a model loads that model back once it is gone. Before, the tray took it for already back, and it stayed unloaded.
- A model that takes more than a minute to load is no longer loaded several times. The tray waits for the node to finish, and unloads models by instance, so two copies of one model can both be unloaded.
- The menu says "Game mode: unloading models..." until they are gone, or that they are still loaded when the node refused, instead of "models unloaded" at once.
- Game mode ended by hand no longer starts again by itself while the game runs, on one quiet GPU reading or because it had been started by hand.
- **Not a game: program.exe**, under **Game mode when a game uses the GPU**, names the program the tray takes for a game. One click ends the game mode it started and leaves it out from then on (`not_games` in `settings.json`).
- When the taskbar is not ready as Windows starts, the icon no longer stays greyed or missing: the tray draws it again until Windows takes it, and creates it again if that never works.
- Settings saved by an editor that adds a byte order mark are read instead of being replaced by the defaults.
- **Quit** no longer leaves the node paused, or without its models, for a reason only the tray could see end: it lifts a pause on battery or until you are away, and loads back the models of a game mode it started by itself. While the game still runs they stay unloaded, and the tray loads them back after the game, the next time it starts.
- Windows restarted while an automatic game mode was on, or after **Quit** during a game, no longer makes the tray unload the models the node has just loaded, then load them back a minute later. It leaves them alone until it sees a game.
- A pause the node refused to lift once is lifted on a later try, instead of staying until the node restarts.
- **Stop node** lets the node's models finish the requests they are answering, for 30 seconds at most, instead of cutting them. It ends only the node the icon watches: before, it ended every node of the PC. With `MESH_LLM_TRAY_CONSOLE_PORT` set to another port, **Start node** no longer starts the background service's node instead.

## 0.4.1 (2026-12-22)

- **Start with Windows** is no longer ticked when Windows' own startup apps list (Settings or Task Manager) has switched the tray off, and ticking it switches it back on there. Before, it stayed ticked, and unticking and ticking it again did not bring the tray back.

## 0.4.0 (2026-12-22)

- **Game mode when a game uses the GPU** (off by default): game mode starts by itself when another program keeps the GPU busy, and ends a minute after the GPU is quiet again if the tray started it. A game installed by Steam, Epic, GOG, the Xbox app, EA, Ubisoft or Riot, or a program in exclusive full screen, starts it at once and keeps it on while the game runs, even quiet in a menu. `game_quiet_secs` in `settings.json` sets the quiet delay (60 s by default).
- Running a new version is enough to update: with **Start with Windows** ticked, it replaces the older copy Windows starts at sign-in, which used to come back after a restart.
- The menu no longer freezes for seconds when the node is slow to answer: everything that waits for the node now runs outside the menu's thread.
- A power cut while the settings are being saved no longer resets them, nor loses the models game mode has to load back.

## 0.3.0 (2026-12-18)

- Game mode keeps a model to load back until the node lists it again, asks again every minute (up to 5 tries), logs why `mesh-llm load` or `unload` failed, and the menu says "Loading models back..." or "Not sharing: no model loaded" instead of "Sharing with the mesh".
- **Game mode (free the GPU)** unloads the node's models (`mesh-llm unload`) and loads them back when it ends (`mesh-llm load`); it also pauses the node.
- The menu shows whether the node takes work from the mesh. **Pause**, **Pause until I am away** (5, 10 or 30 minutes without keyboard or mouse input) and **Pause on battery** hold the node through its local activity API; they need MeshLLM 0.81.0 with `[runtime.activity] enabled = true` in the node config, and the menu says when that is missing. Choices are kept in `%APPDATA%\MeshLLM Tray\settings.json`.
- Releases now carry a signed build provenance attestation (Sigstore). Check a download with `gh attestation verify mesh-llm-tray.exe --repo Mesh-LLM/mesh-llm-tray` (#3).
- OpenSSF Scorecard runs weekly and on pushes to master; its badge is in the README (#3).
- SECURITY.md explains how to report a vulnerability privately (#4).
- Dependabot keeps the Cargo and GitHub Actions dependencies up to date, and CodeQL analyses the Rust code and the workflows on every push and pull request (#4).
- Updated dependencies: tray-icon 0.28, tao 0.38, muda 0.22, serde_json and url (#4).
- Added CONTRIBUTING.md and this changelog; the README explains how to report bugs and contribute.
- CI fails on unformatted code (`cargo fmt --check`) and on any clippy warning (`cargo clippy --all-targets -- -D warnings`).
- The daily release job no longer pushes to `master`: it opens a pull request with the version bump, and merging it creates the tag and the release.

## 0.2.2 (2026-12-12)

- First automatic release, for mesh-llm v0.81.0. A daily job now checks for a new mesh-llm release, bumps the tray's patch version, records the mesh-llm version in `MESH_VERSION`, then builds, tests and publishes the exe (#2).
- CI runs `cargo test` and a smoke test that starts the release exe and checks it stays up (#2).
- No change to the app itself.

## 0.2.1 (2026-12-12)

- The exe and its `.sha256` are now built and published by GitHub Actions on Windows when a `vX.Y.Z` tag is pushed, instead of by hand. Pushes and pull requests build the exe as a workflow artifact (#1).
- No change to the app itself.

## 0.2.0 (2026-11-29)

First release from the Mesh-LLM organization, built from 4b308f9.

- **Start with Windows** copies the icon to `%LOCALAPPDATA%\Programs\MeshLLM Tray` and starts that copy, so the downloaded file can be deleted.
- The item is ticked only when the startup value really starts that copy; ticking it again repairs a value left pointing elsewhere.
- Only one icon runs per session.
- Tested on Windows 11 with MeshLLM 0.80.0.
