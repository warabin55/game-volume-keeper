# Code signing policy

**Free code signing provided by SignPath.io, certificate by SignPath Foundation.**

## What gets signed

Code signing applies only to the official release binaries of GameVolumeKeeper:

- **Project / repository:** [warabin55/game-volume-keeper](https://github.com/warabin55/game-volume-keeper) (the official repository)
- **Artifact:** `GameVolumeKeeper.exe` — the single-file Windows executable. The v0.3.4 migration release also publishes the same binary under the legacy updater asset name, `GameVolumeKeeper-Rust.exe`.
- **Build source:** binaries built exclusively by the GitHub Actions release workflow [`.github/workflows/release.yml`](https://github.com/warabin55/game-volume-keeper/blob/main/.github/workflows/release.yml) from the tagged source in this repository.

No other artifacts, builds, forks, or binaries produced outside this workflow are signed with this certificate.

> The current Rust release workflow produces a build provenance attestation and SHA-256 checksum, not an Authenticode signature. Check the specific release and the executable's digital signature to determine whether a particular build is signed.

## Team roles

The team responsible for code signing is the same team that develops and maintains the project and owns the source repository. All three roles are held by the repository owner:

| Role | Member |
| --- | --- |
| Authors (committers) | [@warabin55](https://github.com/warabin55) |
| Reviewers | [@warabin55](https://github.com/warabin55) |
| Approvers | [@warabin55](https://github.com/warabin55) |

All team members use multi-factor authentication for both GitHub and SignPath access.

## Privacy policy

This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it, except for checking GitHub Releases (github.com / api.github.com) for application updates at startup or when manually triggered by the user. Settings and logs are stored locally only; no telemetry, analytics, or personal data is collected or transmitted.

The Rust version stores `config.json` and diagnostic logs in `%LOCALAPPDATA%\GameVolumeKeeper-Rust`. To uninstall it, turn off Windows startup in the app, exit from the tray and remove the executable. Keep the settings directory for future use or back it up before removing it.
