# vortex-mac

`vortex-mac` is a minimal, native macOS command-line mod manager modeled on Nexus Mods Vortex for native macOS Steam games. It stages mod archives outside the game folder, detects file conflicts across enabled mods, and deploys or purges them safely using APFS copy-on-write clones or symlinks.

## Inputs

Global flag / environment:

- `--root <DIR>` (optional): Directory holding `state.json` and `staging/`. Defaults to `$VORTEX_MAC_HOME` if set and non-empty, otherwise `$HOME/Library/Application Support/vortex-mac`.

Subcommands:

- `game add <game> <target_dir> [--domain <nexus_domain>]` — Register a game name pointing at an existing target directory, with an optional Nexus Mods domain (lowercased ASCII `[a-z0-9_-]+`, unique across registered games, e.g. `baldursgate3`, `hollowknightsilksong`, `stardewvalley`) for routing `nxm://` links and enabling game-specific adapters.
- `game scan [--steam-dir <DIR>] [--documents-dir <DIR>]` — Read-only discovery of supported native macOS Steam games under `<steam_dir>` (defaults to `$HOME/Library/Application Support/Steam/steamapps/common`) and user documents under `<documents_dir>` (defaults to `$HOME/Documents`). Currently recognizes `baldursgate3` (target `<documents_dir>/Larian Studios/Baldur's Gate 3/Mods`), `hollowknightsilksong` (target `<steam_dir>/Hollow Knight Silksong/BepInEx/plugins`), and `stardewvalley` (target `<steam_dir>/Stardew Valley/Contents/MacOS/Mods`). Never modifies `state.json`.
- `game list` — List registered games in alphabetical order.
- `game remove <game>` — Unregister a game and remove its staging directory (refuses if files are currently deployed).
- `mod install <game> <source> [--name <mod_name>] [--strip-root] [--fomod-defaults] [--fomod-select <option>]...` — Install a `.zip`, `.7z`, or `.rar` archive, or a directory, into `staging/<game>/<mod_name>/` as an enabled mod at the highest priority (end of list). Archive format is detected by magic bytes. Defaults `<mod_name>` to the file stem of `<source>` (or directory name for directories). Ignores `__MACOSX/` entries and `.DS_Store` files, and rejects path traversal (`..`, absolute paths, drive prefixes, NUL bytes) and symlinks inside archives. With `--strip-root`, if all staged files live under a single top-level directory (no root-level files and no second top-level directory), unwrap that one top-level directory; otherwise leave the layout unchanged. When `fomod/ModuleConfig.xml` (case-insensitive) is present and `--fomod-defaults` or `--fomod-select <option>` is passed, parse FOMOD steps/options and install only `<requiredInstallFiles>` plus the selected options' `<file>`/`<folder>` mappings (all XML paths sanitized against traversal).
- `mod list <game>` — List installed mods in priority order (`1..=N`, where higher priority wins conflicts).
- `mod enable <game> <mod>` — Enable an installed mod.
- `mod disable <game> <mod>` — Disable an installed mod.
- `mod order <game> <mod> <priority>` — Move `<mod>` to 1-based priority position (`1..=N`).
- `mod remove <game> <mod>` — Delete a mod from staging and state (refuses if `<mod>` currently owns deployed files).
- `conflicts <game>` — List every relative path claimed by two or more enabled mods, in lexicographical order, with the winning mod and claiming mods from lowest to highest priority.
- `deploy <game> [--method clone|symlink]` — Deploy all enabled mods to `<target_dir>` (default method: `clone`, using APFS copy-on-write reflink with copy fallback; `symlink` creates symlinks to absolute staged paths). Removes previously tracked deployed files first and refuses before writing if any destination path already exists on disk as an unmanaged file. For games with a registered post-deploy adapter (`domain = baldursgate3`), backs up `<target_dir>/../PlayerProfiles/Public/modsettings.lsx` into `<root>/backups/<game>/modsettings.lsx` before first edit and writes enabled mods' `info.json` module descriptors into `modsettings.lsx` atomically.
- `purge <game>` — Remove all tracked deployed files from `<target_dir>`, pruning empty directories created inside `<target_dir>`, without touching unmanaged files or `<target_dir>` itself. For games with a backed-up adapter config (`<root>/backups/<game>/modsettings.lsx`), restores the original config verbatim and removes the backup.
- `auth set [api_key]` — Store a Nexus Mods API key in `<root>/auth.key` with `0600` permissions (reads trimmed key from stdin if omitted; never logged or stored in `state.json`).
- `auth status` — Report whether a Nexus Mods API key is configured (checks `$NEXUS_API_KEY` or `<root>/auth.key`; never prints the key).
- `auth clear` — Remove `<root>/auth.key`.
- `nxm parse <url>` — Offline parser for `nxm://<domain>/mods/<mod_id>/files/<file_id>[?key=...&expires=...&user_id=...]`.
- `nxm handle <url> [--deploy] [--strip-root]` — Parse `<url>`, route `<domain>` to the registered game, resolve the download URL via the Nexus Mods API (`GET /v1/games/{domain}/mods/{mod_id}/files/{file_id}/download_link.json`), download the archive into `<root>/downloads/`, run `mod install`, and optionally `deploy`. On HTTP `403` (free Nexus account), exit `1` with the browser download URL and `watch` fallback command.
- `watch <game> [--dir <DIR>] [--deploy] [--strip-root]` — Watch `<DIR>` (defaults to `$HOME/Downloads`) for newly completed `.zip`, `.7z`, or `.rar` mod archives and install them into `<game>` (and optionally `deploy`).

