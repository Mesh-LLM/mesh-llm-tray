# MeshLLM tray

[![OpenSSF Scorecard](https://api.scorecard.dev/projects/github.com/Mesh-LLM/mesh-llm-tray/badge)](https://scorecard.dev/viewer/?uri=github.com/Mesh-LLM/mesh-llm-tray)
[![OpenSSF Best Practices](https://www.bestpractices.dev/projects/18347/badge)](https://www.bestpractices.dev/projects/18347)

A Windows notification-area icon for a local [MeshLLM](https://github.com/Mesh-LLM/mesh-llm) node, for people who installed it with `install.ps1` and would rather not keep a terminal open.

<img width="414" height="409" alt="image" src="https://github.com/user-attachments/assets/2d39e7f6-3e98-47b9-8f5c-9839f71e53c0" />


- The MeshLLM logo in colour with a green badge while the node answers on `localhost:3131`, greyed otherwise. It checks every 3 seconds.
- **Open console** opens the web console in the default browser.
- **Start node** runs the background service `mesh-llm setup --service` installed (the `mesh-llm` scheduled task).
- **Stop node** runs `mesh-llm stop` with the node's own `mesh-llm.exe` (read from its `owner.json`), so an older install on `PATH` never handles a newer node. `stop` ends the service first, so it does not restart the node.
- **Start with Windows** copies the icon to `%LOCALAPPDATA%\Programs\MeshLLM Tray\` and adds a value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` that starts that copy, the list Windows' startup apps settings show. The item is ticked only when that value starts the copy, so a value left pointing at a moved file shows unticked and ticking it repairs it.
- One icon per session: starting it again while one runs does nothing.

It only uses what a person would: the console port, the scheduled task and the `mesh-llm` command. No console window opens.

## Install

Download `mesh-llm-tray.exe` from the latest release, check it against the `.sha256` next to it, run it, and tick **Start with Windows** in its menu. The downloaded file can go after that. Windows 11 puts new icons behind the `^` arrow of the taskbar; drag it out to keep it visible.

### Verify a download

Releases from now on carry a signed build provenance attestation, which shows the exe was built by this repository's release workflow. With the GitHub CLI:

```bash
gh attestation verify mesh-llm-tray.exe --repo Mesh-LLM/mesh-llm-tray
```

To update, quit the running icon from its menu, run the new version and tick **Start with Windows** again.

## Build

```bash
cargo build --release
```

Run the tests with:

```bash
cargo test
```

Tested on Windows 11 with MeshLLM 0.80.0: status on a CPU node, Stop and Start against the real background service.

## Feedback and contributing

Report bugs and suggest features in [GitHub issues](https://github.com/Mesh-LLM/mesh-llm-tray/issues). For a security problem, follow [SECURITY.md](SECURITY.md) instead of opening an issue. Changes are welcome as pull requests; [CONTRIBUTING.md](CONTRIBUTING.md) explains the requirements, and [CHANGELOG.md](CHANGELOG.md) lists what changed in each release.

## Licence

MIT or Apache-2.0, at your option. The logo is the MeshLLM console favicon from [Mesh-LLM/mesh-llm](https://github.com/Mesh-LLM/mesh-llm) (Apache-2.0).
