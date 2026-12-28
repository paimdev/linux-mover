# linux-mover

A tool for migrating a Linux install from one disk to another (originally built to move a CachyOS/btrfs install from a SATA SSD to an NVMe drive), with a GUI wizard on top of a scriptable CLI/engine.

## Why this exists

A full 1:1 disk clone assumes the destination is at least as large as the source. That's often not true when upgrading to a smaller, faster drive — e.g. moving a 927GB SATA install to a 477GB NVMe. This tool is built around **selective migration**: you choose which subvolumes/paths move (typically the OS + apps) and which stay behind on the original drive (typically bulk personal data), rather than assuming everything fits.

## Architecture

Three-crate Cargo workspace:

- **`mover-core`** — all domain logic, no UI. Disk/btrfs discovery, the `MigrationPlan` model, space-fit validation, and a `Step`-based execution engine (partition → format → copy → fstab rewrite → bootloader install) that can run in dry-run mode (logs the exact commands it would run, executes nothing) or for real.
- **`mover-cli`** — thin binary wrapping `mover-core`. Runs standalone from a TTY/live environment, independent of the GUI. Expects to already be running as root there.
- **`mover-gui`** — Tauri app. Runs unprivileged; calls `mover-core` in-process for read-only steps (discovery, plan building, dry-run preview), and escalates privilege only for the actual destructive run by spawning `pkexec mover-cli execute ...` and streaming its structured JSON-lines output into a live progress/log view.

## Safety model

- The tool refuses to target any disk backing the currently mounted `/` or `/boot` — you cannot accidentally point it at your current boot disk.
- Confirming a destructive run requires typing back the exact target device node and model string, not just a checkbox.
- The original source drive is never written to. "Retire the old drive" is a conscious manual decision for later, not a feature of this tool.
- Dry-run is the default mode during development: every real-execution feature gets exercised in dry-run first, with full logs reviewed, before it's ever run for real against hardware.
- All destructive logic lives in `mover-core`, shared by both the CLI and the GUI's privileged child process — there is exactly one implementation of the dangerous parts, not one per front-end.

## Development

```sh
cargo build --workspace     # build mover-core + mover-cli + mover-gui (Rust side)
cd mover-gui && npm install && npm run tauri dev   # GUI dev mode
```

## Branching

- `main` — stable, release-only.
- `develop` — integration branch; day-to-day work and milestone commits land here, promoted to `main` once verified.
