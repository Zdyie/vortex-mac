use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use vortex_mac::{
    DeployMethod, InstallOptions, NEXUS_API_BASE, auth_clear, auth_set, auth_status, conflicts,
    deploy, game_add, game_list, game_remove, game_scan, mod_install, mod_list, mod_order,
    mod_remove, mod_set_enabled, nxm_handle_with_base, nxm_parse, purge, resolve_root,
    watch_downloads,
};

#[derive(Parser)]
#[command(
    name = "vortex-mac",
    version,
    about = "Minimal native macOS mod manager"
)]
struct Cli {
    /// Directory storing state.json and staging/ (defaults to $VORTEX_MAC_HOME or ~/Library/Application Support/vortex-mac)
    #[arg(long, global = true)]
    root: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Manage registered games
    Game {
        #[command(subcommand)]
        action: GameAction,
    },
    /// Manage staged mods for a game
    Mod {
        #[command(subcommand)]
        action: ModAction,
    },
    /// Detect file conflicts across enabled mods
    Conflicts {
        /// Registered game name
        game: String,
    },
    /// Deploy enabled mods into the game's target directory
    Deploy {
        /// Registered game name
        game: String,
        /// Deployment method
        #[arg(long, value_enum, default_value_t = DeployMethod::Clone)]
        method: DeployMethod,
    },
    /// Remove all tracked deployed mod files from the game's target directory
    Purge {
        /// Registered game name
        game: String,
    },
    /// Manage Nexus Mods API key
    Auth {
        #[command(subcommand)]
        action: AuthAction,
    },
    /// Parse or handle Nexus Mods nxm:// links
    Nxm {
        #[command(subcommand)]
        action: NxmAction,
    },
    /// Watch a downloads folder and auto-install completed mod archives
    Watch {
        /// Registered game name
        game: String,
        /// Directory to watch (defaults to ~/Downloads)
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Automatically deploy after installing each archive
        #[arg(long)]
        deploy: bool,
        /// Unwrap a single top-level directory inside installed archives
        #[arg(long)]
        strip_root: bool,
    },
}

#[derive(Subcommand)]
enum GameAction {
    /// Register a game and its mod target directory
    Add {
        game: String,
        target_dir: String,
        /// Optional Nexus Mods domain (e.g. baldursgate3, hollowknightsilksong, stardewvalley)
        #[arg(long)]
        domain: Option<String>,
    },
    /// Discover supported native macOS Steam games without modifying state
    Scan {
        /// Override Steam steamapps/common directory
        #[arg(long)]
        steam_dir: Option<PathBuf>,
        /// Override macOS Documents directory
        #[arg(long)]
        documents_dir: Option<PathBuf>,
    },
    /// List registered games
    List,
    /// Unregister a game and remove its staging directory
    Remove { game: String },
}

#[derive(Subcommand)]
enum ModAction {
    /// Install a .zip, .7z, .rar archive or directory into staging
    Install {
        game: String,
        source: PathBuf,
        #[arg(long)]
        name: Option<String>,
        /// Unwrap one top-level directory when all staged files live inside it
        #[arg(long)]
        strip_root: bool,
        /// Install a FOMOD archive using default/recommended options
        #[arg(long)]
        fomod_defaults: bool,
        /// Select a named FOMOD option (repeatable)
        #[arg(long = "fomod-select")]
        fomod_select: Vec<String>,
    },
    /// List installed mods in priority order
    List { game: String },
    /// Enable a mod
    Enable { game: String, mod_name: String },
    /// Disable a mod
    Disable { game: String, mod_name: String },
    /// Move a mod to a 1-based priority position (higher wins conflicts)
    Order {
        game: String,
        mod_name: String,
        priority: usize,
    },
    /// Remove an undeployed mod from staging and state
    Remove { game: String, mod_name: String },
}

#[derive(Subcommand)]
enum AuthAction {
    /// Save Nexus Mods API key to <root>/auth.key (0600); reads from stdin if omitted
    Set { key: Option<String> },
    /// Show whether a Nexus Mods API key is configured
    Status,
    /// Remove saved Nexus Mods API key
    Clear,
}

