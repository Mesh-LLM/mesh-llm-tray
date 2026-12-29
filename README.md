# MeshLLM tray

[![OpenSSF Scorecard](https://api.scorecard.dev/projects/github.com/Mesh-LLM/mesh-llm-tray/badge)](https://scorecard.dev/viewer/?uri=github.com/Mesh-LLM/mesh-llm-tray)
[![OpenSSF Best Practices](https://www.bestpractices.dev/projects/18347/badge)](https://www.bestpractices.dev/projects/18347)

A Windows notification-area icon for a local [MeshLLM](https://github.com/Mesh-LLM/mesh-llm) node, for people who installed it with `install.ps1` and would rather not keep a terminal open.

<img width="414" height="409" alt="image" src="https://github.com/user-attachments/assets/2d39e7f6-3e98-47b9-8f5c-9839f71e53c0" />


- The MeshLLM logo in colour with a green badge while the node answers on `localhost:3131`, greyed otherwise. It checks every 3 seconds. A node that takes connections without answering for a minute shows as "MeshLLM does not answer". If its console and the port of its clients both stay silent for 10 minutes while it uses almost no processor, the tray restarts it through its scheduled task, at most once a day, and never during a game, a pause or a stop.
- **Open console** opens the web console in the default browser.
- **Start node** runs the background service `mesh-llm setup --service` installed (the `mesh-llm` scheduled task).
- **Stop node** lets the node's models finish the requests they are answering, for 30 seconds at most: it pauses the node, unloads its models, then ends it. The menu says `MeshLLM is stopping...` meanwhile, and **Quit** ends the node at once. It ends only the node on the console port the icon watches, while `mesh-llm stop` ends every node of the PC. When the background service runs that node, its scheduled task ends first, so the service does not start it again. The item is greyed when the node is not the tray's to end: one started as administrator, or one inside another application such as the MeshLLM app.
- **Start with Windows** copies the icon to `%LOCALAPPDATA%\Programs\MeshLLM Tray\` and adds a value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` that starts that copy, the list Windows' startup apps settings show. The item is ticked only when that value starts the copy, so a value left pointing at a moved file shows unticked and ticking it repairs it.
- One icon per session: starting it again while one runs does nothing.
- The second line of the menu says whether the node takes work from the mesh: sharing, paused and why, no model loaded, or stopped.

The pause items and game mode below come with the tray 0.3.0; 0.2.2 and earlier only show the status and start or stop the node.

- **Pause** stops the node taking work until you untick it. **Pause until I am away** does the same until nobody has touched the keyboard or mouse for the time picked under **Away after** (5, 10 or 30 minutes, 10 by default). The tray reads that idle time itself, in your session.
- **Game mode (free the GPU)** unloads the node's models with `mesh-llm unload`, so a game gets the GPU memory back, and loads them again with `mesh-llm load` when you untick it. A load that fails is asked for again every minute (up to 5 tries); one that is only slow gets 10 minutes first, so the node does not load the same model twice. The menu says when models are still being unloaded, still loaded because an unload failed, or being loaded back, and a failed command is written to `%TEMP%\mesh-llm-tray.log`. Models the node loads again meanwhile, after a restart for instance, are unloaded too. When the GPU refuses its memory to a model after a game because the card has started again since the node did, as an update of the NVIDIA driver makes it, the tray restarts the node once through its scheduled task, which gives it the card back. It also pauses the node, and works whatever the node config says.
- **Game mode when a game uses the GPU** (from 0.4.0, off by default) starts game mode by itself once another program has kept the GPU's 3D or compute engines above 15 % for about 6 seconds, read from the same `GPU Engine` counters as Task Manager. The node, its runtimes, the desktop compositor, browsers and desktop apps built on a browser (Claude, Discord, Teams) never count, and video decoding does not either. It also starts at once, within 3 seconds and before the game fills the GPU memory, when a game installed by Steam, Epic, GOG, the Xbox app, EA, Ubisoft or Riot runs (its folder says so; their launchers do not count), or when a program holds exclusive full screen. While such a game runs, game mode stays on even if the game sits quiet in a menu. Game mode ends by itself once no game runs and the GPU has been quiet for a minute (`game_quiet_secs` in `settings.json` changes that delay, from 10 to 3600 seconds; edit it while the tray is closed, which otherwise writes its own value back), but only when the tray started it: a game mode you turned on by hand stays until you untick it. If Windows restarts meanwhile, the tray leaves the models the node loads at startup alone until it sees a game again. If you untick game mode while the game still runs, it does not start again by itself until no game runs and the GPU has been quiet for that same delay. When a program that is no game starts it, click **Not a game: program.exe** just below: game mode ends and that program never counts again. The names are kept under `not_games` in `settings.json`; to take one back, remove it there while the tray is closed.
- **Pause on battery** (on by default) pauses while the PC runs on battery and resumes when it is plugged in again.
- **Quit** gives back what the tray would have given back later: it lifts a pause on battery or until you are away, and ends a game mode it started by itself, so the models load again. While the game still runs they stay unloaded: the tray loads them back after the game, the next time it starts. **Pause** and a game mode you turned on by hand stay as they are.

A pause uses the node's local activity API (`PUT /api/runtime/activity/override`), which needs MeshLLM 0.80.0 or later and this in the node's `config.toml`:

```toml
[runtime.activity]
enabled = true
```

Without it the node ignores the pause, and the menu says so. With the default `response = "pause_remote"`, a paused node stops taking work from the mesh and still answers your own requests; `response = "pause_all"` stops both, and `response = "reduce_priority"` stops nothing: it only lowers the priority of the node, and the menu says so. Models stay loaded during a pause. The tray repeats the pause after the node restarts, and keeps your choices in `%APPDATA%\MeshLLM Tray\settings.json`, so a pause also survives a restart of the tray. A file it cannot read, after an edit by hand for instance, is kept beside it as `settings.broken.json`. For a node on another console port, set `MESH_LLM_TRAY_CONSOLE_PORT`; **Start node** is then greyed, since the service only runs the node on port 3131.

It only uses what a person would: the console port and the node's local API, the scheduled task and the `mesh-llm` command. It talks to nothing but `localhost` and needs no administrator rights. No console window opens.

## Install

Download `mesh-llm-tray.exe` from the latest release, check it against the `.sha256` next to it, run it, and tick **Start with Windows** in its menu. The downloaded file can go after that. Windows 11 puts new icons behind the `^` arrow of the taskbar; drag it out to keep it visible.

### Verify a download

Releases from now on carry a signed build provenance attestation, which shows the exe was built by this repository's release workflow. With the GitHub CLI:

```bash
gh attestation verify mesh-llm-tray.exe --repo Mesh-LLM/mesh-llm-tray
```

To update, quit the running icon from its menu and run the new version. If **Start with Windows** is ticked, it replaces the copy Windows starts when that copy is older. Up to 0.3.0 that took unticking and ticking the item again.

## Build

```bash
cargo build --release
```

Run the tests with:

```bash
cargo test
```

Tested on Windows 11 with MeshLLM 0.80.0: status on a CPU node, Start and, up to the tray 0.4.1, Stop against the real background service. Pauses and game mode tested with MeshLLM 0.81.0 on a test node.

## Feedback and contributing

Report bugs and suggest features in [GitHub issues](https://github.com/Mesh-LLM/mesh-llm-tray/issues). For a security problem, follow [SECURITY.md](SECURITY.md) instead of opening an issue. Changes are welcome as pull requests; [CONTRIBUTING.md](CONTRIBUTING.md) explains the requirements, and [CHANGELOG.md](CHANGELOG.md) lists what changed in each release.

## Licence

MIT or Apache-2.0, at your option. The logo is the MeshLLM console favicon from [Mesh-LLM/mesh-llm](https://github.com/Mesh-LLM/mesh-llm) (Apache-2.0).
