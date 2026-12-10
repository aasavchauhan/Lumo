# Lumo — Roadmap & Branch Workflow

Fork of [PixelPerch](https://github.com/Rover1218/PixelPerch) (`aasavchauhan/Lumo`).

## Branches & Protection

- `main`: protected (PR required, no force push). Never commit directly.
- `develop`: integration branch for daily work.
- `rebrand/lumo-v1`, `feat/<name>`, `exp/<name>`: short-lived work branches from `develop`.

### Remotes

- `origin`: `https://github.com/aasavchauhan/Lumo.git`
- `upstream`: `https://github.com/Rover1218/PixelPerch.git`

## Daily Workflow

```powershell
git checkout develop
git pull origin develop
git checkout -b feat/<job-name>
# ... small commits ...
git push -u origin feat/<job-name>
# Open PR: feat/<job-name> -> develop -> merge -> delete branch
```

### Weekly Upstream Sync

```powershell
git fetch upstream
# Merge upstream/main -> main via PR, then merge main -> develop
```

## Milestones & Issues

### v0.1 Rebrand
- **#1 Rebrand to Lumo** (`polish`)
  - [x] `Cargo.toml`: package name, description, version
  - [x] README: title and install steps say Lumo (screenshots in docs/pictures still show PixelPerch - re-render pending)
  - [x] Settings + tray + window title say Lumo
  - [x] Exe name `pixelperch.exe` -> `lumo.exe`
  - [x] Keep MIT licence + Rover1218 credit
  - [x] Baseline build passes on this branch first (`cargo build --release`)
- **#9 Baseline build + upstream sync** (`feature`, `upstream-sync`)
  - [x] `cargo build --release` passes on this branch (verified 2026-12-10; `cargo check` and `cargo test` also pass)
  - [ ] `scripts\install.ps1` runs, pill appears on screen
  - [ ] Weekly: `git fetch upstream` -> merge `upstream/main` into `main`, then into `develop`

### v0.2 Home Polish
- **#2 Home dashboard (Vayli-style)** (`feature`, `polish`)
  - [ ] One screen: Clock + System rings + Screen Time + Clipboard + Notes + Now Playing
  - [ ] Big numbers, consistent card size / spacing / font
  - [ ] Fix truncation (clipboard / notes / now-playing previews)
  - [ ] Accent: teal, not Vayli orange
- **#3 System page polish** (`polish`)
  - [ ] Battery % + Battery Health
  - [ ] Network: Wi-Fi name, speed, live up/down + small graph
  - [x] Performance: CPU / RAM / Disk with sparklines (rings + details row added 2026-12-11; battery, Wi-Fi name and volume need new data sources, not done)
  - [ ] Volume slider with device name
- **#4 Clipboard redesign** (`polish`)
  - [x] Filters with counts: All / Text / Images / Links (counts added 2026-12-11; Files tab also exists)
  - [x] Search, pin, delete
  - [x] Detail pane + big Copy button (added 2026-12-11; card click now selects instead of copying)

### v0.3 Drop
- **#5 Phone-to-PC Drop (Vayli Drop style)** (`feature`)
  - [ ] Phone -> PC transfer on same Wi-Fi (QR to connect)
  - [ ] No account, no cloud upload — local network only
  - [ ] First killer feature: do this before Live Activities
- **#6 Live Activities** (`feature`)
  - [ ] Music / timer / volume live in the island
  - [ ] Compact now-playing, custom message

### Experimental (No Milestone)
- **#7 Edge Light** (`experimental`)
  - [ ] Glow from album art / screen edge
  - [ ] Stays on `exp/edge-light` until stable — never merge to `develop` early
- **#8 Mascot / Pet** (`experimental`)
  - [ ] Own mascot, not a Vayli Pet copy
  - [ ] Stays on `exp/mascot` until stable

## Labels & Board

- Labels: `feature`, `polish`, `bug`, `experimental`, `revert`, `upstream-sync`
- Project board columns: **Backlog -> In Progress -> Review -> Done**
  - Backlog: new issues
  - In Progress: branch created
  - Review: PR open against `develop`
  - Done: merged

## Revert Cheat Sheet

- Wrong PR merged: GitHub PR page -> **Revert**
- One bad commit: `git revert <commit-hash>` (keep history)
- Whole branch broken: delete branch (`main` untouched)
- Failed experiment: delete `exp/...` branch