#[derive(Subcommand)]
enum NxmAction {
    /// Parse an nxm:// URL offline
    Parse { url: String },
    /// Download and install a mod from an nxm:// URL via the Nexus Mods API
    Handle {
        url: String,
        /// Automatically deploy after installing
        #[arg(long)]
        deploy: bool,
        /// Unwrap a single top-level directory inside the downloaded archive
        #[arg(long)]
        strip_root: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut stdout = io::stdout().lock();
    match run(cli, &mut stdout) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli, out: &mut impl io::Write) -> Result<(), String> {
    if let Command::Nxm {
        action: NxmAction::Parse { url },
    } = cli.command
    {
        return nxm_parse(&url, out);
    }
    if let Command::Game {
        action: GameAction::Scan {
            steam_dir,
            documents_dir,
        },
    } = cli.command
    {
        return game_scan(steam_dir, documents_dir, out);
    }
    let root = resolve_root(cli.root)?;
    match cli.command {
        Command::Game { action } => match action {
            GameAction::Add {
                game,
                target_dir,
                domain,
            } => game_add(&root, &game, &target_dir, domain.as_deref(), out),
            GameAction::Scan { .. } => Ok(()),
            GameAction::List => game_list(&root, out),
            GameAction::Remove { game } => game_remove(&root, &game, out),
        },
        Command::Mod { action } => match action {
            ModAction::Install {
                game,
                source,
                name,
                strip_root,
                fomod_defaults,
                fomod_select,
            } => mod_install(
                &root,
                &game,
                &source,
                InstallOptions {
                    name_override: name.as_deref(),
                    strip_root,
                    fomod_defaults,
                    fomod_select: &fomod_select,
                    fomod_selected_indices: None,
                },
                out,
            ),
            ModAction::List { game } => mod_list(&root, &game, out),
            ModAction::Enable { game, mod_name } => {
                mod_set_enabled(&root, &game, &mod_name, true, out)
            }
            ModAction::Disable { game, mod_name } => {
                mod_set_enabled(&root, &game, &mod_name, false, out)
            }
            ModAction::Order {
                game,
                mod_name,
                priority,
            } => mod_order(&root, &game, &mod_name, priority, out),
            ModAction::Remove { game, mod_name } => mod_remove(&root, &game, &mod_name, out),
        },
        Command::Conflicts { game } => conflicts(&root, &game, out),
        Command::Deploy { game, method } => deploy(&root, &game, method, out),
        Command::Purge { game } => purge(&root, &game, out),
        Command::Auth { action } => match action {
            AuthAction::Set { key } => auth_set(&root, key.as_deref(), out),
            AuthAction::Status => auth_status(&root, out),
            AuthAction::Clear => auth_clear(&root, out),
        },
        Command::Nxm { action } => match action {
            NxmAction::Parse { .. } => Ok(()),
            NxmAction::Handle {
                url,
                deploy: deploy_after,
                strip_root,
            } => nxm_handle_with_base(&root, &url, deploy_after, strip_root, NEXUS_API_BASE, out),
        },
        Command::Watch {
            game,
            dir,
            deploy: deploy_after,
            strip_root,
        } => watch_downloads(&root, &game, dir, deploy_after, strip_root, out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::fs::{self, File};
    use std::io::Write;
    use vortex_mac::{
        WatchState, nxm_handle_with_fetch, sanitize_archive_path, sanitize_download_filename,
        snapshot_dir_names, watch_poll_once,
    };

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("vortex-mac-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn exec(args: &[&str]) -> Result<String, String> {
        let cli = Cli::try_parse_from(args).map_err(|e| e.to_string())?;
        let mut buf = Vec::new();
        run(cli, &mut buf)?;
        Ok(String::from_utf8(buf).unwrap())
    }

    #[test]
    fn symlink_deploy_creates_real_symlink_and_purge_keeps_vanilla() {
        let dir = scratch("symlink");
        let root = dir.join("state");
        let game = dir.join("game");
        let mod_src = dir.join("patch");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(mod_src.join("sub")).unwrap();
        fs::write(game.join("vanilla.txt"), "vanilla\n").unwrap();
        fs::write(mod_src.join("sub/patch.txt"), "patched\n").unwrap();

        let r = root.to_str().unwrap();
        let g = game.to_str().unwrap();
        let m = mod_src.to_str().unwrap();

        assert_eq!(
            exec(&["vortex-mac", "--root", r, "game", "add", "skyrim", g]).unwrap(),
            format!("added game skyrim -> {g}\n")
        );
        assert_eq!(
            exec(&["vortex-mac", "--root", r, "mod", "install", "skyrim", m]).unwrap(),
            "installed mod patch (1 file)\n"
        );
        assert_eq!(
            exec(&[
                "vortex-mac",
                "--root",
                r,
                "deploy",
                "skyrim",
                "--method",
                "symlink"
            ])
            .unwrap(),
            format!("deployed 1 file to {g} (symlink)\n")
        );

        let deployed = game.join("sub/patch.txt");
        assert!(
            fs::symlink_metadata(&deployed)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&deployed).unwrap(), "patched\n");

        // Cannot remove game or mod while deployed.
        assert!(exec(&["vortex-mac", "--root", r, "game", "remove", "skyrim"]).is_err());
        assert!(
            exec(&[
                "vortex-mac",
                "--root",
                r,
                "mod",
                "remove",
                "skyrim",
                "patch"
            ])
            .is_err()
        );

        assert_eq!(
            exec(&["vortex-mac", "--root", r, "purge", "skyrim"]).unwrap(),
            format!("purged 1 file from {g}\n")
        );
        assert!(!deployed.exists());
        assert!(!game.join("sub").exists());
        assert_eq!(
            fs::read_to_string(game.join("vanilla.txt")).unwrap(),
            "vanilla\n"
        );

        assert_eq!(
            exec(&[
                "vortex-mac",
                "--root",
                r,
                "mod",
                "remove",
                "skyrim",
                "patch"
            ])
            .unwrap(),
            "removed mod patch\n"
        );
        assert_eq!(
            exec(&["vortex-mac", "--root", r, "game", "remove", "skyrim"]).unwrap(),
            "removed game skyrim\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_toggle_redeploy_and_unmanaged_guard() {
        let dir = scratch("lifecycle");
        let root = dir.join("state");
        let game = dir.join("game");
        let mod_a = dir.join("alpha");
        let mod_b = dir.join("beta");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&mod_a).unwrap();
        fs::create_dir_all(&mod_b).unwrap();
        fs::write(mod_a.join("shared.txt"), "A\n").unwrap();
        fs::write(mod_a.join("only-a.txt"), "onlyA\n").unwrap();
        fs::write(mod_b.join("shared.txt"), "B\n").unwrap();

        let r = root.to_str().unwrap();
        let g = game.to_str().unwrap();

        assert_eq!(
            exec(&["vortex-mac", "--root", r, "game", "list"]).unwrap(),
            "no games registered\n"
        );
        exec(&["vortex-mac", "--root", r, "game", "add", "bg3", g]).unwrap();
        assert_eq!(
            exec(&["vortex-mac", "--root", r, "mod", "list", "bg3"]).unwrap(),
            "no mods installed for bg3\n"
        );

        exec(&[
            "vortex-mac",
            "--root",
            r,
            "mod",
            "install",
            "bg3",
            mod_a.to_str().unwrap(),
        ])
        .unwrap();
        exec(&[
            "vortex-mac",
            "--root",
            r,
            "mod",
            "install",
            "bg3",
            mod_b.to_str().unwrap(),
        ])
        .unwrap();

        assert_eq!(
            exec(&["vortex-mac", "--root", r, "game", "list"]).unwrap(),
            format!("bg3\t{g}\t2 mods (2 enabled)\n")
        );
        assert_eq!(
            exec(&["vortex-mac", "--root", r, "mod", "list", "bg3"]).unwrap(),
            "1\tenabled\talpha\n2\tenabled\tbeta\n"
        );

        exec(&["vortex-mac", "--root", r, "deploy", "bg3"]).unwrap();
        assert_eq!(fs::read_to_string(game.join("shared.txt")).unwrap(), "B\n");

        // Disable beta and re-deploy -> alpha wins and beta is no longer deployed.
        assert_eq!(
            exec(&["vortex-mac", "--root", r, "mod", "disable", "bg3", "beta"]).unwrap(),
            "disabled mod beta\n"
        );
        exec(&["vortex-mac", "--root", r, "deploy", "bg3"]).unwrap();
        assert_eq!(fs::read_to_string(game.join("shared.txt")).unwrap(), "A\n");
        assert_eq!(
            exec(&["vortex-mac", "--root", r, "conflicts", "bg3"]).unwrap(),
            "no conflicts\n"
        );

        // Re-enable beta, place an unmanaged file for a new mod -> deploy aborts untouched.
        assert_eq!(
            exec(&["vortex-mac", "--root", r, "mod", "enable", "bg3", "beta"]).unwrap(),
            "enabled mod beta\n"
        );
        fs::write(game.join("precious.txt"), "keep-me\n").unwrap();
        let mod_c = dir.join("gamma");
        fs::create_dir_all(&mod_c).unwrap();
        fs::write(mod_c.join("precious.txt"), "overwrite\n").unwrap();
        exec(&[
            "vortex-mac",
            "--root",
            r,
            "mod",
            "install",
            "bg3",
            mod_c.to_str().unwrap(),
        ])
        .unwrap();
        let err = exec(&["vortex-mac", "--root", r, "deploy", "bg3"]).unwrap_err();
        assert_eq!(err, "refusing to overwrite unmanaged file: precious.txt");
        assert_eq!(
            fs::read_to_string(game.join("precious.txt")).unwrap(),
            "keep-me\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_security_rejects_traversal_and_empty_zips() {
        assert!(sanitize_archive_path("/etc/passwd").is_err());
        assert!(sanitize_archive_path("a/../../escape.txt").is_err());
        assert!(sanitize_archive_path("..\\escape.txt").is_err());
        assert!(sanitize_archive_path("C:\\evil.dll").is_err());
        assert_eq!(sanitize_archive_path("__MACOSX/._foo").unwrap(), None);
        assert_eq!(sanitize_archive_path("sub/.DS_Store").unwrap(), None);

        let dir = scratch("empty-zip");
        let root = dir.join("state");
        let game = dir.join("game");
        fs::create_dir_all(&game).unwrap();
        let zip_path = dir.join("junk.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut z = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file(".DS_Store", opts).unwrap();
            z.write_all(b"junk").unwrap();
            z.finish().unwrap();
        }
        let r = root.to_str().unwrap();
        exec(&[
            "vortex-mac",
            "--root",
            r,
            "game",
            "add",
            "g",
            game.to_str().unwrap(),
        ])
        .unwrap();
        let err = exec(&[
            "vortex-mac",
            "--root",
            r,
            "mod",
            "install",
            "g",
            zip_path.to_str().unwrap(),
        ])
        .unwrap_err();
        assert_eq!(err, "no installable files found in source");
        assert!(!root.join("staging/g/junk").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    fn build_stored_rar5(files: &[(&str, &[u8])]) -> Vec<u8> {
        fn vint(mut n: u64, out: &mut Vec<u8>) {
            loop {
                let mut b = (n & 0x7f) as u8;
                n >>= 7;
                if n != 0 {
                    b |= 0x80;
                    out.push(b);
                } else {
                    out.push(b);
                    break;
                }
            }
        }
        fn block(btype: u64, flags: u64, body: &[u8], data: &[u8]) -> Vec<u8> {
            let mut payload = Vec::new();
            vint(btype, &mut payload);
            vint(flags, &mut payload);
            payload.extend_from_slice(body);
            let mut hdr = Vec::new();
            vint(payload.len() as u64, &mut hdr);
            hdr.extend_from_slice(&payload);
            let crc = rars::crc32::crc32(&hdr);
            let mut out = crc.to_le_bytes().to_vec();
            out.extend_from_slice(&hdr);
            out.extend_from_slice(data);
            out
        }

        let mut out = b"Rar!\x1a\x07\x01\x00".to_vec();
        out.extend_from_slice(&block(1, 0, &[0], &[]));
        for (name, data) in files {
            let mut body = Vec::new();
            vint(data.len() as u64, &mut body);
            vint(0x0004, &mut body); // has CRC32
            vint(data.len() as u64, &mut body);
            vint(0o644, &mut body);
            body.extend_from_slice(&rars::crc32::crc32(data).to_le_bytes());
            vint(0, &mut body); // stored
            vint(0, &mut body); // host OS
            vint(name.len() as u64, &mut body);
            body.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&block(2, 0x0002, &body, data));
        }
        out.extend_from_slice(&block(5, 0, &[0], &[]));
        out
    }

    #[test]
    fn rar_install_and_traversal_rejection() {
        let dir = scratch("rar");
        let root = dir.join("state");
        let game = dir.join("game");
        fs::create_dir_all(&game).unwrap();
        let r = root.to_str().unwrap();
        let g = game.to_str().unwrap();
        exec(&["vortex-mac", "--root", r, "game", "add", "silksong", g]).unwrap();

        let good_rar = dir.join("silk.rar");
        fs::write(
            &good_rar,
            build_stored_rar5(&[
                ("plugins/Dash.dll", b"DLL_BYTES"),
                (".DS_Store", b"junk"),
                ("__MACOSX/._Dash.dll", b"junk"),
            ]),
        )
        .unwrap();
        assert_eq!(
            exec(&[
                "vortex-mac",
                "--root",
                r,
                "mod",
                "install",
                "silksong",
                good_rar.to_str().unwrap(),
            ])
            .unwrap(),
            "installed mod silk (1 file)\n"
        );
        assert_eq!(
            fs::read(root.join("staging/silksong/silk/plugins/Dash.dll")).unwrap(),
            b"DLL_BYTES"
        );

        let evil_rar = dir.join("evil.rar");
        fs::write(&evil_rar, build_stored_rar5(&[("../escape.dll", b"OWNED")])).unwrap();
        let err = exec(&[
            "vortex-mac",
            "--root",
            r,
            "mod",
            "install",
            "silksong",
            evil_rar.to_str().unwrap(),
        ])
        .unwrap_err();
        assert_eq!(err, "unsafe path in archive: ../escape.dll");
        assert!(!root.join("staging/silksong/evil").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn strip_root_handles_same_name_nested_and_unwrapped() {
        let dir = scratch("strip-root-edge");
        let root = dir.join("state");
        let game = dir.join("game");
        let nested = dir.join("nested");
        let flat = dir.join("flat");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(nested.join("Data/Data")).unwrap();
        fs::write(nested.join("Data/Data/plugin.txt"), "ok\n").unwrap();
        fs::create_dir_all(flat.join("sub")).unwrap();
        fs::write(flat.join("root.txt"), "r\n").unwrap();
        fs::write(flat.join("sub/a.txt"), "a\n").unwrap();

        let r = root.to_str().unwrap();
        exec(&[
            "vortex-mac",
            "--root",
            r,
            "game",
            "add",
            "g",
            game.to_str().unwrap(),
        ])
        .unwrap();
        exec(&[
            "vortex-mac",
            "--root",
            r,
            "mod",
            "install",
            "g",
            nested.to_str().unwrap(),
            "--strip-root",
        ])
        .unwrap();
        assert_eq!(
            fs::read_to_string(root.join("staging/g/nested/Data/plugin.txt")).unwrap(),
            "ok\n"
        );
        exec(&[
            "vortex-mac",
            "--root",
            r,
            "mod",
            "install",
            "g",
            flat.to_str().unwrap(),
            "--strip-root",
        ])
        .unwrap();
        assert!(root.join("staging/g/flat/root.txt").exists());
        assert!(root.join("staging/g/flat/sub/a.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn auth_key_is_0600_and_never_in_state_or_stdout() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("auth");
        let root = dir.join("state");
        let r = root.to_str().unwrap();

        assert_eq!(
            exec(&["vortex-mac", "--root", r, "auth", "status"]).unwrap(),
            "nexus api key: not configured\n"
        );
        let secret = "super-secret-nexus-key-12345";
        let set_out = exec(&["vortex-mac", "--root", r, "auth", "set", secret]).unwrap();
        assert_eq!(set_out, "saved nexus api key\n");
        assert!(!set_out.contains(secret));

        let mode = fs::metadata(root.join("auth.key"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        assert!(!root.join("state.json").exists());

        let status_out = exec(&["vortex-mac", "--root", r, "auth", "status"]).unwrap();
        assert_eq!(status_out, "nexus api key: configured\n");
        assert!(!status_out.contains(secret));

        assert_eq!(
            exec(&["vortex-mac", "--root", r, "auth", "clear"]).unwrap(),
            "cleared nexus api key\n"
        );
        assert!(!root.join("auth.key").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nxm_handle_mock_http_200_401_403_429() {
        let dir = scratch("nxm-http");
        let root = dir.join("state");
        let game = dir.join("game");
        fs::create_dir_all(&game).unwrap();
        let r = root.to_str().unwrap();
        let g = game.to_str().unwrap();

        exec(&[
            "vortex-mac",
            "--root",
            r,
            "game",
            "add",
            "stardew",
            g,
            "--domain",
            "stardewvalley",
        ])
        .unwrap();
        exec(&["vortex-mac", "--root", r, "auth", "set", "test-api-key"]).unwrap();

        let mut zip_bytes = Vec::new();
        {
            let mut z = zip::ZipWriter::new(io::Cursor::new(&mut zip_bytes));
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("MyMod/manifest.json", opts).unwrap();
            z.write_all(b"{\"Name\":\"MyMod\"}\n").unwrap();
            z.finish().unwrap();
        }

        let base = "http://mock.nexus.local";
        let mut mock_fetch = |url: &str,
                              api_key: Option<&str>,
                              dst: &mut dyn Write|
         -> Result<u16, String> {
            if url
                == format!(
                    "{base}/v1/games/stardewvalley/mods/10/files/20/download_link.json?key=k1&expires=999"
                )
            {
                assert_eq!(api_key, Some("test-api-key"));
                dst.write_all(format!("[{{\"URI\":\"{base}/files/MyMod.zip\"}}]").as_bytes())
                    .unwrap();
                Ok(200)
            } else if url == format!("{base}/files/MyMod.zip") {
                assert_eq!(api_key, None);
                dst.write_all(&zip_bytes).unwrap();
                Ok(200)
            } else if url.contains("/mods/401/") {
                Ok(401)
            } else if url.contains("/mods/403/") {
                Ok(403)
            } else if url.contains("/mods/429/") {
                Ok(429)
            } else {
                panic!("unexpected URL: {url}");
            }
        };

        let mut out = Vec::new();
        nxm_handle_with_fetch(
            &root,
            "nxm://stardewvalley/mods/10/files/20?key=k1&expires=999",
            true,
            false,
            base,
            &mut mock_fetch,
            &mut out,
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("installed mod MyMod (1 file)"));
        assert!(text.contains("deployed 1 file to"));
        assert!(root.join("downloads/MyMod.zip").exists());
        assert_eq!(
            fs::read_to_string(game.join("MyMod/manifest.json")).unwrap(),
            "{\"Name\":\"MyMod\"}\n"
        );

        let err401 = nxm_handle_with_fetch(
            &root,
            "nxm://stardewvalley/mods/401/files/1",
            false,
            false,
            base,
            &mut mock_fetch,
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(err401.contains("401"));

        let err403 = nxm_handle_with_fetch(
            &root,
            "nxm://stardewvalley/mods/403/files/77",
            false,
            false,
            base,
            &mut mock_fetch,
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(
            err403
                .contains("https://www.nexusmods.com/stardewvalley/mods/403?tab=files&file_id=77")
        );
        assert!(err403.contains("vortex-mac watch stardew"));

        let err429 = nxm_handle_with_fetch(
            &root,
            "nxm://stardewvalley/mods/429/files/1",
            false,
            false,
            base,
            &mut mock_fetch,
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(err429.contains("429"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn watch_poll_ingests_only_new_stable_archives() {
        let dir = scratch("watch");
        let root = dir.join("state");
        let game = dir.join("game");
        let dl = dir.join("downloads");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&dl).unwrap();
        exec(&[
            "vortex-mac",
            "--root",
            root.to_str().unwrap(),
            "game",
            "add",
            "stardew",
            game.to_str().unwrap(),
        ])
        .unwrap();

        // Pre-existing file should not be ingested.
        let old_zip = dl.join("old.zip");
        {
            let mut z = zip::ZipWriter::new(File::create(&old_zip).unwrap());
            z.start_file("old.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(b"old").unwrap();
            z.finish().unwrap();
        }
        let mut watch = WatchState {
            seen: snapshot_dir_names(&dl).unwrap(),
            pending: HashMap::new(),
        };

        // Add partial browser download + new completed zip.
        fs::write(dl.join("inprogress.zip.crdownload"), b"partial").unwrap();
        let new_zip = dl.join("fresh.zip");
        {
            let mut z = zip::ZipWriter::new(File::create(&new_zip).unwrap());
            z.start_file("fresh.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(b"fresh").unwrap();
            z.finish().unwrap();
        }

        let mut out = Vec::new();
        // First poll records pending signature; second poll confirms stability and installs.
        assert_eq!(
            watch_poll_once(&root, "stardew", &dl, true, false, &mut watch, &mut out).unwrap(),
            0
        );
        assert_eq!(
            watch_poll_once(&root, "stardew", &dl, true, false, &mut watch, &mut out).unwrap(),
            1
        );
        assert_eq!(fs::read_to_string(game.join("fresh.txt")).unwrap(), "fresh");
        assert!(!game.join("old.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fomod_defaults_and_traversal_rejection() {
        let dir = scratch("fomod");
        let root = dir.join("state");
        let game = dir.join("game");
        fs::create_dir_all(&game).unwrap();
        let r = root.to_str().unwrap();
        exec(&[
            "vortex-mac",
            "--root",
            r,
            "game",
            "add",
            "stardew",
            game.to_str().unwrap(),
        ])
        .unwrap();

        let good = dir.join("defaults-fomod");
        fs::create_dir_all(good.join("FOMOD")).unwrap();
        fs::create_dir_all(good.join("opt_a")).unwrap();
        fs::create_dir_all(good.join("opt_b")).unwrap();
        fs::write(good.join("opt_a/a.txt"), "A").unwrap();
        fs::write(good.join("opt_b/b.txt"), "B").unwrap();
        fs::write(
            good.join("FOMOD/ModuleConfig.xml"),
            r#"<config><installSteps><installStep name="S"><optionalFileGroups><group name="G" type="SelectExactlyOne"><plugins><plugin name="First"><files><file source="opt_a/a.txt" destination="a.txt"/></files></plugin><plugin name="Rec"><typeDescriptor><type name="Recommended"/></typeDescriptor><files><file source="opt_b/b.txt" destination="b.txt"/></files></plugin></plugins></group></optionalFileGroups></installStep></installSteps></config>"#,
        )
        .unwrap();
        assert_eq!(
            exec(&[
                "vortex-mac",
                "--root",
                r,
                "mod",
                "install",
                "stardew",
                good.to_str().unwrap(),
                "--fomod-defaults",
            ])
            .unwrap(),
            "installed mod defaults-fomod (1 file)\n"
        );
        assert!(root.join("staging/stardew/defaults-fomod/b.txt").exists());
        assert!(!root.join("staging/stardew/defaults-fomod/a.txt").exists());

        let evil = dir.join("evil-fomod");
        fs::create_dir_all(evil.join("fomod")).unwrap();
        fs::write(evil.join("ok.txt"), "x").unwrap();
        fs::write(
            evil.join("fomod/ModuleConfig.xml"),
            r#"<config><requiredInstallFiles><file source="ok.txt" destination="../escape.txt"/></requiredInstallFiles></config>"#,
        )
        .unwrap();
        let err = exec(&[
            "vortex-mac",
            "--root",
            r,
            "mod",
            "install",
            "stardew",
            evil.to_str().unwrap(),
            "--fomod-defaults",
        ])
        .unwrap_err();
        assert!(err.contains("unsafe path"));
        assert!(!root.join("staging/stardew/evil-fomod").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bg3_adapter_redeploy_disable_and_purge_restores_exact_original() {
        let dir = scratch("bg3-lifecycle");
        let root = dir.join("state");
        let larian = dir.join("larian");
        let mods_dir = larian.join("Mods");
        let profile_dir = larian.join("PlayerProfiles/Public");
        fs::create_dir_all(&mods_dir).unwrap();
        fs::create_dir_all(&profile_dir).unwrap();
        let original = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<save><region id=\"ModuleSettings\"><node id=\"root\"><children><node id=\"Mods\"><children><node id=\"ModuleShortDesc\"><attribute id=\"Folder\" type=\"LSString\" value=\"GustavDev\"/><attribute id=\"MD5\" type=\"LSString\" value=\"\"/><attribute id=\"Name\" type=\"LSString\" value=\"GustavDev\"/><attribute id=\"UUID\" type=\"FixedString\" value=\"28ac9ce2-2aba-8cda-b3b5-6e922f71b6b8\"/><attribute id=\"Version64\" type=\"int64\" value=\"144115207403509056\"/></node></children></node></children></node></region></save>\n";
        let lsx = profile_dir.join("modsettings.lsx");
        fs::write(&lsx, original).unwrap();

        let mod_a = dir.join("mod_a");
        let mod_b = dir.join("mod_b");
        fs::create_dir_all(&mod_a).unwrap();
        fs::create_dir_all(&mod_b).unwrap();
        fs::write(mod_a.join("A.pak"), "A").unwrap();
        fs::write(
            mod_a.join("info.json"),
            r#"{"Mods":[{"Name":"Mod A","Folder":"ModA","UUID":"aaaa-1111"}]}"#,
        )
        .unwrap();
        fs::write(mod_b.join("B.pak"), "B").unwrap();
        fs::write(
            mod_b.join("info.json"),
            r#"{"Mods":[{"Name":"Mod B","Folder":"ModB","UUID":"bbbb-2222"}]}"#,
        )
        .unwrap();

        let r = root.to_str().unwrap();
        exec(&[
            "vortex-mac",
            "--root",
            r,
            "game",
            "add",
            "bg3",
            mods_dir.to_str().unwrap(),
            "--domain",
            "baldursgate3",
        ])
        .unwrap();
        exec(&[
            "vortex-mac",
            "--root",
            r,
            "mod",
            "install",
            "bg3",
            mod_a.to_str().unwrap(),
        ])
        .unwrap();
        exec(&[
            "vortex-mac",
            "--root",
            r,
            "mod",
            "install",
            "bg3",
            mod_b.to_str().unwrap(),
        ])
        .unwrap();

        exec(&["vortex-mac", "--root", r, "deploy", "bg3"]).unwrap();
        let after_first = fs::read_to_string(&lsx).unwrap();
        assert!(after_first.contains("aaaa-1111"));
        assert!(after_first.contains("bbbb-2222"));

        // Disable mod_b and re-deploy -> bbbb-2222 removed, original backup preserved.
        exec(&["vortex-mac", "--root", r, "mod", "disable", "bg3", "mod_b"]).unwrap();
        exec(&["vortex-mac", "--root", r, "deploy", "bg3"]).unwrap();
        let after_second = fs::read_to_string(&lsx).unwrap();
        assert!(after_second.contains("aaaa-1111"));
        assert!(!after_second.contains("bbbb-2222"));

        // Purge -> exact original XML restored verbatim.
        exec(&["vortex-mac", "--root", r, "purge", "bg3"]).unwrap();
        assert_eq!(fs::read_to_string(&lsx).unwrap(), original);
        assert!(!root.join("backups/bg3/modsettings.lsx").exists());

        // Malformed info.json fails in pre-flight before writing anything to target_dir.
        let bad_mod = dir.join("bad_mod");
        fs::create_dir_all(&bad_mod).unwrap();
        fs::write(bad_mod.join("Bad.pak"), "BAD").unwrap();
        fs::write(bad_mod.join("info.json"), "{not-json").unwrap();
        exec(&[
            "vortex-mac",
            "--root",
            r,
            "mod",
            "install",
            "bg3",
            bad_mod.to_str().unwrap(),
        ])
        .unwrap();
        assert!(exec(&["vortex-mac", "--root", r, "deploy", "bg3"]).is_err());
        assert!(!mods_dir.join("Bad.pak").exists());
        assert_eq!(fs::read_to_string(&lsx).unwrap(), original);
        assert_eq!(
            sanitize_download_filename("https://cdn.example/SkyUI+Fix%201.zip", 1, 2),
            "SkyUI+Fix 1.zip"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn security_hardening_guards() {
        let dir = scratch("sec-guards");
        let root = dir.join("state");
        let game = dir.join("game");
        let outside = dir.join("outside");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&outside).unwrap();

        // 1. Symlinked parent directory inside target_dir is refused on deploy.
        std::os::unix::fs::symlink(&outside, game.join("linked")).unwrap();
        let mod_src = dir.join("m1");
        fs::create_dir_all(mod_src.join("linked")).unwrap();
        fs::write(mod_src.join("linked/pwn.txt"), "nope").unwrap();
        let r = root.to_str().unwrap();
        exec(&[
            "vortex-mac",
            "--root",
            r,
            "game",
            "add",
            "g",
            game.to_str().unwrap(),
            "--domain",
            "stardewvalley",
        ])
        .unwrap();
        exec(&[
            "vortex-mac",
            "--root",
            r,
            "mod",
            "install",
            "g",
            mod_src.to_str().unwrap(),
        ])
        .unwrap();
        let err = exec(&["vortex-mac", "--root", r, "deploy", "g"]).unwrap_err();
        assert!(err.contains("symlink directory"));
        assert!(!outside.join("pwn.txt").exists());

        // 2. Internal symlink cycle in source directory is rejected without stack overflow.
        let cyc = dir.join("cycle_mod");
        fs::create_dir_all(&cyc).unwrap();
        fs::write(cyc.join("a.txt"), "a").unwrap();
        std::os::unix::fs::symlink(&cyc, cyc.join("loop")).unwrap();
        let cyc_err = exec(&[
            "vortex-mac",
            "--root",
            r,
            "mod",
            "install",
            "g",
            cyc.to_str().unwrap(),
        ])
        .unwrap_err();
        assert!(cyc_err.contains("symlink cycle"));

        // 3. Tampered state.json with escaping deployed path is rejected on load/purge.
        let bad_root = dir.join("bad_state");
        fs::create_dir_all(&bad_root).unwrap();
        fs::write(
            bad_root.join("state.json"),
            r#"{"games":{"g":{"target":"game","mods":[],"deployed":{"../outside/keep.txt":"m"}}}}"#,
        )
        .unwrap();
        assert!(
            exec(&[
                "vortex-mac",
                "--root",
                bad_root.to_str().unwrap(),
                "purge",
                "g"
            ])
            .is_err()
        );

        // 4. Non-HTTPS download mirror rejected against HTTPS API base + oversized body rejected.
        exec(&["vortex-mac", "--root", r, "auth", "set", "k"]).unwrap();
        let mut http_mirror =
            |_url: &str, _key: Option<&str>, dst: &mut dyn Write| -> Result<u16, String> {
                dst.write_all(br#"[{"URI":"http://evil.example/mod.zip"}]"#)
                    .map_err(|e| e.to_string())?;
                Ok(200)
            };
        let scheme_err = nxm_handle_with_fetch(
            &root,
            "nxm://stardewvalley/mods/1/files/2",
            false,
            false,
            NEXUS_API_BASE,
            &mut http_mirror,
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(scheme_err.contains("insecure download mirror"));

        let mut huge_body =
            |_url: &str, _key: Option<&str>, dst: &mut dyn Write| -> Result<u16, String> {
                let chunk = vec![b'a'; 256 * 1024];
                for _ in 0..8 {
                    dst.write_all(&chunk).map_err(|e| e.to_string())?;
                }
                Ok(200)
            };
        let cap_err = nxm_handle_with_fetch(
            &root,
            "nxm://stardewvalley/mods/1/files/2",
            false,
            false,
            NEXUS_API_BASE,
            &mut huge_body,
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(cap_err.contains("size limit exceeded"));

        // 5. Control chars & leading dots stripped in downloaded filenames.
        assert_eq!(
            sanitize_download_filename("https://cdn.example/..hidden%1B%5B31m.zip", 1, 2),
            "hidden[31m.zip"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