Names (`<game>`, `<mod_name>`) must be non-empty, must not be `.` or `..`, and must not contain `/`, `\`, or NUL. Unicode names and filenames (e.g. `İstanbul`, `straße`, emoji) are preserved as UTF-8.

Standard input is not read, except by `auth set` when no key argument is passed.

## Outputs

State files under `<root>`:

- `state.json`: Pretty-printed JSON with a trailing newline:
  `{"games": {"<game>": {"target": "<path>", "domain": "<nexus_domain>", "mods": [{"name": "...", "enabled": true}], "deployed": {"<rel_path>": "<mod_name>"}}}}`
  (`domain` is omitted when unset; `games` and `deployed` sorted by key; `mods` ordered from lowest priority `1` to highest priority `N`). Written atomically via temp file and rename.
- `auth.key`: Optional Nexus Mods API key file with `0600` permissions (never written to `state.json`).
- `downloads/...`: Archives downloaded by `nxm handle`.
- `backups/<game>/...`: Pre-deploy backups of game adapter config files (e.g. `modsettings.lsx`) restored on `purge`.
- `staging/<game>/<mod_name>/...`: Staged mod files.

Standard output (exit code `0`):

- `game add`: `added game <game> -> <target_dir>\n` (or `added game <game> -> <target_dir> (domain: <nexus_domain>)\n` when `--domain` is set)
- `game scan`: `<game>\t<domain>\t<target_dir>\n` per discovered native macOS Steam game in alphabetical order, or `no supported games found\n`
- `game list`: `<game>\t<target_dir>\t<N> <mod|mods> (<E> enabled)\n` per game, or `no games registered\n`
- `game remove`: `removed game <game>\n`
- `mod install`: `installed mod <mod_name> (<N> <file|files>)\n`
- `mod list`: `<priority>\t<enabled|disabled>\t<mod_name>\n` per mod, or `no mods installed for <game>\n`
- `mod enable` / `mod disable`: `enabled mod <mod>\n` / `disabled mod <mod>\n`
- `mod order`: `moved mod <mod> to priority <priority>\n`
- `mod remove`: `removed mod <mod>\n`
- `conflicts`: `<rel_path>\twinner=<mod>\tmods=<m1>,<m2>,...\n` per conflicting path, or `no conflicts\n`
- `deploy`: `deployed <N> <file|files> to <target_dir> (<method>)\n`
- `purge`: `purged <N> <file|files> from <target_dir>\n`
- `auth set` / `auth clear`: `saved nexus api key\n` / `cleared nexus api key\n`
- `auth status`: `nexus api key: configured\n` or `nexus api key: not configured\n`
- `nxm parse`: `key=value\n` lines in order: `domain`, `mod_id`, `file_id`, followed by optional `key`, `expires`, `user_id` when present.
- `nxm handle`: prints `mod install` output (and `deploy` output if `--deploy` is passed).

## Errors

- CLI usage errors (no subcommand, unknown flag, missing required argument): written to `stderr`, exit code `2`.
- Application errors (missing game/mod/directory, duplicate name or domain, invalid name or domain, unsupported or corrupt archive, empty archive/directory, unsafe archive path / zip slip, symlink escaping source directory, unmanaged file at deploy target, priority out of range, removing a game or mod with deployed files, invalid `nxm://` URL, unregistered Nexus domain, missing API key, HTTP 401/403/429/network error): `error: <message>\n` written to `stderr`, exit code `1`. No partial writes to `<target_dir>` or `state.json`.

## Out of scope

- CrossOver / Whisky / Windows translation-layer bottle scanning.
- Multiple profiles per game.
- Game-specific load-order sorting tools (LOOT).

## Open questions

- [x] Interface for v1: CLI first (matches `rust-anything spec check` directly).
- [x] Target game setup for v1: Generic game/folder manager (works for native macOS games and CrossOver/Whisky bottles).
- [x] Features for v1: Local mod archive install, enable/disable, conflict detection, and safe deploy/purge (APFS clones/symlinks).
