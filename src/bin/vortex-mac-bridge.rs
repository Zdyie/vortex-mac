use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use vortex_mac::{
    ConflictEntry, DeployMethod, FomodConfig, InstallOptions, WatchState, atomic_write_bytes,
    auth_clear, auth_set, deploy, detect_conflicts, drain_nxm_queue, game_add, game_pending_deploy,
    game_remove, inspect_fomod, load_api_key, load_state, mod_install, mod_order, mod_remove,
    mod_set_enabled, mod_staged_info, nxm_handle_with_base, purge, resolve_root, scan_games,
    snapshot_dir_names, watch_poll_once,
};

const MAX_STDIN_BYTES: u64 = 1024 * 1024;
const NEXUS_API_BASE: &str = "https://api.nexusmods.com";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct UiPrefs {
    #[serde(default = "default_method_str")]
    default_method: String,
    #[serde(default = "default_true")]
    strip_root: bool,
    #[serde(default)]
    watch_downloads: bool,
    #[serde(default = "default_true")]
    inspector_open: bool,
}

fn default_method_str() -> String {
    "clone".to_string()
}

fn default_true() -> bool {
    true
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            default_method: default_method_str(),
            strip_root: true,
            watch_downloads: false,
            inspector_open: true,
        }
    }
}

#[derive(Debug, Deserialize)]
struct Envelope {
    #[serde(default)]
    root: Option<PathBuf>,
    #[serde(flatten)]
    req: Request,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Snapshot,
    SaveUiPrefs {
        prefs: UiPrefs,
    },
    ScanGames,
    GameAdd {
        name: String,
        target: String,
        #[serde(default)]
        domain: Option<String>,
        #[serde(default)]
        create_target_if_missing: bool,
    },
    GameRemove {
        game: String,
    },
    InspectFomod {
        source: PathBuf,
        #[serde(default)]
        strip_root: bool,
    },
    ModInstall {
        game: String,
        source: PathBuf,
        #[serde(default)]
        name_override: Option<String>,
        #[serde(default)]
        strip_root: bool,
        #[serde(default)]
        fomod_selected_indices: Option<Vec<[usize; 3]>>,
    },
    ModSetEnabled {
        game: String,
        mod_name: String,
        enabled: bool,
    },
    ModOrder {
        game: String,
        mod_name: String,
        priority: usize,
    },
    ModRemove {
        game: String,
        mod_name: String,
    },
    Deploy {
        game: String,
        method: String,
    },
    Purge {
        game: String,
    },
    AuthSet {
        key: String,
    },
    AuthClear,
    NxmHandle {
        url: String,
        #[serde(default)]
        strip_root: bool,
        #[serde(default)]
        deploy_after: bool,
    },
    NxmDrainQueue,
    WatchSnapshot {
        #[serde(default)]
        dir: Option<PathBuf>,
    },
    WatchPoll {
        game: String,
        #[serde(default)]
        dir: Option<PathBuf>,
        #[serde(default)]
        strip_root: bool,
        #[serde(default)]
        deploy_after: bool,
        #[serde(default)]
        seen: Vec<String>,
        #[serde(default)]
        pending: Vec<PendingWatchEntry>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PendingWatchEntry {
    path: String,
    size: u64,
    mtime_secs: u64,
    mtime_nanos: u32,
}

#[derive(Debug, Serialize)]
struct Response {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    browser_url: Option<String>,
}

#[derive(Debug, Serialize)]
struct SnapshotDto {
    root: String,
    api_key_configured: bool,
    ui_prefs: UiPrefs,
    games: Vec<GameDto>,
}

#[derive(Debug, Serialize)]
struct GameDto {
    id: String,
    target: String,
    domain: Option<String>,
    is_bg3: bool,
    deployed_count: usize,
    pending_deploy: bool,
    mods: Vec<ModDto>,
    conflicts: Vec<ConflictEntry>,
}

#[derive(Debug, Serialize)]
struct ModDto {
    name: String,
    enabled: bool,
    priority: usize,
    deployed_files_count: usize,
    staged_files: Vec<String>,
    total_bytes: u64,
}

#[derive(Debug, Serialize)]
struct DiscoveredGameDto {
    id: String,
    domain: String,
    target: String,
    target_exists: bool,
    already_registered: bool,
}

#[derive(Debug, Serialize)]
struct ActionMessageDto {
    message: String,
}

#[derive(Debug, Serialize)]
struct FomodInspectDto {
    fomod: Option<FomodConfig>,
}

#[derive(Debug, Serialize)]
struct WatchSnapshotDto {
    dir: String,
    seen: Vec<String>,
}

#[derive(Debug, Serialize)]
struct WatchPollDto {
    installed: usize,
    message: String,
    seen: Vec<String>,
    pending: Vec<PendingWatchEntry>,
}

fn ui_prefs_path(root: &Path) -> PathBuf {
    root.join("ui.json")
}

fn load_ui_prefs(root: &Path) -> UiPrefs {
    let path = ui_prefs_path(root);
    let Ok(bytes) = fs::read(&path) else {
        return UiPrefs::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn save_ui_prefs(root: &Path, mut prefs: UiPrefs) -> Result<UiPrefs, String> {
    if prefs.default_method != "clone" && prefs.default_method != "symlink" {
        prefs.default_method = "clone".to_string();
    }
    let bytes = serde_json::to_vec_pretty(&prefs).map_err(|e| format!("encode ui.json: {e}"))?;
    atomic_write_bytes(&ui_prefs_path(root), &bytes)?;
    Ok(prefs)
}

fn default_downloads_dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "cannot determine ~/Downloads: HOME is not set".to_string())?;
    Ok(home.join("Downloads"))
}

fn build_snapshot(root: &Path) -> Result<SnapshotDto, String> {
    let state = load_state(root)?;
    let api_key_configured = load_api_key(root).unwrap_or(None).is_some();
    let ui_prefs = load_ui_prefs(root);

    let mut games = Vec::with_capacity(state.games.len());
    for (id, g) in &state.games {
        let conflicts = detect_conflicts(root, id).unwrap_or_default();
        let pending_deploy = game_pending_deploy(root, id).unwrap_or(false);
        let mut deployed_by_mod: HashMap<&str, usize> = HashMap::new();
        for owner in g.deployed.values() {
            *deployed_by_mod.entry(owner.as_str()).or_insert(0) += 1;
        }
        let mut mods = Vec::with_capacity(g.mods.len());
        for (idx, m) in g.mods.iter().enumerate() {
            let (staged_files, total_bytes) =
                mod_staged_info(root, id, &m.name).unwrap_or_else(|_| (Vec::new(), 0));
            mods.push(ModDto {
                name: m.name.clone(),
                enabled: m.enabled,
                priority: idx + 1,
                deployed_files_count: deployed_by_mod.get(m.name.as_str()).copied().unwrap_or(0),
                staged_files,
                total_bytes,
            });
        }
        games.push(GameDto {
            id: id.clone(),
            target: g.target.clone(),
            domain: g.domain.clone(),
            is_bg3: g.domain.as_deref() == Some("baldursgate3"),
            deployed_count: g.deployed.len(),
            pending_deploy,
            mods,
            conflicts,
        });
    }

    Ok(SnapshotDto {
        root: root.display().to_string(),
        api_key_configured,
        ui_prefs,
        games,
    })
}

fn add_game_with_optional_dir(
    root: &Path,
    name: &str,
    target: &str,
    domain: Option<&str>,
    create_target_if_missing: bool,
) -> Result<String, String> {
    let target_path = Path::new(target);
    let mut created_stop: Option<PathBuf> = None;
    if create_target_if_missing && !target_path.exists() {
        let mut ancestor = target_path;
        while let Some(parent) = ancestor.parent() {
            ancestor = parent;
            if ancestor.exists() {
                break;
            }
        }
        created_stop = Some(ancestor.to_path_buf());
        fs::create_dir_all(target_path)
            .map_err(|e| format!("failed to create {}: {e}", target_path.display()))?;
    }

    let mut out = Vec::new();
    match game_add(root, name, target, domain, &mut out) {
        Ok(()) => Ok(String::from_utf8_lossy(&out).trim().to_string()),
        Err(e) => {
            if let Some(stop) = created_stop {
                let mut cur = Some(target_path);
                while let Some(dir) = cur {
                    if dir == stop {
                        break;
                    }
                    if fs::remove_dir(dir).is_err() {
                        break;
                    }
                    cur = dir.parent();
                }
            }
            Err(e)
        }
    }
}

fn parse_deploy_method(raw: &str) -> Result<DeployMethod, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "clone" => Ok(DeployMethod::Clone),
        "symlink" => Ok(DeployMethod::Symlink),
        other => Err(format!("unknown deploy method: {other}")),
    }
}

