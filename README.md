<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-dark.svg">
  <img src="docs/assets/logo-light.svg" alt="Rustel" width="440">
</picture>

### Live-code music in your terminal.

A native live-coding music engine for [Strudel](https://strudel.cc), Tidal, Mondo, mini-notation, and experimental SuperCollider (`.scd`).
One small binary. No browser. No server.

[![License: AGPL-3.0-or-later](https://img.shields.io/badge/license-AGPL--3.0--or--later-c45ec8)](LICENSE)
[![Platforms: Linux, macOS, Windows](https://img.shields.io/badge/platforms-Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-6eb8c2)](rustelup/README.md)
[![Rust 1.100+](https://img.shields.io/badge/rust-1.100%2B-d8dde6)](docs/building.md)
[![Discord](https://img.shields.io/badge/discord-TZFM-5865F2?logo=discord&logoColor=white)](https://discord.gg/C8kAUU48gR)
[![Donate](https://img.shields.io/badge/donate-ETH%20%C2%B7%20SOL%20%C2%B7%20BTC-8a92b2)](#support-rustel)

[Website](https://rustel.cc) ·
[Discord](https://discord.gg/C8kAUU48gR) ·
[Install](rustelup/README.md) ·
[Studio guide](docs/studio.md) ·
[CLI guide](docs/cli.md) ·
[Compatibility](docs/compatibility.md) ·
[Support](#support-rustel)

<img src="docs/assets/studio.gif" alt="Rustel Studio plays a score, with a scope, a piano roll, and a spectrum under the patterns" width="800">

</div>

Rustel is a native Rust live-coding music engine for Linux, macOS, and Windows.
It runs [Strudel](https://strudel.cc) (`.strudel`), Tidal (`.tidal`), Mondo (`.mondo`),
mini-notation (`.mini`), and experimental SuperCollider (`.scd`) from the
command line, your preferred editor, or its embedded terminal Studio.

Play synths, samples, Csound orchestras, and VST3 instruments and effects. Control MIDI/OSC
devices, add live visuals, and export audio. No browser is required.

## About this fork (AI-assisted prototype)

This is an **AI-assisted experimental fork** of [tzfm/rustel](https://github.com/tzfm/rustel) exploring a self-contained solution for **collaborative live coding on a LAN**, inspired by [Troop](https://github.com/Qirky/Troop). It also includes a convenience NixOS `flake.nix` devShell and an optional Emacs/Base16 theme pack.

### 1. Built-in LAN collaboration (Troop-inspired)

Jam on a local network (or private VPN) directly inside Studio — no external relay server or browser needed:

- **Host**: open **Settings → Collaboration**, press `a`, choose **LAN (Troop)**, and enter a bind address with an evaluation mode (e.g. `http://0.0.0.0:57890?mode=anarchy`). Supported modes: `anarchy`, `democracy`, `dictatorship`, `turn-taking`. Then pick **Scene → Collab → Host…** and share the copied invitation link privately.
- **Guest**: no prior LAN server setup needed. Paste the link under **Scene → Collab → Join…**, or launch from the terminal:
  ```sh
  rustel studio --join '<invitation link>' --link
  ```
- **Privacy & sync**: invitation links (IP + 128-bit key) stay hidden by default in UI, dialogs, and logs (click the hidden link in the Collab panel to reveal/hide). Enable **Ableton Link** (`--link` or `Ctrl+P` → Link) on both machines for shared tempo/phase while the LAN room controls evaluation and room-wide Stop (`Ctrl+G` / `Ctrl+.`).
- Open the chosen TCP port (e.g. `57890`) in the host firewall on trusted private networks only (traffic is unencrypted WebSockets). Full details in [Studio guide — Hosting a LAN session](docs/studio.md#hosting-a-lan-session).

### 2. NixOS convenience `flake.nix`

Run directly inside the included Nix devShell (reads `rust-toolchain.toml` and provides the required graphics/audio runtime libraries):

```sh
git clone https://github.com/diegoveraniego/rustel.git
cd rustel
nix --extra-experimental-features 'nix-command flakes' develop -c \
  cargo run --locked --profile local -p rustel -- studio
```

Join a host with Ableton Link enabled:

```sh
nix --extra-experimental-features 'nix-command flakes' develop -c \
  cargo run --locked --profile local -p rustel -- studio --join '<invitation link>' --link
```

### 3. Optional 506 Emacs & Base16 themes pack

Install the ported JSON themes into `~/.rustel/themes` from the [lan-v0.1 release](https://github.com/diegoveraniego/rustel/releases/tag/lan-v0.1):

```sh
mkdir -p ~/.rustel/themes
curl -L https://github.com/diegoveraniego/rustel/releases/download/lan-v0.1/rustel-emacs-themes.tar.gz \
  | tar -xzf - -C ~/.rustel/themes
```

Open **Settings → Theme** in Studio to select any installed theme.

### Licensing & attribution

- **Rustel & this fork's code changes**: licensed under [AGPL-3.0-or-later](LICENSE), following upstream [tzfm/rustel](https://github.com/tzfm/rustel) (see [NOTICE.md](NOTICE.md)).
- **Inspiration**: LAN evaluation modes are inspired by [Troop](https://github.com/Qirky/Troop) (GPL-3.0); this implementation is written from scratch in Rust on top of Rustel's existing CRDT collab layer.
- **Optional theme pack (`rustel-emacs-themes.tar.gz`)**: palette ports converted to Rustel's JSON theme format from upstream theme projects — Base16 (378, MIT), Doom Emacs Themes (77, MIT), Doric Themes (28, GPL-3.0-or-later), GNU Emacs built-in themes (15, GPL-3.0-or-later), and Modus Themes (8, GPL-3.0-or-later). All rights and licenses remain with their respective authors.

## What you get

| | |
| --- | --- |
| **Four languages** | Strudel (`.strudel`), Tidal (`.tidal`), Mondo (`.mondo`), and experimental SuperCollider (`.scd`), with instant live switching in Studio. The command line also plays bare mini-notation (`.mini`). See [compatibility](docs/compatibility.md) for Strudel exceptions. |
| **Studio** | A terminal editor with live update, visuals, a mixer, and a key reference. A bad update leaves the last good score playing. |
| **Auto evaluate** | Apply valid edits after a typing pause while the set plays. Off by default. See [auto evaluate](docs/studio.md#auto-evaluate). |
| **Your editor** | Run `rustel play song.strudel --watch` in any editor, with built-in `rustel lsp --stdio` (used by the [VS Code extension](https://github.com/tzfm/rustel-vscode)), `rustel doc --all --json`, and live `--ui-events` telemetry and controls. See [integrations](docs/integrations.md). |
| **Session tapes** | Studio logs each installed update with its time. See [sessions](docs/sessions.md). |
| **Hardware** | Speakers, audio input, MIDI, OSC, and serial. MIDI clock can follow or lead. See [hardware](docs/hardware.md). |
| **Ableton Link** | Sync tempo with Ableton Live and other Link apps. Link also shares play and stop states. See [Link setup](docs/hardware.md#link). |
| **Plugins** | VST3 effects and instruments from a score: `.vsti("serum 2").vst("ott")`. See [plugins](docs/plugins.md). |
| **Visuals** | Scope, piano roll, spectrum, and [Hydra](docs/hydra.md) in the terminal. |
| **Offline render** | Export to WAV or MP3 with repeatable output. |

## Quick start

[Install Rustel](rustelup/README.md), then open Studio:

```sh
rustel studio
```

Try this pattern. It uses a built-in synth and needs no samples:

```js
note("c4 e4 g4").s("sine").gain(0.2)
```

Press **Ctrl+Enter** to save and play, and **Ctrl+.** to stop. If your
terminal cannot distinguish these keys, use **Ctrl+S** (or **F5**) to save
and play, and **Ctrl+G** (or **F8**) to stop. Studio shows the keys your
terminal supports in its menus and **Settings → Keybinds**.

Press **Ctrl+Q** twice to quit. Use Control on macOS too.

For automatic updates while playing, enable auto evaluate under Settings >
Live coding. Valid edits apply after a typing pause. See [auto evaluate](docs/studio.md#auto-evaluate).

A score also plays your VST3 plugins. `.vsti()` plays the notes on an
instrument plugin, and `.vst()` sends them through an effect plugin:

```js
note("c2 e2 g2").vsti("serum 2").vst("ott", { depth: 0.5 })
```

`rustel vst` lists the plugins on your machine. See [plugins](docs/plugins.md).

## Command line

Save the pattern above as `song.strudel`, then run:

```sh
rustel play song.strudel          # Play until Ctrl+C
rustel play song.strudel --watch  # Reload when you save the file
```

Check a score or export about 30 seconds of audio, rounded to a whole cycle:

```sh
rustel check song.strudel
rustel export song.strudel -o take.wav --duration 30s
```

To let reverb and delay tails finish, add a silence threshold:

```sh
rustel export song.strudel -o take.wav --duration 30s \
  --until-silence --silence-floor -60 --silence-hold 2
```

After the requested duration, this waits for **2 seconds** below **−60 dBFS**
(60 dB below full scale), once audio has reached that threshold. These are
the default threshold and hold time. Extra rendering stops after 60 seconds,
including for scores that never reach the threshold.

Run `rustel --help` for more commands. See the [CLI guide](docs/cli.md) for options.

## Build and test

Install Rust and the [platform build dependencies](docs/building.md).
From the repository root, build and start Studio:

```sh
cargo build --profile local -p rustel
cargo run --profile local -p rustel -- studio
```

Choose a build profile:

| Profile | Use |
| --- | --- |
| `dev` (no flag) | Unoptimized, with debug information; useful for debugging. |
| `local` (`--profile local`) | Optimized with thin LTO and incremental compilation for faster rebuilds; binaries can be larger than `release`. |
| `release` (`--release`) | Optimized with fat LTO across the whole program; takes longer to build. |

LTO means link-time optimization. See [build profiles](docs/building.md#build-profiles)
for the settings and output paths.

Run the standard workspace tests:

```sh
cargo test --workspace --all-targets --all-features --exclude rustel-studio-e2e -- --test-threads=1
```

Run Studio end-to-end tests, including the real terminal checks:

```sh
cargo build -p rustel
cargo test -p rustel-studio-e2e --features pty -- --test-threads=1
```

Run the audio corpus:

```sh
cargo test --release -p rustel-runtime --test e2e
```

These suites take longer, especially the first release build and sample
downloads. The corpus evaluates and renders every score, then compares
timing and audio with committed Rustel reference results. It requires
`--release`. Direct audio parity with strudel.cc is checked separately in
Firefox; see [what the goldens prove](CONTRIBUTING.md#what-the-goldens-prove).

### Run the main suites

The block below runs the main suites in one pass, cheapest first. It
does not run every CI step. `.github/workflows/ci.yml` also runs the
release panic check, the standalone engine consumer check, and builds
and tests with reduced feature sets.
[CONTRIBUTING](CONTRIBUTING.md#before-opening-a-pull-request) gives the
commands for the two script checks.

```sh
# Formatting
cargo fmt --all -- --check

# Lint
cargo clippy --workspace --all-targets --all-features -- -D warnings

# Workspace tests, every crate except the Studio terminal suite
cargo test --workspace --all-targets --all-features --exclude rustel-studio-e2e -- --test-threads=1

# The binary the Studio terminal suite drives - build it first
cargo build -p rustel

# Studio end-to-end tests in a real terminal
cargo test -p rustel-studio-e2e --features pty -- --test-threads=1

# Audio corpus against the reference goldens
cargo test --release -p rustel-runtime --test e2e
```

The Studio suite drives the `rustel` binary that the step before it builds,
so keep that order. Cargo stops at the first failing test binary, so one
failure can hide failures in the binaries after it. Fix the failure, then run
the remaining suites again.

The corpus selects its engine kernels from your CPU. CI also runs it once
with `RUSTEL_E2E_ACCELERATION=portable` to check the scalar reference kernels
against the same goldens. Add that run when you change the DSP kernels.

## Learn more

- [Guides by task](docs/README.md)
- [Studio guide](docs/studio.md) · [Installation and updates](rustelup/README.md)
- [VST3 plugins](docs/plugins.md) · [Csound](docs/csound.md) · [Hardware](docs/hardware.md)
- [Strudel compatibility](docs/compatibility.md) · [Engine overview](docs/overview.md)
- [Discord](https://discord.gg/C8kAUU48gR) · [Contributing](CONTRIBUTING.md) · [Security](SECURITY.md)

## Support Rustel

If Rustel is part of your music-making, consider a donation to support its
development. Any amount is appreciated.

**Ethereum and EVM chains**
```text
0x6900e16f4322130c54Ced2D80c12D396aA6d190f
```
**Solana**
```text
G4CDtCk27aR1inbFreVKX6JGiAd1sS2RJG4fAatyWyva
```
**Bitcoin**
```text
bc1q37fzxnvrf9s9vlynq9hfmk5tn48qurhs8k78ws
```

## License and credit

[AGPL-3.0-or-later](LICENSE). Rustel began as a port of
[Strudel](https://strudel.cc), which builds on [TidalCycles](https://tidalcycles.org/).
It is an independent project. See [NOTICE.md](NOTICE.md) for attribution.
