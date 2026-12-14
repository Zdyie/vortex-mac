<div align="center">
  <img src="docs/icon.png" width="96" height="96" alt="VortexMac icon" />
  <h1>VortexMac</h1>
  <p><strong>A fast, native macOS mod manager for Steam games — SwiftUI app + Rust engine, powered by APFS copy-on-write clones.</strong></p>
  <p>
    <a href="https://github.com/Zdyie/vortex-mac/releases/latest">
      <img src="https://img.shields.io/github/v/release/Zdyie/vortex-mac?include_prereleases&label=download" alt="Latest Release" />
    </a>
    <a href="https://github.com/Zdyie/vortex-mac/actions/workflows/ci.yml">
      <img src="https://github.com/Zdyie/vortex-mac/actions/workflows/ci.yml/badge.svg" alt="CI" />
    </a>
    <img src="https://img.shields.io/badge/macOS-14%2B-000000?logo=apple&logoColor=white" alt="macOS 14+" />
    <img src="https://img.shields.io/badge/SwiftUI%20%2B%20Rust-F05138?logo=rust&logoColor=white" alt="SwiftUI + Rust" />
    <a href="LICENSE">
      <img src="https://img.shields.io/badge/license-MIT-blue" alt="MIT License" />
    </a>
  </p>
  <p>
    <img src="docs/screenshot.png" alt="VortexMac 3-pane macOS interface showing Hollow Knight Silksong mods and conflict resolution" width="900" />
  </p>
</div>

> [!NOTE]
> Unofficial, community-built project inspired by Nexus Mods Vortex — not affiliated with or endorsed by Nexus Mods.

---

## Features

- **Native macOS UI + Zero-Bloat Core** — 3-pane SwiftUI desktop app (`VortexMac.app`) backed by a standalone Rust engine (`vortex-mac`). No Electron, no Wine wrapper.
- **Instant APFS Clone Deployment** — Stages mods outside your game folder and deploys via APFS copy-on-write clones (`clonefile`, zero extra disk usage) or symlinks. Pre-flight checks refuse to overwrite vanilla files, and **Purge** removes only tracked files cleanly.
- **Real-World Archives & FOMOD** — Pure-Rust `.zip`, `.7z`, and `.rar` extraction with automatic single-folder unwrapping (`--strip-root`) and interactive `fomod/ModuleConfig.xml` installer support.
- **Nexus Mods `nxm://` + Free Account Watcher** — Registers as macOS's native `nxm://` URL handler for one-click downloads, plus an automatic `~/Downloads` watcher for free Nexus accounts.
- **Priority, Conflicts & Game Adapters** — Drag-and-drop load order with case-insensitive APFS conflict detection, plus automatic *Baldur's Gate 3* `modsettings.lsx` sync with backup and restore on purge.

---

## How It Works

```mermaid
flowchart LR
    A["Nexus Mods (nxm:// or ~/Downloads)"] --> B["VortexMac.app (SwiftUI + Rust)"]
    B --> C["Staging Folder"]
    C -->|"Priority & Conflicts"| D["APFS Clone / Symlink"]
    D --> E["Game Mods Folder"]
```

---

## Quick Start

