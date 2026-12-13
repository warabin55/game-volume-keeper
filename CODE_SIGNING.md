# Code signing policy

**Free code signing provided by SignPath.io, certificate by SignPath Foundation.**

## What gets signed

Code signing applies only to the official release binaries of GameVolumeKeeper:

- **Project / repository:** [warabin55/game-volume-keeper](https://github.com/warabin55/game-volume-keeper) (the official repository)
- **Artifact:** `GameVolumeKeeper.exe` — the single-file Windows executable
- **Build source:** binaries built exclusively by the GitHub Actions release workflow [`.github/workflows/release.yml`](https://github.com/warabin55/game-volume-keeper/blob/main/.github/workflows/release.yml) on a clean `windows-latest` runner, from the tagged source in this repository.

No other artifacts, builds, forks, or binaries produced outside this workflow are signed with this certificate.

> **Status: application in progress.** GameVolumeKeeper has applied for the free SignPath Foundation code signing program and is awaiting approval. Until that approval, released executables are **unsigned** (they are, however, built on GitHub Actions with build provenance attestation). Once the application is approved, release binaries will be signed, and this document and the download instructions will be updated to say so.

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

Settings are written to `data/config.json` and logs to `logs/game-volume-keeper.log`, both in the folder the executable runs from. Uninstalling means turning off "Start with Windows" (if enabled) and deleting that folder.
