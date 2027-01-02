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

See the [SoundKeeper Privacy Policy (日本語 / English)](PRIVACY_POLICY.md) for storage, removal, network and contact details.

This program will not transfer information to other networked systems unless specifically requested by the user or the person installing or operating it, except for the standalone version's automatic GitHub Releases update check at startup. Users can also request a check or approve a download from GitHub. The Microsoft Store manages MSIX updates. Settings and diagnostic logs stay local. SoundKeeper collects no personal information, telemetry or usage analytics and never transmits audio. Ko-fi and privacy links open in the default browser only on request.

The standalone executable and its release signing policy above are separate from Microsoft Store package signing.
