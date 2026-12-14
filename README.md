# vortex-mac

Native macOS mod manager (SwiftUI app + Rust CLI) inspired by Nexus Mods Vortex for native macOS Steam games. Stages `.zip`, `.7z`, `.rar` archives (including FOMOD XML installers) and directories outside your game folder, detects conflicts across enabled mods, handles Nexus Mods `nxm://` downloads, and deploys or purges safely via APFS copy-on-write clones or symlinks.

> **Disclaimer:** Unofficial, community-built project — not affiliated with or endorsed by Nexus Mods or Vortex.

## Requirements

- macOS 14 (Sonoma) or newer
- Xcode Command Line Tools (`xcode-select --install`, for `swiftc`)
- Rust toolchain (`rustup` / `cargo`)

## Build & Run

```sh
# Build and register VortexMac.app (native SwiftUI 3-pane macOS app + CLI + nxm:// handler)
./scripts/build-app.sh
open VortexMac.app

# Build CLI only
cargo build --release --bin vortex-mac
./target/release/vortex-mac --help
```

Or install the CLI on `PATH`:

```sh
cargo install --path .
```

## Mod Loaders on macOS

`vortex-mac` manages and deploys mod files into a game's mods folder; whether the game itself needs a mod loader depends on the game:

| Game Type | Loader Needed | VortexMac Target Folder |
| --- | --- | --- |
| **Built-in mod support** (e.g., *Baldur's Gate 3*) | None (`--domain baldursgate3` syncs `modsettings.lsx` automatically) | `~/Documents/Larian Studios/Baldur's Gate 3/Mods` |
| **Unity Mono games** (e.g., *Hollow Knight: Silksong*) | **BepInEx 5 macOS Universal** (`libdoorstop.dylib` + `run_bepinex.sh`, *not* Windows `winhttp.dll`) | `<game folder>/BepInEx/plugins` |
| **Game-specific loaders** (e.g., *Stardew Valley*) | **SMAPI** | `<game folder>/Contents/MacOS/Mods` |

For Unity Mono games using BepInEx on macOS:
1. Extract **`BepInEx_macos_universal`** directly into the game's root folder (next to the `.app` bundle), make `run_bepinex.sh` executable (`chmod +x`), and clear macOS quarantine (`xattr -dr com.apple.quarantine libdoorstop.dylib BepInEx run_bepinex.sh`).
2. In Steam, open the game's **Properties → General → Launch Options** and set:
   ```sh
   "/path/to/game/run_bepinex.sh" %command%
   ```
3. Point `vortex-mac` at `<game folder>/BepInEx/plugins` (not the game root).

## Quick Usage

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

## Verify with `rust-anything`

```sh
rust-anything spec check .
```

Full specification: [spec/SPEC.md](spec/SPEC.md).

## License

MIT — see [LICENSE](LICENSE).