### Download Prebuilt App (macOS 14+, Apple Silicon)
1. Grab **`VortexMac-*.zip`** from [**Releases**](https://github.com/Zdyie/vortex-mac/releases/latest), unzip it, and move `VortexMac.app` to `/Applications`.
2. Since builds aren't Apple-notarized yet, clear Gatekeeper quarantine once in Terminal:
   ```sh
   xattr -cr /Applications/VortexMac.app
   ```
3. Open **VortexMac** from Applications.

### Build from Source
Requires **macOS 14+**, **Xcode Command Line Tools** (`xcode-select --install`), and **Rust** (`cargo`):
```sh
git clone https://github.com/Zdyie/vortex-mac.git
cd vortex-mac
./scripts/build-app.sh
open VortexMac.app
```

`build-app.sh` compiles the Rust CLI + bridge, builds the native SwiftUI `VortexMac.app`, and registers the `nxm://` URL scheme with macOS Launch Services.

### CLI Only
```sh
cargo install --path .
vortex-mac --help
```

---

## Mod Loaders on macOS

VortexMac stages and deploys files into a game's mods directory. Whether the game itself needs a mod loader depends on the title:

| Game Type | Loader Required | VortexMac Target Folder |
| --- | --- | --- |
| **Built-in mod support** (*Baldur's Gate 3*) | None (`--domain baldursgate3` auto-syncs `modsettings.lsx`) | `~/Documents/Larian Studios/Baldur's Gate 3/Mods` |
| **Unity Mono games** (*Hollow Knight: Silksong*, etc.) | **BepInEx 5 macOS Universal** (`libdoorstop.dylib` + `run_bepinex.sh`) | `<game folder>/BepInEx/plugins` |
| **Game-specific loaders** (*Stardew Valley*) | **SMAPI** | `<game folder>/Contents/MacOS/Mods` |

<details>
<summary><strong>Setting up BepInEx for Unity Mono games on macOS (click to expand)</strong></summary>

1. Download **`BepInEx_macos_universal`** from [BepInEx Releases](https://github.com/BepInEx/BepInEx/releases) *(do not use Windows `winhttp.dll` packs on macOS)*.
2. Extract it directly into the game's root folder (next to the `.app` bundle), make the launcher executable, and clear macOS quarantine:
   ```sh
   chmod +x run_bepinex.sh
   xattr -dr com.apple.quarantine libdoorstop.dylib BepInEx run_bepinex.sh
   ```
3. In **Steam → Properties → General → Launch Options**, set:
   ```sh
   "/path/to/game/run_bepinex.sh" %command%
   ```
4. Register `<game folder>/BepInEx/plugins` as the target folder in VortexMac.

</details>

---

## CLI Reference

<details>
<summary><strong>Show full CLI workflow</strong></summary>

```sh
# 1. Discover supported native macOS Steam games (read-only)
vortex-mac game scan

# 2. Register a game's mod directory (with optional Nexus Mods domain)
vortex-mac game add bg3 "$HOME/Documents/Larian Studios/Baldur's Gate 3/Mods" --domain baldursgate3
vortex-mac game add silksong "$HOME/Library/Application Support/Steam/steamapps/common/Hollow Knight Silksong/BepInEx/plugins" --domain hollowknightsilksong

# 3. Install mods (.zip, .7z, .rar, directories, --strip-root, or FOMOD)
vortex-mac mod install bg3 ~/Downloads/cool-mod.7z --strip-root
vortex-mac mod install silksong ~/Downloads/theme-fomod.zip --fomod-defaults

# 4. Inspect priority & conflicts (higher priority number wins)
vortex-mac mod list bg3
vortex-mac conflicts bg3
vortex-mac mod order bg3 cool-mod 1

# 5. Deploy (APFS clone by default, or --method symlink) & safe purge
vortex-mac deploy bg3
vortex-mac purge bg3

# 6. Nexus Mods API key, nxm:// handler, and free-account Downloads watcher
vortex-mac auth set
./scripts/register-nxm.sh
vortex-mac watch bg3 --deploy
```

State, downloads, backups, and staged mods live in `~/Library/Application Support/vortex-mac` by default (override with `--root <dir>` or `VORTEX_MAC_HOME`).

</details>

---

## Safety & Verification

- **Atomic state & locking** — `state.json` is written via temp-file + `fsync` + `rename` under an advisory file lock, with full rollback on mid-deploy failure.
- **Archive & credential hardening** — Blocks zip-slip (`..`), absolute paths, Windows drive prefixes, archive symlinks, and decompression bombs; stores Nexus API keys at `0600` outside `state.json`.
- **Zero `unsafe` Rust** — Verified by 31 unit/property tests (`proptest`) and 26 black-box spec cases ([spec/SPEC.md](spec/SPEC.md)):
  ```sh
  cargo test --features gui
  rust-anything spec check .
  ```

## License

MIT — see [LICENSE](LICENSE).
