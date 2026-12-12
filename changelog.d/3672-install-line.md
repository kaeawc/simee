---
kind: added
---
One install line per host (#3672): `curl -fsSL https://github.com/auto-mobile-oss/simee/releases/latest/download/install.sh | sh`
on macOS (Apple silicon) and Linux, `irm https://github.com/auto-mobile-oss/simee/releases/latest/download/install.ps1 | iex`
on Windows. Each checks the archive against its `.sha256` before unpacking it, installs for the
current user (`~/.simee/bin`, `%LOCALAPPDATA%\Programs\simee`) with no sudo or administrator,
adds it to PATH, and runs `simee setup` when the release has it (`--no-setup` / `-NoSetup` to
skip). On macOS the curl-downloaded `emu` carries no quarantine, so it runs with no Gatekeeper step.