fn extract_nexus_browser_url(err: &str) -> Option<String> {
    let start = err.find("https://www.nexusmods.com/")?;
    let rest = &err[start..];
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

fn handle_request(root: &Path, req: Request) -> Response {
    let result: Result<serde_json::Value, String> = match req {
        Request::Snapshot => {
            build_snapshot(root).and_then(|v| serde_json::to_value(v).map_err(|e| e.to_string()))
        }
        Request::SaveUiPrefs { prefs } => save_ui_prefs(root, prefs)
            .and_then(|v| serde_json::to_value(v).map_err(|e| e.to_string())),
        Request::ScanGames => (|| {
            let state = load_state(root)?;
            let found = scan_games(None, None)?;
            let items: Vec<DiscoveredGameDto> = found
                .into_iter()
                .map(|dg| {
                    let already = state.games.keys().any(|k| k.eq_ignore_ascii_case(&dg.id))
                        || state
                            .games
                            .values()
                            .any(|g| g.domain.as_deref() == Some(dg.domain.as_str()));
                    DiscoveredGameDto {
                        target_exists: dg.target.exists(),
                        target: dg.target.to_string_lossy().into_owned(),
                        id: dg.id,
                        domain: dg.domain,
                        already_registered: already,
                    }
                })
                .collect();
            serde_json::to_value(items).map_err(|e| e.to_string())
        })(),
        Request::GameAdd {
            name,
            target,
            domain,
            create_target_if_missing,
        } => {
            let dom_clean = domain.as_deref().map(str::trim).filter(|d| !d.is_empty());
            add_game_with_optional_dir(
                root,
                name.trim(),
                target.trim(),
                dom_clean,
                create_target_if_missing,
            )
            .and_then(|message| {
                serde_json::to_value(ActionMessageDto { message }).map_err(|e| e.to_string())
            })
        }
        Request::GameRemove { game } => {
            let mut out = Vec::new();
            game_remove(root, &game, &mut out).and_then(|()| {
                let message = String::from_utf8_lossy(&out).trim().to_string();
                serde_json::to_value(ActionMessageDto { message }).map_err(|e| e.to_string())
            })
        }
        Request::InspectFomod { source, strip_root } => inspect_fomod(&source, strip_root)
            .and_then(|fomod| {
                serde_json::to_value(FomodInspectDto { fomod }).map_err(|e| e.to_string())
            }),
        Request::ModInstall {
            game,
            source,
            name_override,
            strip_root,
            fomod_selected_indices,
        } => {
            let name_clean = name_override
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let tuple_indices: Option<Vec<(usize, usize, usize)>> =
                fomod_selected_indices.map(|v| v.into_iter().map(|[s, g, p]| (s, g, p)).collect());
            let mut out = Vec::new();
            mod_install(
                root,
                &game,
                &source,
                InstallOptions {
                    name_override: name_clean,
                    strip_root,
                    fomod_defaults: false,
                    fomod_select: &[],
                    fomod_selected_indices: tuple_indices.as_deref(),
                },
                &mut out,
            )
            .and_then(|()| {
                let message = String::from_utf8_lossy(&out).trim().to_string();
                serde_json::to_value(ActionMessageDto { message }).map_err(|e| e.to_string())
            })
        }
        Request::ModSetEnabled {
            game,
            mod_name,
            enabled,
        } => {
            let mut out = Vec::new();
            mod_set_enabled(root, &game, &mod_name, enabled, &mut out).and_then(|()| {
                let message = String::from_utf8_lossy(&out).trim().to_string();
                serde_json::to_value(ActionMessageDto { message }).map_err(|e| e.to_string())
            })
        }
        Request::ModOrder {
            game,
            mod_name,
            priority,
        } => {
            let mut out = Vec::new();
            mod_order(root, &game, &mod_name, priority, &mut out).and_then(|()| {
                let message = String::from_utf8_lossy(&out).trim().to_string();
                serde_json::to_value(ActionMessageDto { message }).map_err(|e| e.to_string())
            })
        }
        Request::ModRemove { game, mod_name } => {
            let mut out = Vec::new();
            mod_remove(root, &game, &mod_name, &mut out).and_then(|()| {
                let message = String::from_utf8_lossy(&out).trim().to_string();
                serde_json::to_value(ActionMessageDto { message }).map_err(|e| e.to_string())
            })
        }
        Request::Deploy { game, method } => parse_deploy_method(&method).and_then(|m| {
            let mut out = Vec::new();
            deploy(root, &game, m, &mut out)?;
            let message = String::from_utf8_lossy(&out).trim().to_string();
            serde_json::to_value(ActionMessageDto { message }).map_err(|e| e.to_string())
        }),
        Request::Purge { game } => {
            let mut out = Vec::new();
            purge(root, &game, &mut out).and_then(|()| {
                let message = String::from_utf8_lossy(&out).trim().to_string();
                serde_json::to_value(ActionMessageDto { message }).map_err(|e| e.to_string())
            })
        }
        Request::AuthSet { key } => {
            let mut out = Vec::new();
            auth_set(root, Some(&key), &mut out).and_then(|()| {
                let message = String::from_utf8_lossy(&out).trim().to_string();
                serde_json::to_value(ActionMessageDto { message }).map_err(|e| e.to_string())
            })
        }
        Request::AuthClear => {
            let mut out = Vec::new();
            auth_clear(root, &mut out).and_then(|()| {
                let message = String::from_utf8_lossy(&out).trim().to_string();
                serde_json::to_value(ActionMessageDto { message }).map_err(|e| e.to_string())
            })
        }
        Request::NxmHandle {
            url,
            strip_root,
            deploy_after,
        } => {
            let mut out = Vec::new();
            nxm_handle_with_base(
                root,
                &url,
                deploy_after,
                strip_root,
                NEXUS_API_BASE,
                &mut out,
            )
            .and_then(|()| {
                let message = String::from_utf8_lossy(&out).trim().to_string();
                serde_json::to_value(ActionMessageDto { message }).map_err(|e| e.to_string())
            })
        }
        Request::NxmDrainQueue => drain_nxm_queue(root)
            .and_then(|urls| serde_json::to_value(urls).map_err(|e| e.to_string())),
        Request::WatchSnapshot { dir } => (|| {
            let watch_dir = match dir {
                Some(d) => d,
                None => default_downloads_dir()?,
            };
            let seen: Vec<String> = snapshot_dir_names(&watch_dir)?
                .into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            serde_json::to_value(WatchSnapshotDto {
                dir: watch_dir.to_string_lossy().into_owned(),
                seen,
            })
            .map_err(|e| e.to_string())
        })(),
        Request::WatchPoll {
            game,
            dir,
            strip_root,
            deploy_after,
            seen,
            pending,
        } => (|| {
            let watch_dir = match dir {
                Some(d) => d,
                None => default_downloads_dir()?,
            };
            let mut watch = WatchState {
                seen: seen.into_iter().map(PathBuf::from).collect::<BTreeSet<_>>(),
                pending: pending
                    .into_iter()
                    .map(|p| {
                        let ts = UNIX_EPOCH + Duration::new(p.mtime_secs, p.mtime_nanos);
                        (PathBuf::from(p.path), (p.size, ts))
                    })
                    .collect(),
            };
            let mut out = Vec::new();
            let installed = watch_poll_once(
                root,
                &game,
                &watch_dir,
                deploy_after,
                strip_root,
                &mut watch,
                &mut out,
            )?;
            let next_seen: Vec<String> = watch
                .seen
                .into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            let mut next_pending: Vec<PendingWatchEntry> = watch
                .pending
                .into_iter()
                .map(|(path, (size, ts))| {
                    let dur = ts.duration_since(UNIX_EPOCH).unwrap_or_default();
                    PendingWatchEntry {
                        path: path.to_string_lossy().into_owned(),
                        size,
                        mtime_secs: dur.as_secs(),
                        mtime_nanos: dur.subsec_nanos(),
                    }
                })
                .collect();
            next_pending.sort_by(|a, b| a.path.cmp(&b.path));
            let message = String::from_utf8_lossy(&out).trim().to_string();
            serde_json::to_value(WatchPollDto {
                installed,
                message,
                seen: next_seen,
                pending: next_pending,
            })
            .map_err(|e| e.to_string())
        })(),
    };

    match result {
        Ok(data) => Response {
            ok: true,
            data: Some(data),
            error: None,
            browser_url: None,
        },
        Err(err) => {
            let browser_url = extract_nexus_browser_url(&err);
            Response {
                ok: false,
                data: None,
                error: Some(err),
                browser_url,
            }
        }
    }
}

fn main() {
    let mut raw = Vec::new();
    let read_res = io::stdin().take(MAX_STDIN_BYTES + 1).read_to_end(&mut raw);
    let resp = match read_res {
        Err(e) => Response {
            ok: false,
            data: None,
            error: Some(format!("failed to read stdin: {e}")),
            browser_url: None,
        },
        Ok(_) if raw.len() as u64 > MAX_STDIN_BYTES => Response {
            ok: false,
            data: None,
            error: Some("request exceeds maximum size (1 MiB)".to_string()),
            browser_url: None,
        },
        Ok(_) => match serde_json::from_slice::<Envelope>(&raw) {
            Err(e) => Response {
                ok: false,
                data: None,
                error: Some(format!("invalid JSON request: {e}")),
                browser_url: None,
            },
            Ok(env) => match resolve_root(env.root) {
                Err(e) => Response {
                    ok: false,
                    data: None,
                    error: Some(e),
                    browser_url: None,
                },
                Ok(root) => handle_request(&root, env.req),
            },
        },
    };

    match serde_json::to_string(&resp) {
        Ok(json) => println!("{json}"),
        Err(e) => {
            eprintln!("error serializing bridge response: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn tmp_dir(label: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "vortex-mac-bridge-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn snapshot_tracks_pending_deploy_and_staged_files() {
        let dir = tmp_dir("snapshot");
        let root = dir.join("root");
        let target = dir.join("game");
        let mod_src = dir.join("cool_mod");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(&mod_src).unwrap();
        fs::write(mod_src.join("a.pak"), b"hello world").unwrap();

        let r = handle_request(
            &root,
            Request::GameAdd {
                name: "bg3".into(),
                target: target.display().to_string(),
                domain: Some("baldursgate3".into()),
                create_target_if_missing: false,
            },
        );
        assert!(r.ok, "{r:?}");

        let r = handle_request(
            &root,
            Request::ModInstall {
                game: "bg3".into(),
                source: mod_src,
                name_override: Some("CoolMod".into()),
                strip_root: true,
                fomod_selected_indices: None,
            },
        );
        assert!(r.ok, "{r:?}");

        let snap = build_snapshot(&root).unwrap();
        assert_eq!(snap.games.len(), 1);
        assert!(snap.games[0].is_bg3);
        assert!(snap.games[0].pending_deploy);
        assert_eq!(snap.games[0].mods[0].staged_files, vec!["a.pak"]);
        assert_eq!(snap.games[0].mods[0].total_bytes, 11);

        let r = handle_request(
            &root,
            Request::Deploy {
                game: "bg3".into(),
                method: "clone".into(),
            },
        );
        assert!(r.ok, "{r:?}");

        let snap_after = build_snapshot(&root).unwrap();
        assert!(!snap_after.games[0].pending_deploy);
        assert_eq!(snap_after.games[0].mods[0].deployed_files_count, 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ui_prefs_persists_outside_state_json() {
        let dir = tmp_dir("prefs");
        let root = dir.join("root");
        let prefs = UiPrefs {
            default_method: "symlink".into(),
            strip_root: false,
            watch_downloads: true,
            inspector_open: false,
        };
        let r = handle_request(
            &root,
            Request::SaveUiPrefs {
                prefs: prefs.clone(),
            },
        );
        assert!(r.ok, "{r:?}");
        assert!(root.join("ui.json").exists());
        assert!(!root.join("state.json").exists());
        assert_eq!(load_ui_prefs(&root), prefs);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn game_add_rolls_back_created_dir_on_invalid_game_name() {
        let dir = tmp_dir("rollback");
        let root = dir.join("root");
        let missing = dir.join("nested").join("mods");
        let r = handle_request(
            &root,
            Request::GameAdd {
                name: "../bad".into(),
                target: missing.display().to_string(),
                domain: None,
                create_target_if_missing: true,
            },
        );
        assert!(!r.ok);
        assert!(!missing.exists());
        assert!(!dir.join("nested").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_nexus_browser_url_from_403_error() {
        let err = "Nexus API download requires Premium (403); download manually at https://www.nexusmods.com/baldursgate3/mods/366?tab=files&file_id=4102 and auto-install with: vortex-mac watch bg3";
        assert_eq!(
            extract_nexus_browser_url(err).as_deref(),
            Some("https://www.nexusmods.com/baldursgate3/mods/366?tab=files&file_id=4102")
        );
    }
}
